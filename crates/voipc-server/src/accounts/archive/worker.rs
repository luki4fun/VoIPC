//! The archive's worker: rows that go in batches (deletes, a run's rows, channels gone) and the
//! tidy after them.

use super::wishes::channels_of;
use super::*;

const BREATHE: Duration = Duration::from_millis(50);
const TIDY_EVERY: Duration = Duration::from_secs(3600);
const ERASE_CHANNEL: &str = "DELETE FROM voipc_archive WHERE (channel, thread, dc_id) IN \
     (SELECT channel, thread, dc_id FROM voipc_archive WHERE channel = $1 LIMIT $2)";

/// What the worker takes in batches.
#[derive(Clone, Copy)]
enum Going<'a> {
    /// A wish's threads' opening rows, which it leaves neutral rather than taking.
    Roots(i64, &'a Wish),
    Wished(i64, &'a Wish),
    Channel(i64),
    /// Opening rows past the floor whose threads go on inside it, left neutral.
    OldRoots(i64, i64),
    Older(i64, i64),
}

/// One batch, one transaction: at most `BATCH` rows.
async fn batch(relay: &Relay, going: Going<'_>) -> Result<u64> {
    Ok(db!(relay.store(), pool => {
        match going {
            Going::Roots(0, wish) if wish.channel == 0 => sqlx::query(ROOT_ANYONE_ALL)
                .bind(THREAD_TAKEN_BACK)
                .bind(wish.low)
                .bind(wish.high)
                .bind(BATCH)
                .execute(pool)
                .await?
                .rows_affected(),
            Going::Roots(0, wish) => sqlx::query(ROOT_ANYONE)
                .bind(THREAD_TAKEN_BACK)
                .bind(wish.channel)
                .bind(wish.low)
                .bind(wish.high)
                .bind(BATCH)
                .execute(pool)
                .await?
                .rows_affected(),
            Going::Roots(author, wish) => {
                let (first, last) = channels_of(wish.channel);
                sqlx::query(ROOT_BY)
                    .bind(THREAD_TAKEN_BACK)
                    .bind(author)
                    .bind(first)
                    .bind(last)
                    .bind(wish.low)
                    .bind(wish.high)
                    .bind(BATCH)
                    .execute(pool)
                    .await?
                    .rows_affected()
            }
            Going::Wished(0, wish) if wish.channel == 0 => sqlx::query(ERASE_ANYONE_ALL)
                .bind(wish.low)
                .bind(wish.high)
                .bind(BATCH)
                .execute(pool)
                .await?
                .rows_affected(),
            Going::Wished(0, wish) => sqlx::query(ERASE_ANYONE)
                .bind(wish.channel)
                .bind(wish.low)
                .bind(wish.high)
                .bind(BATCH)
                .execute(pool)
                .await?
                .rows_affected(),
            Going::Wished(author, wish) => {
                let (first, last) = channels_of(wish.channel);
                sqlx::query(ERASE_BY)
                    .bind(author)
                    .bind(first)
                    .bind(last)
                    .bind(wish.low)
                    .bind(wish.high)
                    .bind(BATCH)
                    .execute(pool)
                    .await?
                    .rows_affected()
            }
            Going::Channel(channel) => {
                sqlx::query(ERASE_CHANNEL)
                    .bind(channel)
                    .bind(BATCH)
                    .execute(pool)
                    .await?
                    .rows_affected()
            }
            Going::OldRoots(channel, floor) => {
                sqlx::query(ROOT_OLD)
                    .bind(THREAD_TAKEN_BACK)
                    .bind(channel)
                    .bind(floor)
                    .bind(BATCH)
                    .execute(pool)
                    .await?
                    .rows_affected()
            }
            Going::Older(channel, floor) => {
                sqlx::query(ERASE_OLD)
                    .bind(channel)
                    .bind(floor)
                    .bind(BATCH)
                    .execute(pool)
                    .await?
                    .rows_affected()
            }
        }
    }))
}

/// All of it, with a breath between batches: no writer waits longer than one.
async fn all_of(relay: &Relay, going: Going<'_>) -> Result<u64> {
    let mut gone = 0;
    loop {
        let n = batch(relay, going).await?;
        gone += n;
        if (n as i64) < BATCH {
            return Ok(gone);
        }
        tokio::time::sleep(BREATHE).await;
    }
}

/// The next channel with rows, by id.
async fn channel_after(relay: &Relay, after: i64) -> Result<Option<i64>> {
    Ok(db!(relay.store(), pool => {
        sqlx::query_scalar(
            "SELECT channel FROM voipc_archive WHERE channel > $1 ORDER BY channel LIMIT 1",
        )
        .bind(after)
        .fetch_optional(pool)
        .await?
    }))
}

/// Whether a channel is here, in memory or its row: one from channels.json has no row and
/// is no orphan.
async fn channel_stands(state: &ServerState, relay: &Relay, conv: &str) -> Result<bool> {
    if state
        .channels
        .read()
        .await
        .values()
        .any(|c| c.gate_key == conv)
    {
        return Ok(true);
    }
    let row: Option<String> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT conv FROM voipc_channels WHERE conv = $1")
            .bind(conv)
            .fetch_optional(pool)
            .await?
    });
    Ok(row.is_some())
}

/// What one run first brought, walking each channel by its primary key: no index has
/// `import_id`. Looked at in stretches of `BATCH` with no write held, and a stretch holding
/// any goes in one transaction.
async fn run_rows_go(relay: &Relay, run: i64) -> Result<u64> {
    let mut gone = 0;
    let mut channel = 0;
    while let Some(here) = channel_after(relay, channel).await? {
        channel = here;
        let mut past = (-1i64, -1i64);
        loop {
            let keys: Vec<(i64, i64, i64)> = db!(relay.store(), pool => {
                sqlx::query_as(
                    "SELECT thread, dc_id, import_id FROM voipc_archive
                     WHERE channel = $1 AND (thread, dc_id) > ($2, $3)
                     ORDER BY thread, dc_id LIMIT $4",
                )
                .bind(channel)
                .bind(past.0)
                .bind(past.1)
                .bind(BATCH)
                .fetch_all(pool)
                .await?
            });
            let Some(&(thread, id, _)) = keys.last() else {
                break;
            };
            if keys.iter().any(|k| k.2 == run) {
                gone += db!(relay.store(), pool => {
                    sqlx::query(
                        "DELETE FROM voipc_archive WHERE channel = $1
                           AND (thread, dc_id) > ($2, $3) AND (thread, dc_id) <= ($4, $5)
                           AND import_id = $6",
                    )
                    .bind(channel)
                    .bind(past.0)
                    .bind(past.1)
                    .bind(thread)
                    .bind(id)
                    .bind(run)
                    .execute(pool)
                    .await?
                    .rows_affected()
                });
                tokio::time::sleep(BREATHE).await;
            }
            if (keys.len() as i64) < BATCH {
                break;
            }
            past = (thread, id);
        }
    }
    Ok(gone)
}

/// Everything that must go, in batches. Safe to stop anywhere: each part starts over from
/// what the database says.
pub async fn tidy(state: &ServerState, relay: &Relay) -> Result<u64> {
    // The server's shell is another process, and what it did is in the database
    load(relay).await?;
    let mut gone = 0;
    let any: Option<i64> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT channel FROM voipc_archive LIMIT 1")
            .fetch_optional(pool)
            .await?
    });
    if any.is_some() {
        // 1. What people asked to have gone. Every time: it is an index probe each, and it
        // catches a crash and a frame that raced a wish.
        let wishes = relay.wishes();
        for (author, list) in wishes.iter() {
            for wish in list.iter().filter(|w| w.erase) {
                all_of(relay, Going::Roots(*author, wish)).await?;
                gone += all_of(relay, Going::Wished(*author, wish)).await?;
            }
        }
        // 2. Channels that are gone: deleting one's row is what commits its archive, so
        // neither `ChannelDelete` nor an undo needs archive code. 3. Past `archive_days`.
        let floor = (relay.archive_days > 0)
            .then(|| snowflake_floor(log::now_ms() - i64::from(relay.archive_days) * 86_400_000));
        let mut channel = 0;
        while let Some(here) = channel_after(relay, channel).await? {
            channel = here;
            if !channel_stands(state, relay, &format!("c:dc-{channel}")).await? {
                gone += all_of(relay, Going::Channel(channel)).await?;
            } else if let Some(floor) = floor {
                all_of(relay, Going::OldRoots(channel, floor)).await?;
                gone += all_of(relay, Going::Older(channel, floor)).await?;
            }
        }
    }
    // 4. What undone runs filed. Empty or not, or a new run would wait for ever.
    for run in relay.runs_with_rows_to_go().await? {
        gone += run_rows_go(relay, run).await?;
        relay.run_rows_gone(run).await?;
    }
    Ok(gone)
}

/// One task: every hour, and when something is to go. It does not stop reading of what was
/// wished away, which the read filter has already done, so it is in no hurry.
pub async fn worker(state: Arc<ServerState>) {
    let Some(relay) = state.accounts.clone() else {
        return;
    };
    let mut every = tokio::time::interval(TIDY_EVERY);
    loop {
        tokio::select! {
            _ = every.tick() => {}
            () = relay.archive_kick.notified() => {}
        }
        if let Err(e) = tidy(&state, &relay).await {
            warn!("tidying what came from Discord: {e:#}");
        }
    }
}
