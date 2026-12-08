//! The hourly sweep: entries past their time, and the keys, chains and pending answers
//! nothing needs any more, channel by channel.

use super::chains::recount;
use super::*;

/// Before a flood can take older posts it must stand this long, and a post counts
/// towards the floor only if it will outlive that too: a raid's cleanup, or a timer
/// just past the grace, would otherwise take what is below it with nothing left to show.
const GRACE_MS: i64 = 3 * 86_400_000;
/// How long a chain being made is spared by the sweep, and how long one that is never
/// finished lasts.
const UNFINISHED_SECS: i64 = 3600;
/// A writer's newest chain stays this long past its last post, with no entry on it:
/// what spares someone who posts now and then a whole new chain each time.
const NEWEST_KEPT_HOURS: i64 = 30 * 24;

/// Entries past their time, and the keys and pending answers nothing needs
/// any more; run with the hourly sweep.
pub async fn sweep(relay: &Relay) -> Result<u64> {
    let now_ms = now_ms();
    let store = relay.store();
    relay
        .kept_room
        .retain(|_, (_, at)| util::now() - *at < ROOM_SECS);
    let n = db!(store, pool => {
        sqlx::query("DELETE FROM voipc_log WHERE keep_until < $1").bind(now_ms).execute(pool).await?.rows_affected()
    });
    // A key older than anything kept that no entry uses: nothing to open with
    // it, and a writer still holding it is told to rekey at its next entry.
    let cutoff = util::now() - relay.retention_ms / 1000;
    db!(store, pool => {
        sqlx::query(
            "DELETE FROM voipc_wraps WHERE created_at < $1 AND NOT EXISTS (
               SELECT 1 FROM voipc_log l WHERE l.conv = voipc_wraps.conv AND l.sender = voipc_wraps.owner AND l.epoch = voipc_wraps.epoch)",
        )
        .bind(cutoff)
        .execute(pool)
        .await?;
    });
    db!(store, pool => {
        sqlx::query("DELETE FROM voipc_pending WHERE created_at < $1").bind(cutoff).execute(pool).await?;
    });
    let convs: Vec<String> = db!(store, pool => {
        sqlx::query_scalar("SELECT DISTINCT conv FROM voipc_log WHERE conv LIKE 'c:%' UNION SELECT conv FROM voipc_writers").fetch_all(pool).await?
    });
    let mut swept = n;
    for conv in convs {
        swept += sweep_channel(relay, &conv, now_ms).await?;
    }
    sweep_tombstones(relay).await?;
    let walks: Vec<Vec<u8>> = db!(store, pool => {
        sqlx::query_scalar("SELECT account FROM voipc_logkeys WHERE walk_after IS NOT NULL").fetch_all(pool).await?
    });
    for account in walks {
        finish_walk(store, &id16(account)).await?;
    }
    let waited = util::now() - 2 * RESEAT_WAIT_MAX_SECS;
    db!(store, pool => {
        sqlx::query("DELETE FROM voipc_left WHERE left_at < $1").bind(waited).execute(pool).await?;
        sqlx::query("DELETE FROM voipc_reseats WHERE last_at < $1").bind(waited).execute(pool).await?;
    });
    Ok(swept)
}

// ── The sweep, per channel ────────────────────────────────────────────────

/// One channel's text and keys. The floor is the window's worth of entries back, counting
/// only entries settled and long-lived: past `GRACE_MS` old, and alive for at least that
/// much longer. Else a flood with a timer, or one a moderator cleans up, is gone by itself
/// after taking what is below it, and what it took never comes back.
async fn sweep_channel(relay: &Relay, conv: &str, now_ms: i64) -> Result<u64> {
    let store = relay.store();
    let floor: Option<i64> = db!(store, pool => {
        sqlx::query_scalar(
            "SELECT seq FROM voipc_log WHERE conv = $1 AND server_at < $2 AND keep_until > $3
              ORDER BY seq DESC LIMIT 1 OFFSET $4",
        )
        .bind(conv)
        .bind(now_ms - GRACE_MS)
        .bind(now_ms.saturating_add(GRACE_MS))
        .bind(relay.kept_window - 1)
        .fetch_optional(pool)
        .await?
    });
    let mut n = 0;
    if let Some(floor) = floor {
        n = db!(store, pool => {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "INSERT INTO voipc_log_floors (conv, floor) VALUES ($1, $2)
                 ON CONFLICT (conv) DO UPDATE SET floor = excluded.floor WHERE excluded.floor > voipc_log_floors.floor",
            )
            .bind(conv)
            .bind(floor)
            .execute(&mut *tx)
            .await?;
            // The owner's call, 2026-11-06. Without this statement the floor still
            // drives the clamp and the keys.
            let gone = sqlx::query("DELETE FROM voipc_log WHERE conv = $1 AND seq < $2")
                .bind(conv)
                .bind(floor)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            tx.commit().await?;
            gone
        });
    }
    sweep_keys(relay, conv, floor.unwrap_or(0), now_ms).await?;
    Ok(n)
}

/// The keys of a channel that open nothing any more: a chain goes when no entry of it is
/// left, unless it is a writer's newest and they posted lately, it was made in the last
/// hour, or a chain below it in its run of links is still alive, which a reader walks
/// through it to reach. Self-wraps go with their chains. Direct conversations never come here.
/// A gk chain goes by its entries alone (C4): no newest-chain spare, and young only for
/// `HOLD_MS`, so `kept_window` and `retention_days` bound the group key's material it keeps.
async fn sweep_keys(relay: &Relay, conv: &str, floor: i64, now_ms: i64) -> Result<()> {
    let store = relay.store();
    let now = util::now();
    // By the entries' chains as 0010 epochs pack them, and as gk epochs do
    let live_by = |q: &'static str| async move {
        let rows: Vec<(Vec<u8>, i64)> = db!(store, pool => {
            sqlx::query_as::<_, (Vec<u8>, i64)>(q)
                .bind(conv)
                .bind(floor)
                .bind(now_ms)
                .fetch_all(pool)
                .await?
        });
        anyhow::Ok(rows.into_iter().collect::<HashSet<(Vec<u8>, i64)>>())
    };
    let live = live_by("SELECT DISTINCT sender, CAST(epoch / 4096 AS BIGINT) FROM voipc_log WHERE conv = $1 AND seq >= $2 AND keep_until > $3").await?;
    let live_gk = live_by("SELECT DISTINCT sender, CAST(epoch / 2 AS BIGINT) FROM voipc_log WHERE conv = $1 AND seq >= $2 AND keep_until > $3").await?;
    let writers: Vec<(i32, Vec<u8>, Option<i32>, i64)> = db!(store, pool => {
        sqlx::query_as("SELECT id, owner, newest_chain, last_post_hour FROM voipc_writers WHERE conv = $1")
            .bind(conv)
            .fetch_all(pool)
            .await?
    });
    for (writer, owner, newest, last_post_hour) in writers {
        let mut chains: Vec<(i32, i32, Option<i32>, bool, i64)> = db!(store, pool => {
            sqlx::query_as("SELECT id, chain, older, done, created_at FROM voipc_chains WHERE writer = $1")
                .bind(writer)
                .fetch_all(pool)
                .await?
        });
        chains.sort_unstable_by_key(|c| c.1);
        let mut alive_below: HashMap<i32, bool> = HashMap::new();
        let mut unfinished = Vec::new();
        let mut drop = Vec::new();
        for (id, chain, older, done, created_at) in chains {
            let gk = is_gk(chain);
            let young = created_at
                > now
                    - if gk {
                        HOLD_MS as i64 / 1000
                    } else {
                        UNFINISHED_SECS
                    };
            if !done && !young {
                unfinished.push(id);
                continue;
            }
            let has =
                if gk { &live_gk } else { &live }.contains(&(owner.clone(), i64::from(chain)));
            let below = older.is_some_and(|o| alive_below.get(&o).copied().unwrap_or(false));
            alive_below.insert(chain, has || below);
            let recent =
                !gk && newest == Some(chain) && last_post_hour > now / 3600 - NEWEST_KEPT_HOURS;
            if !(has || below || young || recent) {
                drop.push(id);
            }
        }
        if drop.is_empty() && unfinished.is_empty() {
            continue;
        }
        db!(store, pool => {
            let mut tx = pool.begin().await?;
            for id in drop.iter().chain(&unfinished) {
                sqlx::query("DELETE FROM voipc_chain_wraps WHERE writer = $1 AND chain_id = $2")
                    .bind(writer)
                    .bind(*id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM voipc_chains WHERE id = $1")
                    .bind(*id)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
        sweep_buckets(store, writer, &unfinished, now).await?;
        recount(store, writer).await?;
        db!(store, pool => {
            // Nothing of it left, and it said nothing for a month: as if it never wrote
            sqlx::query(
                "DELETE FROM voipc_writers WHERE id = $1 AND last_post_hour <= $2
                  AND NOT EXISTS (SELECT 1 FROM voipc_chains c WHERE c.writer = $1)",
            )
            .bind(writer)
            .bind(now / 3600 - NEWEST_KEPT_HOURS)
            .execute(pool)
            .await?;
            sqlx::query(
                "UPDATE voipc_writers SET open_bytes = 0 WHERE id = $1
                  AND NOT EXISTS (SELECT 1 FROM voipc_chains c WHERE c.writer = $1 AND c.done = FALSE)",
            )
            .bind(writer)
            .execute(pool)
            .await?;
        });
    }
    Ok(())
}

/// A writer's bucket rows nothing needs now: a seat row or a link only opens seals at or
/// below its version, so once those seals have gone it can too. That is what clears a
/// leaver's frozen row. Whatever a chain never finished made goes with it, or a bucket
/// half made would count as live. Versions made in the last hour wait for their seals.
async fn sweep_buckets(store: &Store, writer: i32, unfinished: &[i32], now: i64) -> Result<()> {
    let lowest_seal: HashMap<i64, i32> = db!(store, pool => {
        sqlx::query_as::<_, (i64, i32)>(
            "SELECT s.bucket, MIN(s.version) FROM voipc_seals s JOIN voipc_chains c ON c.id = s.chain_id WHERE c.writer = $1 GROUP BY s.bucket",
        )
        .bind(writer)
        .fetch_all(pool)
        .await?
    })
    .into_iter()
    .collect();
    let highest_seal: HashMap<i64, i32> = db!(store, pool => {
        sqlx::query_as::<_, (i64, i32)>(
            "SELECT s.bucket, MAX(s.version) FROM voipc_seals s JOIN voipc_chains c ON c.id = s.chain_id WHERE c.writer = $1 GROUP BY s.bucket",
        )
        .bind(writer)
        .fetch_all(pool)
        .await?
    })
    .into_iter()
    .collect();
    let lists: Vec<(i64, i32, i32, i64)> = db!(store, pool => {
        sqlx::query_as("SELECT bucket, version, chain_id, created_at FROM voipc_bucket_lists WHERE writer = $1")
            .bind(writer)
            .fetch_all(pool)
            .await?
    });
    let made_by_dropped = |chain_id: i32| unfinished.contains(&chain_id);
    let young: HashSet<(i64, i32)> = lists
        .iter()
        .filter(|l| l.3 > now - UNFINISHED_SECS && !made_by_dropped(l.2))
        .map(|l| (l.0, l.1))
        .collect();
    // Unless a later chain went on from it: a device rereading after a crash seals to the
    // newest version there is, whoever made it, and people's way in runs through it.
    let aborted: HashSet<(i64, i32)> = lists
        .iter()
        .filter(|l| made_by_dropped(l.2) && highest_seal.get(&l.0).is_none_or(|s| *s < l.1))
        .map(|l| (l.0, l.1))
        .collect();
    let needed = |bucket: i64, version: i32| {
        young.contains(&(bucket, version))
            || (!aborted.contains(&(bucket, version))
                && lowest_seal.get(&bucket).is_some_and(|m| version >= *m))
    };
    let seats: Vec<(Vec<u8>, i64, i32)> = db!(store, pool => {
        sqlx::query_as::<_, (Vec<u8>, i64, i32)>("SELECT recipient, bucket, version FROM voipc_seats WHERE writer = $1")
            .bind(writer)
            .fetch_all(pool)
            .await?
    })
    .into_iter()
    .filter(|s| !needed(s.1, s.2))
    .collect();
    let links: Vec<(i64, i32)> = db!(store, pool => {
        sqlx::query_as::<_, (i64, i32, i32)>("SELECT bucket, version, old FROM voipc_bucket_links WHERE writer = $1")
            .bind(writer)
            .fetch_all(pool)
            .await?
    })
    .into_iter()
    .filter(|(b, v, old)| !young.contains(&(*b, *v)) && (aborted.contains(&(*b, *v)) || !needed(*b, *old)))
    .map(|(b, v, _)| (b, v))
    .collect();
    let lists: Vec<(i64, i32)> = lists
        .iter()
        .filter(|l| !needed(l.0, l.1))
        .map(|l| (l.0, l.1))
        .collect();
    db!(store, pool => {
        let mut tx = pool.begin().await?;
        for (who, bucket, version) in &seats {
            sqlx::query("DELETE FROM voipc_seats WHERE writer = $1 AND recipient = $2 AND bucket = $3 AND version = $4")
                .bind(writer)
                .bind(who.as_slice())
                .bind(*bucket)
                .bind(*version)
                .execute(&mut *tx)
                .await?;
        }
        for (bucket, version) in &links {
            sqlx::query("DELETE FROM voipc_bucket_links WHERE writer = $1 AND bucket = $2 AND version = $3")
                .bind(writer)
                .bind(*bucket)
                .bind(*version)
                .execute(&mut *tx)
                .await?;
        }
        for (bucket, version) in &lists {
            sqlx::query("DELETE FROM voipc_bucket_lists WHERE writer = $1 AND bucket = $2 AND version = $3")
                .bind(writer)
                .bind(*bucket)
                .bind(*version)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    });
    Ok(())
}

/// A deleted account's rows per writer: those frozen, on no newest chain, go now. One a
/// newest chain still reaches stays until that writer's next post has started a new chain
/// without it, since it is what says to. The stone goes when no row names the account.
/// The group key's (no foreign key to accounts, plan 2g): its self-rows go now, its seats
/// exit and its keyholder entries are removed, whatever path deleted it; the stone stays
/// while a seat sits or an entry is held.
pub(super) async fn sweep_tombstones(relay: &Relay) -> Result<()> {
    let store = relay.store();
    let stones: Vec<Vec<u8>> = db!(store, pool => {
        sqlx::query_scalar("SELECT account FROM voipc_tombstones").fetch_all(pool).await?
    });
    for account in stones {
        let mut after = 0i32;
        let mut left = relay.gk_tombstone(&id16(account.clone())).await?;
        loop {
            let writers: Vec<(i32, Option<i32>)> = db!(store, pool => {
                sqlx::query_as(
                    "SELECT w.id, c.id FROM voipc_writers w LEFT JOIN voipc_chains c ON c.writer = w.id AND c.chain = w.newest_chain
                      WHERE w.id > $1 ORDER BY w.id LIMIT $2",
                )
                .bind(after)
                .bind(WALK_BATCH)
                .fetch_all(pool)
                .await?
            });
            let Some(last) = writers.last().map(|w| w.0) else {
                break;
            };
            for (writer, newest) in writers {
                let newest = newest.unwrap_or(0);
                let seats: Vec<(i64, i32)> = db!(store, pool => {
                    sqlx::query_as("SELECT bucket, version FROM voipc_seats WHERE writer = $1 AND recipient = $2")
                        .bind(writer)
                        .bind(account.as_slice())
                        .fetch_all(pool)
                        .await?
                });
                let direct: i64 = db!(store, pool => {
                    sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_chain_wraps WHERE writer = $1 AND recipient = $2")
                        .bind(writer)
                        .bind(account.as_slice())
                        .fetch_one(pool)
                        .await?
                });
                if seats.is_empty() && direct == 0 {
                    continue;
                }
                let seals: HashMap<i64, i32> = db!(store, pool => {
                    sqlx::query_as::<_, (i64, i32)>("SELECT bucket, version FROM voipc_seals WHERE chain_id = $1")
                        .bind(newest)
                        .fetch_all(pool)
                        .await?
                })
                .into_iter()
                .collect();
                let (live, frozen): (Vec<_>, Vec<_>) = seats
                    .into_iter()
                    .partition(|(b, v)| seals.get(b).is_some_and(|s| v >= s));
                left += live.len() as i64;
                let direct_left: i64 = db!(store, pool => {
                    let mut tx = pool.begin().await?;
                    for (b, v) in &frozen {
                        sqlx::query("DELETE FROM voipc_seats WHERE writer = $1 AND recipient = $2 AND bucket = $3 AND version = $4")
                            .bind(writer)
                            .bind(account.as_slice())
                            .bind(*b)
                            .bind(*v)
                            .execute(&mut *tx)
                            .await?;
                    }
                    sqlx::query("DELETE FROM voipc_chain_wraps WHERE writer = $1 AND recipient = $2 AND chain_id <> $3")
                        .bind(writer)
                        .bind(account.as_slice())
                        .bind(newest)
                        .execute(&mut *tx)
                        .await?;
                    let n: i64 = sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_chain_wraps WHERE writer = $1 AND recipient = $2")
                        .bind(writer)
                        .bind(account.as_slice())
                        .fetch_one(&mut *tx)
                        .await?;
                    tx.commit().await?;
                    n
                });
                left += direct_left;
            }
            after = last;
        }
        if left == 0 {
            db!(store, pool => {
                sqlx::query("DELETE FROM voipc_tombstones WHERE account = $1").bind(account.as_slice()).execute(pool).await?;
            });
        }
    }
    Ok(())
}
