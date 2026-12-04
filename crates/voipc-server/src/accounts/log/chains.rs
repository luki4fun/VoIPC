//! A channel's writers on chains and buckets (protocol 21): a chain per stretch between two
//! leaves, a bucket of about 62 seats holding a key every chain is sealed to, a row per reader.
//! What the relay holds to is below `chain_put`; who is really in a bucket is the writer's
//! word, in a list only the writer can read.

use super::*;

/// A chain's steps at most: past this a writer starts a new chain, so a reader walks
/// at most this many from wherever it holds a state.
const MAX_CHAIN_STEPS: u32 = 128;
/// New buckets in one `ChainPut`, unless the writer has no live bucket there: a new
/// bucket of existing seats is the honest merge, and without this the same frame aims
/// hundreds of one-seat buckets at one reader.
const MAX_NEW_BUCKETS: usize = 3;
/// A sealed list at that size: `iv | 24 B a seat | tag`.
const MAX_LIST_BYTES: usize = 28 + 24 * MAX_BUCKET_SEATS;
/// What one `ChainRekey` may name, under the 64 KiB frame.
const MAX_MISSING: usize = 256;
const MAX_ARRIVALS: usize = 2048;
const MAX_GONE: usize = 1024;
/// Ids in a `LogMemberIdsFound`.
const MEMBER_IDS_PAGE: i64 = 2048;
/// Asks in a `WrapsPage`, and how much its answer carries, under the 64 KiB frame.
const MAX_CHAIN_ASKS: usize = 64;
const KEYS_PAGE_BYTES: usize = 56 * 1024;
/// Chains of a run of links in one answer, whose hops are about 120 B each. A quiet
/// channel's run at the default window is a thousand.
const MAX_RUN_HOPS: usize = 256;
const OWN_CHAINS_PAGE: i64 = 400;
const OWN_BUCKETS_PAGE: usize = 400;
const OWN_ROWS_PAGE: usize = 256;
const MAX_LISTS: usize = 32;
/// A seat row: recipient, bucket, version, dead. And a chain: number, top, done, self-wrap,
/// the chain it links to.
type SeatRow = (Vec<u8>, i64, i32, bool);
type OwnChainRow = (i32, i16, bool, Vec<u8>, Option<i32>);

// ── Chains and buckets (protocol 21) ──────────────────────────────────────

/// A writer's row for a channel: having one is what puts a writer on chains.
pub(super) struct Writer {
    pub(super) id: i32,
    pub(super) newest: Option<i32>,
}

pub(super) async fn writer_of(store: &Store, conv: &str, me: &[u8; 16]) -> Result<Option<Writer>> {
    let row: Option<(i32, Option<i32>)> = db!(store, pool => {
        sqlx::query_as("SELECT id, newest_chain FROM voipc_writers WHERE conv = $1 AND owner = $2")
            .bind(conv)
            .bind(&me[..])
            .fetch_optional(pool)
            .await?
    });
    Ok(row.map(|(id, newest)| Writer { id, newest }))
}

/// `(id, top, done)` of a writer's chain.
async fn chain_row(store: &Store, writer: i32, chain: i32) -> Result<Option<(i32, i16, bool)>> {
    Ok(db!(store, pool => {
        sqlx::query_as("SELECT id, top, done FROM voipc_chains WHERE writer = $1 AND chain = $2")
            .bind(writer)
            .bind(chain)
            .fetch_optional(pool)
            .await?
    }))
}

/// Someone a chain has reached. `bucket`: by a seat there; `None`: by a row of their own.
struct Holder {
    account: [u8; 16],
    bucket: Option<u64>,
    dead: bool,
}

/// Everyone who holds a state of a chain: a row in a bucket it is sealed to, at or above
/// the version of the seal (a crash between a rotation and its chain leaves the leaver's
/// row at the seal's version, and it must still count), and rows of their own. Read in
/// two passes rather than a join: the whole writer's seats are fewer rows than a join's
/// probes on SQLite.
async fn holders(store: &Store, writer: i32, chain_id: i32) -> Result<Vec<Holder>> {
    let seals: HashMap<i64, i32> = db!(store, pool => {
        sqlx::query_as::<_, (i64, i32)>("SELECT bucket, version FROM voipc_seals WHERE chain_id = $1")
            .bind(chain_id)
            .fetch_all(pool)
            .await?
    })
    .into_iter()
    .collect();
    let seats: Vec<SeatRow> = db!(store, pool => {
        sqlx::query_as("SELECT recipient, bucket, version, dead FROM voipc_seats WHERE writer = $1")
            .bind(writer)
            .fetch_all(pool)
            .await?
    });
    let direct: Vec<(Vec<u8>, bool)> = db!(store, pool => {
        sqlx::query_as("SELECT recipient, dead FROM voipc_chain_wraps WHERE writer = $1 AND chain_id = $2")
            .bind(writer)
            .bind(chain_id)
            .fetch_all(pool)
            .await?
    });
    let mut out: Vec<Holder> = seats
        .into_iter()
        .filter(|(_, bucket, version, _)| seals.get(bucket).is_some_and(|v| version >= v))
        .map(|(account, bucket, _, dead)| Holder {
            account: id16(account),
            bucket: Some(bucket as u64),
            dead,
        })
        .collect();
    out.extend(direct.into_iter().map(|(account, dead)| Holder {
        account: id16(account),
        bucket: None,
        dead,
    }));
    Ok(out)
}

/// What a writer must do before its newest chain takes a post, if anything: a new chain
/// if anyone holding this one is gone, a step and a row to each member it has not reached.
/// `gone` are more people to name. A member's dead row is no way in for them, but whoever
/// holds the old log key keeps that bucket's key, so a new chain rotates it too.
pub(super) async fn owed_on_chain(
    store: &Store,
    conv: &str,
    writer: i32,
    chain_id: Option<i32>,
    me: &[u8; 16],
    members: &[[u8; 16]],
    mut gone: Vec<([u8; 16], u64)>,
) -> Result<Option<AccountReply>> {
    let held = match chain_id {
        Some(id) => holders(store, writer, id).await?,
        None => Vec::new(),
    };
    let listed: HashSet<&[u8; 16]> = members.iter().collect();
    let left = held
        .iter()
        .any(|h| h.account != *me && !listed.contains(&h.account));
    let alive = |seats_only: bool| -> HashSet<[u8; 16]> {
        held.iter()
            .filter(|h| !h.dead && (!seats_only || h.bucket.is_some()))
            .map(|h| h.account)
            .collect()
    };
    let without = |have: HashSet<[u8; 16]>, most: usize| -> Vec<[u8; 16]> {
        members
            .iter()
            .filter(|m| **m != *me && !have.contains(*m))
            .take(most)
            .copied()
            .collect()
    };
    if left || !gone.is_empty() || chain_id.is_none() {
        gone.extend(held.iter().filter_map(|h| {
            let out = h.account != *me && (h.dead || !listed.contains(&h.account));
            out.then(|| (h.account, h.bucket.unwrap_or(0)))
        }));
        gone.sort_unstable();
        gone.dedup();
        gone.truncate(MAX_GONE);
        return Ok(Some(AccountReply::ChainRekey {
            conv: conv.to_string(),
            new_chain: true,
            missing: without(alive(true), MAX_ARRIVALS),
            gone,
        }));
    }
    let missing = without(alive(false), MAX_MISSING);
    Ok((!missing.is_empty()).then(|| AccountReply::ChainRekey {
        conv: conv.to_string(),
        new_chain: false,
        missing,
        gone: Vec::new(),
    }))
}

/// Whether a post may go on `epoch` (`append`), and if not, what to do. It goes only on a
/// writer's newest chain, at its top, reaching exactly the members there are now. On a gk
/// chain whoever holds its epoch's key reads it, which is the group's to say, never these
/// tables' (C4): only "newest, at its top" is asked there.
pub(super) async fn chain_gate(
    store: &Store,
    w: &Writer,
    conv: &str,
    me: &[u8; 16],
    epoch: u32,
    members: &[[u8; 16]],
) -> Result<Option<AccountReply>> {
    let newest = match w.newest {
        Some(n) => chain_row(store, w.id, n).await?.map(|r| (n, r)),
        None => None,
    };
    let Some((n, (id, top, _))) = newest else {
        return owed_on_chain(store, conv, w.id, None, me, members, Vec::new()).await;
    };
    let (chain, index) = if is_gk(n) {
        gk_parts(epoch)
    } else {
        epoch_parts(epoch)
    };
    if chain as i32 != n || index as i16 != top {
        return Ok(Some(AccountReply::ChainRekey {
            conv: conv.to_string(),
            new_chain: false,
            missing: Vec::new(),
            gone: Vec::new(),
        }));
    }
    if is_gk(n) {
        return Ok(None);
    }
    owed_on_chain(store, conv, w.id, Some(id), me, members, Vec::new()).await
}

/// A `ChainPut`'s content.
pub(in super::super) struct ChainFrame {
    pub epoch: u32,
    pub self_wrap: Option<Vec<u8>>,
    pub step: Option<Vec<u8>>,
    pub link: Option<(u32, Vec<u8>)>,
    pub wraps: Vec<ChainRow>,
    pub buckets: Vec<BucketIn>,
    pub seals: Vec<ChainSeal>,
    pub last: bool,
}

/// Rows of the sizes `voipc_crypto::log` makes, and no other: the relay opens none of
/// them, but a row it cannot bound is a row a modified app sizes for it. A row on a gk chain
/// is a sharer's to a newcomer, and only of the hybrid shape (`PQ_ROW_BYTES`): one of the
/// static shape alone would open to whoever breaks X25519, from this database.
fn well_formed(put: &ChainFrame, me: &[u8; 16], gk: bool) -> bool {
    let row = |r: &[u8]| r.len() == ROW_BYTES;
    let wrap = |r: &[u8]| r.len() == if gk { PQ_ROW_BYTES } else { ROW_BYTES };
    put.self_wrap.as_deref().is_none_or(row)
        && put.step.as_deref().is_none_or(row)
        && put.link.as_ref().is_none_or(|(_, l)| row(l))
        && put
            .wraps
            .iter()
            .all(|w| wrap(&w.wrapped) && w.recipient != *me)
        && put.seals.iter().all(|s| row(&s.sealed))
        && put.buckets.iter().all(|b| {
            let mut seen = HashSet::new();
            (28..=MAX_LIST_BYTES).contains(&b.list.len())
                && b.seats.len() <= MAX_BUCKET_SEATS
                && b.seats.iter().filter(|s| s.recipient == *me).count() == 1
                && b.seats.iter().all(|s| seen.insert(s.recipient))
                && b.seats.iter().all(|s| {
                    s.wrapped.len()
                        == if s.recipient == *me {
                            OWN_ROW_BYTES
                        } else {
                            ROW_BYTES
                        }
                })
                && b.down.as_ref().is_none_or(|(_, l)| row(l))
                && i32::try_from(b.version).is_ok()
        })
        && put
            .seals
            .iter()
            .all(|s| i32::try_from(s.version).is_ok() && s.index <= MAX_CHAIN_STEPS)
        && put.wraps.iter().all(|w| w.index <= MAX_CHAIN_STEPS)
}

/// How many rows on `owner`'s gk chains the answer it owes `joiner` in `conv` has had; `None`
/// when it owes none.
async fn owed_rows(
    store: &Store,
    conv: &str,
    owner: &[u8; 16],
    joiner: &[u8; 16],
) -> Result<Option<i64>> {
    Ok(db!(store, pool => {
        sqlx::query_scalar("SELECT CAST(gk_rows AS BIGINT) FROM voipc_pending WHERE conv = $1 AND owner = $2 AND recipient = $3")
            .bind(conv)
            .bind(&owner[..])
            .bind(&joiner[..])
            .fetch_optional(pool)
            .await?
    }))
}

/// What a frame on a gk chain may carry (C4): a sharer's rows of its start to newcomers, at
/// index 0, and nothing else. Its start, seal and link came whole in `EpochChainStart`, and no
/// step is ever needed: a member reads the chain by the group's key.
fn gk_rows_only(put: &ChainFrame) -> bool {
    put.self_wrap.is_none()
        && put.step.is_none()
        && put.link.is_none()
        && put.buckets.is_empty()
        && put.seals.is_empty()
        && put.wraps.iter().all(|w| w.index == 0)
}

/// A frame as a sharer answers at a gk chain with, whether or not the chain is still here:
/// rows alone, at index 0, each of the hybrid shape, at an epoch of the gk range. A 0010
/// frame never carries a row of that size, so none of those is taken for one of these.
fn gk_shaped(put: &ChainFrame, me: &[u8; 16]) -> bool {
    gk_parts(put.epoch).0 > MAX_CHAIN && gk_rows_only(put) && well_formed(put, me, true)
}

/// A writer's gk tops: its gk chains no chain of its links to, which a sharer answers a
/// newcomer at. A link names the writer's highest chain (`chain_start`), so each top is the
/// newest of a run of its own, and a run outlives the hourly sweep only while an entry of it
/// is kept (`sweep_keys`), or for `HOLD_MS` after its start. The sweep keeps an entry while
/// it is among the channel's newest `kept_window` of those settled past `GRACE_MS` (3 days),
/// or is younger than that, or has `GRACE_MS` or less of its life left (`sweep_channel`): a
/// post whose writer set a timer of 3 to 6 days never settles. So a writer's tops here are at
/// most those `kept_window`, which every writer of the channel shares, and
/// `GK_STARTS_PER_EPOCH` (4) for each group epoch of the last 6 days and the hour to the next
/// sweep (and, in a channel whose window is not full, of the 3 days before retention ends),
/// each costing it a post and a self-wrap of its quota (about 61 B), so the quota caps them
/// at about 859k (50 MiB). All of them count, those in their grace too: their posts are ones
/// a newcomer reads (RV g4 review3, review4).
pub(in super::super) async fn gk_tops(store: &Store, writer: i32) -> Result<i64> {
    Ok(db!(store, pool => {
        sqlx::query_scalar(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_chains WHERE writer = $1 AND chain > $2 AND done = TRUE
               AND chain NOT IN (SELECT older FROM voipc_chains WHERE writer = $1 AND older IS NOT NULL)",
        )
        .bind(writer)
        .bind(MAX_CHAIN as i32)
        .fetch_one(pool)
        .await?
    }))
}

/// Whether this account's session shares history now, and whether it may.
pub(in super::super) struct Sharing {
    pub shares: bool,
    pub may: bool,
}

/// Files a frame of one of `me`'s chains, whole or not at all; also says who to tell: those
/// whose wait for an answer this ends, so a rotation tells nobody. What it holds a writer to:
///
/// - A chain's number only goes up, and it is not the newest until its last frame, so a
///   mass leave that takes several frames, or a crash in one, leaves the old chain in charge.
/// - A step goes only at `top + 1` of the newest chain, and to someone it has not reached.
/// - A bucket never grows: a version comes whole in one frame, and a new one has strictly
///   fewer people than the last. A seal goes only to a bucket's newest version.
/// - A row or a seal reaches only members, and a seal never someone gone or on an old key.
/// - A link, or a state below the top of a finished chain to someone holding nothing lower,
///   takes the right to share history: an honest app would not, this binds a modified one.
///
/// Who is in a bucket, and who was named, stay the writer's word: the relay cannot read it.
pub(in super::super) async fn chain_put(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    mut put: ChainFrame,
    sharing: Sharing,
) -> Result<(AccountReply, Vec<[u8; 16]>)> {
    let store = relay.store();
    let epoch = put.epoch;
    let refuse = |why: &str| Ok((refused("ChainPut", why), Vec::new()));
    let behind = || {
        Ok((
            AccountReply::ChainStored {
                conv: conv.to_string(),
                epoch,
                behind: true,
            },
            Vec::new(),
        ))
    };
    if !relay.cloud {
        return refuse("This server keeps no messages.");
    }
    if !is_channel(conv) {
        return refuse("not a channel's log");
    }
    let Some(members) = members(relay, conv, &me.0).await? else {
        return refuse("not a conversation of yours");
    };
    let writer = writer_of(store, conv, &me.0).await?;
    let gk = match &writer {
        Some(w) => gk_chain(store, w.id, epoch).await?.is_some(),
        None => false,
    };
    if !well_formed(&put, &me.0, gk) {
        // A sharer's rows at a gk chain the hourly sweep took since its app read its chains:
        // `behind`, as before the hybrid rows, and the app reads them again and answers at
        // those left. Refused, the whole answer went, and the posts waiting behind it (RV g4
        // review3). Of any other shape, or at an epoch no gk chain could have, it is still
        // malformed.
        if !gk && gk_shaped(&put, &me.0) {
            if !sharing.may {
                return refuse("Sharing history takes a privilege you do not hold.");
            }
            return behind();
        }
        return refuse("malformed");
    }
    let (chain, index) = if gk {
        gk_parts(epoch)
    } else {
        epoch_parts(epoch)
    };
    if gk && !gk_rows_only(&put) {
        return refuse("malformed");
    }
    if gk && !sharing.may {
        return refuse("Sharing history takes a privilege you do not hold.");
    }
    if index > MAX_CHAIN_STEPS {
        return behind();
    }
    let chain_no = chain as i32;
    let row = match &writer {
        Some(w) => chain_row(store, w.id, chain_no).await?,
        None => None,
    };
    let (top, done) = row.map_or((0, false), |(_, t, d)| (t as u32, d));
    let newest = writer.as_ref().and_then(|w| w.newest);

    let now = util::now();
    let hour = now / 3600;
    if row.is_some() {
        if put.self_wrap.is_some() || put.link.is_some() {
            return behind();
        }
        if done && (!put.buckets.is_empty() || !put.seals.is_empty()) {
            return behind();
        }
    } else {
        if put.self_wrap.is_none() {
            return behind();
        }
        if let Some(w) = &writer {
            // 0010 chains go up among themselves: a gk chain's number is of another range,
            // and a 0010 chain made after the switch went off lies below it (K1)
            let highest: Option<i32> = db!(store, pool => {
                sqlx::query_scalar("SELECT MAX(chain) FROM voipc_chains WHERE writer = $1 AND chain <= $2")
                    .bind(w.id)
                    .bind(MAX_CHAIN as i32)
                    .fetch_one(pool)
                    .await?
            });
            let newest = newest.filter(|n| !is_gk(*n));
            if highest.max(newest).is_some_and(|h| chain_no <= h) {
                return behind();
            }
            let (at, n): (i64, i32) = db!(store, pool => {
                sqlx::query_as("SELECT hour, new_this_hour FROM voipc_writers WHERE id = $1")
                    .bind(w.id)
                    .fetch_one(pool)
                    .await?
            });
            if at == hour && i64::from(n) >= NEW_EPOCHS_PER_HOUR {
                return refuse("Too many new keys for this conversation; try again later.");
            }
        }
        if put.link.is_some() && !sharing.may {
            return refuse("Sharing history takes a privilege you do not hold.");
        }
        if let Some((older, _)) = &put.link {
            let known = match &writer {
                Some(w) if *older < chain => chain_row(store, w.id, *older as i32).await?,
                _ => None,
            };
            if known.is_none() {
                return behind();
            }
        }
    }
    if put.step.is_some() {
        let on_the_newest = !done || newest == Some(chain_no);
        if index != top + 1 || !on_the_newest || (!done && index > 1) {
            return behind();
        }
    } else if index != top {
        return behind();
    }
    let listed: HashSet<&[u8; 16]> = members.iter().collect();
    // A frame of rows alone is an answer to joiners, made a moment ago: someone who left
    // since is out of it, and the rest are still owed it
    if row.is_some() && put.step.is_none() && put.buckets.is_empty() && put.seals.is_empty() {
        put.wraps.retain(|w| listed.contains(&w.recipient));
    }
    if put
        .wraps
        .iter()
        .any(|w| w.index > index || !listed.contains(&w.recipient))
    {
        return behind();
    }
    // A row on a gk chain is a sharer's to a newcomer: for someone else, so not charged to the
    // sharer's quota (RV g4 review). What bounds them instead: one goes only to a joiner this
    // writer owes an answer, which only a seat taken files (`take_seats`), and to each per
    // answer owed at most the writer's gk tops here and `GK_ROWS_SLACK` more: an honest app
    // answers at every top (RV g4 review2), and `gk_tops` says what bounds those. The rest
    // are dropped, as rows to a leaver are: an answer that goes round again finds its rows
    // stored. `ends`: whose wait a last frame ends, which a row dropped for the bound still
    // does.
    let mut ends: Vec<[u8; 16]> = put.wraps.iter().map(|w| w.recipient).collect();
    if let (true, Some(w)) = (gk, &writer) {
        let mut owed = HashMap::new();
        for r in &put.wraps {
            if let Some(n) = owed_rows(store, conv, &me.0, &r.recipient).await? {
                owed.insert(r.recipient, n);
            }
        }
        ends.retain(|r| owed.contains_key(r));
        // The tops are read only once someone is past the slack: an answer at a few never does
        let limit = if owed.values().any(|n| *n >= GK_ROWS_SLACK) {
            gk_tops(store, w.id).await? + GK_ROWS_SLACK
        } else {
            GK_ROWS_SLACK
        };
        put.wraps
            .retain(|w| owed.get(&w.recipient).is_some_and(|n| *n < limit));
    }
    // On a finished chain: whoever a state reaches already holds it, or is new at the top.
    if let (Some((id, _, true)), Some(w)) = (row, &writer) {
        if put.step.is_some() {
            let alive: HashSet<[u8; 16]> = holders(store, w.id, id)
                .await?
                .into_iter()
                .filter(|h| !h.dead)
                .map(|h| h.account)
                .collect();
            if put.wraps.iter().all(|r| alive.contains(&r.recipient)) {
                return refuse("A step needs someone new to give it to.");
            }
        }
        if !sharing.may {
            for r in &put.wraps {
                if r.index > top {
                    continue;
                }
                let lowest = lowest_on_chain(store, w.id, id, &r.recipient).await?;
                if lowest.is_none_or(|l| i64::from(l) > i64::from(r.index)) {
                    return refuse("Sharing history takes a privilege you do not hold.");
                }
            }
        }
    }

    // What is there of the buckets, to hold this frame's against
    let (mut newest_version, seats_now): (HashMap<i64, i32>, Vec<SeatRow>) = match &writer {
        Some(w) if !put.buckets.is_empty() || !put.seals.is_empty() => {
            let versions: Vec<(i64, i32)> = db!(store, pool => {
                sqlx::query_as("SELECT bucket, MAX(version) FROM voipc_bucket_lists WHERE writer = $1 GROUP BY bucket")
                    .bind(w.id)
                    .fetch_all(pool)
                    .await?
            });
            let seats = db!(store, pool => {
                sqlx::query_as("SELECT recipient, bucket, version, dead FROM voipc_seats WHERE writer = $1")
                    .bind(w.id)
                    .fetch_all(pool)
                    .await?
            });
            (versions.into_iter().collect(), seats)
        }
        _ => (HashMap::new(), Vec::new()),
    };
    let mut new_buckets = 0;
    for b in &put.buckets {
        if b.seats
            .iter()
            .any(|s| s.recipient != me.0 && !listed.contains(&s.recipient))
        {
            return behind();
        }
        let (id, version) = (b.bucket as i64, b.version as i32);
        match newest_version.get(&id).copied() {
            None => {
                if b.down.is_some() {
                    return refuse("malformed");
                }
                new_buckets += 1;
            }
            Some(last) if version <= last => return behind(),
            Some(last) => {
                if !b
                    .down
                    .as_ref()
                    .is_some_and(|(old, _)| *old as i64 == i64::from(last))
                {
                    return refuse("A bucket's new version needs its way down.");
                }
                let was: HashSet<&[u8]> = seats_now
                    .iter()
                    .filter(|s| s.1 == id && s.2 == last && s.0.as_slice() != me.0)
                    .map(|s| s.0.as_slice())
                    .collect();
                let now_in: HashSet<&[u8]> = b
                    .seats
                    .iter()
                    .filter(|s| s.recipient != me.0)
                    .map(|s| &s.recipient[..])
                    .collect();
                if !now_in.is_subset(&was) || now_in.len() >= was.len() {
                    return refuse("A bucket's new version only ever loses people.");
                }
            }
        }
        newest_version.insert(id, version);
    }
    if new_buckets > MAX_NEW_BUCKETS {
        // Unless none is live: a first post is all buckets
        let live = match newest {
            Some(n) => {
                let w = writer.as_ref().map_or(0, |w| w.id);
                match chain_row(store, w, n).await? {
                    Some((id, ..)) => {
                        db!(store, pool => {
                            sqlx::query_scalar::<_, i64>("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_seals WHERE chain_id = $1")
                                .bind(id)
                                .fetch_one(pool)
                                .await?
                        }) > 0
                    }
                    None => false,
                }
            }
            None => false,
        };
        if live {
            return refuse("Too many new buckets at once.");
        }
    }
    let mut gone = Vec::new();
    for s in &put.seals {
        if s.index > index || newest_version.get(&(s.bucket as i64)) != Some(&(s.version as i32)) {
            return behind();
        }
        gone.extend(
            seats_now
                .iter()
                .filter(|r| r.1 == s.bucket as i64 && r.2 == s.version as i32)
                .filter(|r| {
                    let who = id16(r.0.clone());
                    who != me.0 && (r.3 || !listed.contains(&who))
                })
                .map(|r| (id16(r.0.clone()), s.bucket)),
        );
    }
    if !gone.is_empty() {
        let w = writer.as_ref().map_or(0, |w| w.id);
        let id = match newest {
            Some(n) => chain_row(store, w, n).await?.map(|r| r.0),
            None => None,
        };
        let answer = owed_on_chain(store, conv, w, id, &me.0, &members, gone).await?;
        return Ok((
            answer.unwrap_or_else(|| refused("ChainPut", "gone")),
            Vec::new(),
        ));
    }

    let len = |o: &Option<Vec<u8>>| o.as_ref().map_or(0, |v| v.len()) as i64;
    let seat_bytes: i64 = put
        .buckets
        .iter()
        .flat_map(|b| &b.seats)
        .map(|s| s.wrapped.len() as i64)
        .sum();
    let wrap_bytes: i64 = put.wraps.iter().map(|w| w.wrapped.len() as i64).sum();
    let other_bytes: i64 = len(&put.self_wrap)
        + len(&put.step)
        + put.link.as_ref().map_or(0, |(_, l)| l.len() as i64)
        + if gk { 0 } else { wrap_bytes }
        + put.seals.iter().map(|s| s.sealed.len() as i64).sum::<i64>()
        + put
            .buckets
            .iter()
            .map(|b| (b.list.len() + b.down.as_ref().map_or(0, |(_, l)| l.len())) as i64)
            .sum::<i64>();
    forget_room(relay, &me);
    if !gk && used_bytes(relay, &me).await? + seat_bytes + other_bytes > relay.quota {
        return refuse("Your stored messages are over this server's limit.");
    }
    let finishes = put.last && !done;
    if finishes && newest.is_some_and(|n| is_gk(n) == is_gk(chain_no) && chain_no <= n) {
        return behind();
    }
    let mut told = Vec::new();
    let writer_id: i32 = db!(store, pool => {
        let mut tx = pool.begin().await?;
        let writer_id: i32 = sqlx::query_scalar(
            "INSERT INTO voipc_writers (conv, owner, shares) VALUES ($1, $2, $3)
             ON CONFLICT (conv, owner) DO UPDATE SET shares = excluded.shares RETURNING id",
        )
        .bind(conv)
        .bind(&me.0[..])
        .bind(sharing.shares)
        .fetch_one(&mut *tx)
        .await?;
        let chain_id: i32 = match row {
            Some((id, ..)) => id,
            None => {
                sqlx::query(
                    "UPDATE voipc_writers SET new_this_hour = CASE WHEN hour = $1 THEN new_this_hour + 1 ELSE 1 END, hour = $1 WHERE id = $2",
                )
                .bind(hour)
                .bind(writer_id)
                .execute(&mut *tx)
                .await?;
                sqlx::query_scalar(
                    "INSERT INTO voipc_chains (writer, chain, top, self_wrap, older, link, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
                )
                .bind(writer_id)
                .bind(chain_no)
                .bind(0i16)
                .bind(put.self_wrap.as_deref())
                .bind(put.link.as_ref().map(|(o, _)| *o as i32))
                .bind(put.link.as_ref().map(|(_, l)| l.as_slice()))
                .bind(now)
                .fetch_one(&mut *tx)
                .await?
            }
        };
        if let Some(step) = &put.step {
            sqlx::query("INSERT INTO voipc_chain_steps (chain_id, idx, sealed) VALUES ($1, $2, $3)")
                .bind(chain_id)
                .bind((index - 1) as i16)
                .bind(step.as_slice())
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE voipc_chains SET top = $1 WHERE id = $2")
                .bind(index as i16)
                .bind(chain_id)
                .execute(&mut *tx)
                .await?;
        }
        for w in &put.wraps {
            // The lowest index they ever held, and over a row their old key held
            let wrote = sqlx::query(
                "INSERT INTO voipc_chain_wraps (writer, recipient, chain_id, idx, wrapped) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (writer, recipient, chain_id) DO UPDATE SET idx = excluded.idx, wrapped = excluded.wrapped, dead = FALSE
                 WHERE excluded.idx < voipc_chain_wraps.idx OR voipc_chain_wraps.dead",
            )
            .bind(writer_id)
            .bind(&w.recipient[..])
            .bind(chain_id)
            .bind(w.index as i16)
            .bind(w.wrapped.as_slice())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if gk && wrote > 0 {
                sqlx::query("UPDATE voipc_pending SET gk_rows = gk_rows + 1 WHERE conv = $1 AND owner = $2 AND recipient = $3")
                    .bind(conv)
                    .bind(&me.0[..])
                    .bind(&w.recipient[..])
                    .execute(&mut *tx)
                    .await?;
            }
        }
        for b in &put.buckets {
            for s in &b.seats {
                sqlx::query("INSERT INTO voipc_seats (writer, recipient, bucket, version, wrapped) VALUES ($1, $2, $3, $4, $5)")
                    .bind(writer_id)
                    .bind(&s.recipient[..])
                    .bind(b.bucket as i64)
                    .bind(b.version as i32)
                    .bind(s.wrapped.as_slice())
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("INSERT INTO voipc_bucket_lists (writer, bucket, version, sealed, chain_id, created_at) VALUES ($1, $2, $3, $4, $5, $6)")
                .bind(writer_id)
                .bind(b.bucket as i64)
                .bind(b.version as i32)
                .bind(b.list.as_slice())
                .bind(chain_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            if let Some((old, link)) = &b.down {
                sqlx::query("INSERT INTO voipc_bucket_links (writer, bucket, version, old, link) VALUES ($1, $2, $3, $4, $5)")
                    .bind(writer_id)
                    .bind(b.bucket as i64)
                    .bind(b.version as i32)
                    .bind(*old as i32)
                    .bind(link.as_slice())
                    .execute(&mut *tx)
                    .await?;
            }
        }
        for s in &put.seals {
            sqlx::query(
                "INSERT INTO voipc_seals (chain_id, bucket, version, idx, sealed) VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
            )
            .bind(chain_id)
            .bind(s.bucket as i64)
            .bind(s.version as i32)
            .bind(s.index as i16)
            .bind(s.sealed.as_slice())
            .execute(&mut *tx)
            .await?;
        }
        // The last frame of an answer ends the wait of whom it names, and not a frame before:
        // the rest could be lost, and a reader told now reads past chains with no row yet. A
        // writer who does not share owes nobody more than the next post's row.
        if put.last && !sharing.shares {
            let answered: Vec<Vec<u8>> = sqlx::query_scalar("DELETE FROM voipc_pending WHERE conv = $1 AND owner = $2 RETURNING recipient")
                .bind(conv)
                .bind(&me.0[..])
                .fetch_all(&mut *tx)
                .await?;
            told.extend(answered.into_iter().map(id16));
        } else if put.last {
            for r in &ends {
                let answered = sqlx::query("DELETE FROM voipc_pending WHERE conv = $1 AND owner = $2 AND recipient = $3")
                    .bind(conv)
                    .bind(&me.0[..])
                    .bind(&r[..])
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
                if answered > 0 {
                    told.push(*r);
                }
            }
        }
        sqlx::query("UPDATE voipc_writers SET key_bytes = key_bytes + $1, open_bytes = open_bytes + $2 WHERE id = $3")
            .bind(seat_bytes / 2 + other_bytes)
            .bind(seat_bytes - seat_bytes / 2)
            .bind(writer_id)
            .execute(&mut *tx)
            .await?;
        if finishes {
            sqlx::query("UPDATE voipc_chains SET done = TRUE WHERE id = $1")
                .bind(chain_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE voipc_writers SET newest_chain = $1, open_bytes = 0, last_post_hour = $2 WHERE id = $3")
                .bind(chain_no)
                .bind(hour)
                .bind(writer_id)
                .execute(&mut *tx)
                .await?;
            // Who stayed through a rotation reads the old version by its link: their
            // old row can go, and only a leaver's stays. Not before now, or a chain
            // that is never finished would take their way in with it.
            let made: HashMap<i64, i32> = sqlx::query_as::<_, (i64, i32)>("SELECT bucket, version FROM voipc_bucket_lists WHERE writer = $1 AND chain_id = $2")
                .bind(writer_id)
                .bind(chain_id)
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .collect();
            if !made.is_empty() {
                let seats: Vec<(Vec<u8>, i64, i32)> = sqlx::query_as("SELECT recipient, bucket, version FROM voipc_seats WHERE writer = $1")
                    .bind(writer_id)
                    .fetch_all(&mut *tx)
                    .await?;
                let stayed: HashSet<(&[u8], i64)> = seats
                    .iter()
                    .filter(|s| made.get(&s.1) == Some(&s.2))
                    .map(|s| (s.0.as_slice(), s.1))
                    .collect();
                let replaced: Vec<&(Vec<u8>, i64, i32)> = seats
                    .iter()
                    .filter(|s| {
                        made.get(&s.1).is_some_and(|v| s.2 < *v)
                            && stayed.contains(&(s.0.as_slice(), s.1))
                    })
                    .collect();
                for s in replaced {
                    sqlx::query("DELETE FROM voipc_seats WHERE writer = $1 AND recipient = $2 AND bucket = $3 AND version = $4")
                        .bind(writer_id)
                        .bind(s.0.as_slice())
                        .bind(s.1)
                        .bind(s.2)
                        .execute(&mut *tx)
                        .await?;
                }
                for (b, v) in &made {
                    sqlx::query("DELETE FROM voipc_bucket_lists WHERE writer = $1 AND bucket = $2 AND version < $3")
                        .bind(writer_id)
                        .bind(*b)
                        .bind(*v)
                        .execute(&mut *tx)
                        .await?;
                }
            }
        }
        tx.commit().await?;
        writer_id
    });
    if finishes {
        recount(store, writer_id).await?;
    }
    Ok((
        AccountReply::ChainStored {
            conv: conv.to_string(),
            epoch,
            behind: false,
        },
        told,
    ))
}

/// An `EpochChainStart`'s content: a gk chain's one frame (C4).
pub(in super::super) struct GkChainStart {
    pub epoch: u32,
    pub self_wrap: Vec<u8>,
    pub link: Option<(u32, Vec<u8>)>,
    pub group: String,
    pub gen: [u8; 16],
    pub gk_epoch: u32,
    pub sealed: Vec<u8>,
    pub last: bool,
}

/// Files a gk chain (C4): its start for our other devices, a sharer's link, and the chain's
/// state sealed once under the key of the group's epoch it lives in, in one transaction. It
/// is our newest chain from here, and a post goes on it at its top. Held to:
///
/// - The group is the channel log's own, and the epoch its head's, or the one before until
///   `HOLD_MS` after the opening that ended it, while its seals are kept. The sweep keeps an
///   epoch `HOLD_MS` + 2 min past that opening, and from here this chain keeps it.
/// - gk chains go up among themselves, numbered past every 0010 chain.
/// - Not `NEW_EPOCHS_PER_HOUR`: a start comes once per gk epoch and hour, and the group's
///   epochs bound those (`GK_STARTS_PER_EPOCH`).
/// - A link takes the right to share history, and names the writer's highest chain.
///
/// The number, the count per epoch and the link are held in the insert's own transaction,
/// under the writer's row: two sessions of one account cannot both pass on one view.
pub(in super::super) async fn chain_start(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    s: GkChainStart,
    sharing: Sharing,
) -> Result<(AccountReply, Vec<[u8; 16]>)> {
    let store = relay.store();
    let refuse = |why: &str| Ok((refused("EpochChainStart", why), Vec::new()));
    let behind = || {
        Ok((
            AccountReply::ChainStored {
                conv: conv.to_string(),
                epoch: s.epoch,
                behind: true,
            },
            Vec::new(),
        ))
    };
    if !relay.cloud {
        return refuse("This server keeps no messages.");
    }
    if !is_channel(conv) {
        return refuse("not a channel's log");
    }
    if members(relay, conv, &me.0).await?.is_none() {
        return refuse("not a conversation of yours");
    }
    let (chain, index) = gk_parts(s.epoch);
    let row = |r: &[u8]| r.len() == ROW_BYTES;
    if s.group != conv
        || !s.last
        || chain <= MAX_CHAIN
        || index != u32::from(s.link.is_some())
        || !row(&s.self_wrap)
        || s.sealed.len() != CHAIN_SEAL_BYTES
        || s.link.as_ref().is_some_and(|(_, l)| !row(l))
    {
        return refuse("malformed");
    }
    if s.link.is_some() && !sharing.may {
        return refuse("Sharing history takes a privilege you do not hold.");
    }
    let chain_no = chain as i32;
    let bytes =
        (s.self_wrap.len() + s.sealed.len() + s.link.as_ref().map_or(0, |(_, l)| l.len())) as i64;
    forget_room(relay, &me);
    if used_bytes(relay, &me).await? + bytes > relay.quota {
        return refuse("Your stored messages are over this server's limit.");
    }
    let now = util::now();
    // Header times are the keyholder's seconds
    let held_since = (now_ms() - HOLD_MS as i64) / 1000;
    let mut told = Vec::new();
    let filed: bool = db!(store, pool => {
        let mut tx = pool.begin().await?;
        let writer_id: i32 = sqlx::query_scalar(
            "INSERT INTO voipc_writers (conv, owner, shares) VALUES ($1, $2, $3)
             ON CONFLICT (conv, owner) DO UPDATE SET shares = excluded.shares RETURNING id",
        )
        .bind(conv)
        .bind(&me.0[..])
        .bind(sharing.shares)
        .fetch_one(&mut *tx)
        .await?;
        // The writer's row is this transaction's from here to its end: Postgres holds the
        // upsert's lock on it, and SQLite has one writer at a time. So what is held below is
        // what gets filed: two sessions of one account starting at once no longer both pass
        // on one view, the second reads what the first filed (RV g4 review3). Each way out
        // rolls back at once, so the lock is not held until the connection is next used.
        let highest: Option<i32> =
            sqlx::query_scalar("SELECT MAX(chain) FROM voipc_chains WHERE writer = $1")
                .bind(writer_id)
                .fetch_one(&mut *tx)
                .await?;
        // gk chains go up among themselves, and lie above every 0010 chain
        if highest.is_some_and(|h| chain_no <= h) {
            tx.rollback().await?;
            return behind();
        }
        let starts: i64 = sqlx::query_scalar(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gk_chains g JOIN voipc_chains c ON c.id = g.chain_id
              WHERE c.writer = $1 AND g.grp = $2 AND g.gen = $3 AND g.epoch = $4",
        )
        .bind(writer_id)
        .bind(conv)
        .bind(&s.gen[..])
        .bind(i64::from(s.gk_epoch))
        .fetch_one(&mut *tx)
        .await?;
        if starts >= GK_STARTS_PER_EPOCH {
            tx.rollback().await?;
            return refuse("Too many new keys for this conversation; try again later.");
        }
        // A link names the writer's highest chain, as an honest app's does (`make_gk_chain`):
        // a chain then has one link to it at most, and each gk top is a run of its own that
        // lives only while an entry of it is kept. Two links to one chain would be two tops of
        // one run, kept by its one entry, and rows to newcomers are bounded by tops
        // (`chain_put`).
        // A link to no chain (none yet, or a number past any) is behind too, as before the
        // rule moved here (RV g4 review4)
        if s
            .link
            .as_ref()
            .is_some_and(|(older, _)| highest.is_none() || highest != i32::try_from(*older).ok())
        {
            tx.rollback().await?;
            return behind();
        }
        let chain_id: i32 = sqlx::query_scalar(
            "INSERT INTO voipc_chains (writer, chain, top, done, self_wrap, older, link, created_at) VALUES ($1, $2, $3, TRUE, $4, $5, $6, $7) RETURNING id",
        )
        .bind(writer_id)
        .bind(chain_no)
        .bind(index as i16)
        .bind(s.self_wrap.as_slice())
        .bind(s.link.as_ref().map(|(o, _)| *o as i32))
        .bind(s.link.as_ref().map(|(_, l)| l.as_slice()))
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        let kept = sqlx::query(
            "INSERT INTO voipc_gk_chains (chain_id, grp, gen, epoch, idx, sealed)
             SELECT $1, $2, $3, $4, $5, $6
              WHERE EXISTS (SELECT 1 FROM voipc_gk_groups g WHERE g.grp = $2 AND g.gen = $3
                AND (g.head_epoch = $4 OR (g.head_epoch = $4 + 1 AND EXISTS (SELECT 1 FROM voipc_gk_headers h
                  WHERE h.grp = $2 AND h.gen = $3 AND h.epoch = g.head_epoch AND h.j = 0 AND h.time >= $7))))
                AND EXISTS (SELECT 1 FROM voipc_gk_seals x WHERE x.grp = $2 AND x.gen = $3 AND x.epoch = $4
                  AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = x.grp AND p.commit_id = x.commit_id))",
        )
        .bind(chain_id)
        .bind(conv)
        .bind(&s.gen[..])
        .bind(i64::from(s.gk_epoch))
        .bind(index as i16)
        .bind(s.sealed.as_slice())
        .bind(held_since)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if kept == 1 {
            sqlx::query("UPDATE voipc_writers SET newest_chain = $1, last_post_hour = $2, key_bytes = key_bytes + $3 WHERE id = $4")
                .bind(chain_no)
                .bind(now / 3600)
                .bind(bytes)
                .bind(writer_id)
                .execute(&mut *tx)
                .await?;
            // A writer who does not share owes nobody more than this
            if !sharing.shares {
                let answered: Vec<Vec<u8>> = sqlx::query_scalar("DELETE FROM voipc_pending WHERE conv = $1 AND owner = $2 RETURNING recipient")
                    .bind(conv)
                    .bind(&me.0[..])
                    .fetch_all(&mut *tx)
                    .await?;
                told.extend(answered.into_iter().map(id16));
            }
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        kept == 1
    });
    if !filed {
        return refuse("That epoch's key is gone here; the next post starts anew.");
    }
    Ok((
        AccountReply::ChainStored {
            conv: conv.to_string(),
            epoch: s.epoch,
            behind: false,
        },
        told,
    ))
}

/// A gk chain's seal as kept: index, group, generation, epoch, seal.
type GkChainRow = (i16, String, Vec<u8>, i64, Vec<u8>);

/// The gk seals of `chains` of a channel a member reads (C4): each `(owner, chain)` with a
/// `voipc_gk_chains` row; a chain with none is a 0010 one and gets no key. Every stored
/// member of the conversation is served: who opens a seal is the group key's to say.
pub(in super::super) async fn gk_chain_keys(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    chains: &[([u8; 16], u32)],
) -> Result<AccountReply> {
    if !is_channel(conv) || !is_member(relay, conv, &me.0).await? {
        return Ok(refused("EpochChainKeys", "not a conversation of yours"));
    }
    if chains.len() > CHAIN_KEYS_MAX {
        return Ok(refused("EpochChainKeys", "too many chains at once"));
    }
    let mut keys = Vec::new();
    for (owner, chain) in chains {
        let Ok(chain_no) = i32::try_from(*chain) else {
            continue;
        };
        let row: Option<GkChainRow> = db!(relay.store(), pool => {
            sqlx::query_as(
                "SELECT g.idx, g.grp, g.gen, g.epoch, g.sealed FROM voipc_gk_chains g
                   JOIN voipc_chains c ON c.id = g.chain_id JOIN voipc_writers w ON w.id = c.writer
                  WHERE w.conv = $1 AND w.owner = $2 AND c.chain = $3",
            )
            .bind(conv)
            .bind(&owner[..])
            .bind(chain_no)
            .fetch_optional(pool)
            .await?
        });
        let Some((index, group, gen, epoch, sealed)) = row else {
            continue;
        };
        let (Ok(index), Ok(gen), Ok(epoch)) = (
            u8::try_from(index),
            <[u8; 16]>::try_from(gen),
            u32::try_from(epoch),
        ) else {
            continue;
        };
        keys.push(GkChainKey {
            owner: *owner,
            chain: *chain,
            index,
            group,
            gen,
            epoch,
            sealed,
        });
    }
    Ok(AccountReply::EpochChainKeys {
        conv: conv.to_string(),
        keys,
    })
}

/// A writer's rows, counted again: the running count only goes up between sweeps, and
/// this is what brings it back. Seat rows at half: a first post in 300 channels at 5000
/// seats is then 45 MB of a 50 MB quota, where whole it would stop at 166 channels, and
/// free it would be 354 MB on Postgres from one account with nothing to stop it. Rows on gk
/// chains not at all: they are a sharer's to newcomers, bounded per answer owed (`chain_put`).
pub(in super::super) async fn recount(store: &Store, writer: i32) -> Result<()> {
    db!(store, pool => {
        sqlx::query(
            "UPDATE voipc_writers SET key_bytes =
                COALESCE((SELECT CAST(SUM(LENGTH(wrapped)) AS BIGINT) FROM voipc_seats WHERE writer = $1), 0) / 2
              + COALESCE((SELECT CAST(SUM(LENGTH(r.wrapped)) AS BIGINT) FROM voipc_chain_wraps r JOIN voipc_chains c ON c.id = r.chain_id
                  WHERE r.writer = $1 AND c.chain <= $2), 0)
              + COALESCE((SELECT CAST(SUM(LENGTH(sealed)) AS BIGINT) FROM voipc_bucket_lists WHERE writer = $1), 0)
              + COALESCE((SELECT CAST(SUM(LENGTH(link)) AS BIGINT) FROM voipc_bucket_links WHERE writer = $1), 0)
              + COALESCE((SELECT CAST(SUM(LENGTH(self_wrap) + COALESCE(LENGTH(link), 0)) AS BIGINT) FROM voipc_chains WHERE writer = $1), 0)
              + COALESCE((SELECT CAST(SUM(LENGTH(s.sealed)) AS BIGINT) FROM voipc_seals s JOIN voipc_chains c ON c.id = s.chain_id WHERE c.writer = $1), 0)
              + COALESCE((SELECT CAST(SUM(LENGTH(s.sealed)) AS BIGINT) FROM voipc_chain_steps s JOIN voipc_chains c ON c.id = s.chain_id WHERE c.writer = $1), 0)
              WHERE id = $1",
        )
        .bind(writer)
        .bind(MAX_CHAIN as i32)
        .execute(pool)
        .await?;
    });
    Ok(())
}

/// The lowest index `who` can start from on a chain, by a row of their own or a seat.
async fn lowest_on_chain(
    store: &Store,
    writer: i32,
    chain_id: i32,
    who: &[u8; 16],
) -> Result<Option<i16>> {
    let direct: Option<i16> = db!(store, pool => {
        sqlx::query_scalar("SELECT idx FROM voipc_chain_wraps WHERE writer = $1 AND recipient = $2 AND chain_id = $3 AND dead = FALSE")
            .bind(writer)
            .bind(&who[..])
            .bind(chain_id)
            .fetch_optional(pool)
            .await?
    });
    let sealed: Option<i16> = db!(store, pool => {
        sqlx::query_scalar(
            "SELECT MIN(s.idx) FROM voipc_seats t JOIN voipc_seals s ON s.chain_id = $3 AND s.bucket = t.bucket AND s.version <= t.version
              WHERE t.writer = $1 AND t.recipient = $2 AND t.dead = FALSE",
        )
        .bind(writer)
        .bind(&who[..])
        .bind(chain_id)
        .fetch_one(pool)
        .await?
    });
    Ok(match (direct, sealed) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    })
}

/// A writer's chains as far as reaching them goes: `(id, older)` by the wire's number.
async fn chain_map(store: &Store, writer: i32) -> Result<HashMap<i32, (i32, Option<i32>)>> {
    let rows: Vec<(i32, i32, Option<i32>)> = db!(store, pool => {
        sqlx::query_as("SELECT chain, id, older FROM voipc_chains WHERE writer = $1")
            .bind(writer)
            .fetch_all(pool)
            .await?
    });
    Ok(rows.into_iter().map(|(c, id, o)| (c, (id, o))).collect())
}

/// The chains of a writer `who` holds the start of, which is what a run of links opens down
/// from: a writer who shares, and someone who was given that. Empty if the writer never
/// wrote a link.
async fn starts_held(
    store: &Store,
    writer: i32,
    who: &[u8; 16],
    chains: &HashMap<i32, (i32, Option<i32>)>,
) -> Result<HashSet<i32>> {
    if chains.values().all(|(_, older)| older.is_none()) {
        return Ok(HashSet::new());
    }
    let direct: Vec<i32> = db!(store, pool => {
        sqlx::query_scalar("SELECT chain_id FROM voipc_chain_wraps WHERE writer = $1 AND recipient = $2 AND idx = 0 AND dead = FALSE")
            .bind(writer)
            .bind(&who[..])
            .fetch_all(pool)
            .await?
    });
    let sealed: Vec<i32> = db!(store, pool => {
        sqlx::query_scalar(
            "SELECT DISTINCT s.chain_id FROM voipc_seats t
               JOIN voipc_chains c ON c.writer = t.writer
               JOIN voipc_seals s ON s.chain_id = c.id AND s.bucket = t.bucket AND s.version <= t.version AND s.idx = 0
              WHERE t.writer = $1 AND t.recipient = $2 AND t.dead = FALSE",
        )
        .bind(writer)
        .bind(&who[..])
        .fetch_all(pool)
        .await?
    });
    Ok(direct.into_iter().chain(sealed).collect())
}

/// Chains a run of links opens from the starts `held`: only someone given the start of a
/// chain, never someone given a later state of it, which is what keeps a joiner under
/// share-off out of what came before them, even once that writer turns sharing on.
fn run_below(chains: &HashMap<i32, (i32, Option<i32>)>, held: &HashSet<i32>) -> HashSet<i32> {
    let mut out = HashSet::new();
    for (chain, (id, _)) in chains {
        if !held.contains(id) {
            continue;
        }
        let mut at = chains.get(chain).and_then(|(_, older)| *older);
        while let Some(c) = at {
            if !out.insert(c) {
                break;
            }
            at = chains.get(&c).and_then(|(_, older)| *older);
        }
    }
    out
}

/// The chains from just above `from` up to the nearest one whose start is `held`, or none.
/// Two can link down to one chain: a chain never finished, and the one its writer made instead,
/// which is why this goes up every way there is and not only the lowest.
pub(super) fn run_up(
    chains: &HashMap<i32, (i32, Option<i32>)>,
    held: &HashSet<i32>,
    from: i32,
) -> Vec<i32> {
    let mut above: HashMap<i32, Vec<i32>> = HashMap::new();
    for (chain, (_, older)) in chains {
        if let Some(older) = older {
            above.entry(*older).or_default().push(*chain);
        }
    }
    let mut came_from: HashMap<i32, i32> = HashMap::new();
    let mut level = vec![from];
    while !level.is_empty() {
        let mut next = Vec::new();
        for at in level {
            let mut ups = above.remove(&at).unwrap_or_default();
            ups.sort_unstable();
            for up in ups {
                if came_from.contains_key(&up) {
                    continue;
                }
                came_from.insert(up, at);
                if chains.get(&up).is_some_and(|(id, _)| held.contains(id)) {
                    let mut path = vec![up];
                    let mut c = up;
                    while let Some(below) = came_from.get(&c).filter(|b| **b != from) {
                        path.push(*below);
                        c = *below;
                    }
                    path.reverse();
                    return path;
                }
                next.push(up);
            }
        }
        level = next;
    }
    Vec::new()
}

/// What a reader can open of one writer's entries, found as a page of them is read.
struct Reach {
    writer: Option<i32>,
    /// Whether an entry's epoch is on a gk chain, by `epoch >> 1`: every stored member may
    /// be able to open those, by the group's key (C4). Asked only of a writer with one.
    gk: HashMap<u32, bool>,
    has_gk: Option<bool>,
    lowest: HashMap<i32, Option<i16>>,
    run: Option<HashSet<i32>>,
    /// Keys of a version before chains that this reader holds from this writer, the
    /// epochs: read once a writer, and almost always none.
    old: Option<HashSet<i64>>,
}

impl Reach {
    async fn of(store: &Store, conv: &str, owner: &[u8; 16]) -> Result<Reach> {
        let writer = writer_of(store, conv, owner).await?.map(|w| w.id);
        Ok(Reach {
            writer,
            gk: HashMap::new(),
            has_gk: None,
            lowest: HashMap::new(),
            run: None,
            old: None,
        })
    }

    /// Whether this reader may be able to open it: by a chain, or by a key of a version
    /// before chains, which every later version still opens.
    async fn opens(
        &mut self,
        store: &Store,
        conv: &str,
        owner: &[u8; 16],
        me: &[u8; 16],
        epoch: u32,
    ) -> Result<bool> {
        if self.on_chain(store, me, epoch).await? {
            return Ok(true);
        }
        if self.old.is_none() {
            let rows: Vec<i64> = db!(store, pool => {
                sqlx::query_scalar("SELECT epoch FROM voipc_wraps WHERE conv = $1 AND owner = $2 AND recipient = $3")
                    .bind(conv)
                    .bind(&owner[..])
                    .bind(&me[..])
                    .fetch_all(pool)
                    .await?
            });
            self.old = Some(rows.into_iter().collect());
        }
        Ok(self
            .old
            .as_ref()
            .is_some_and(|o| o.contains(&i64::from(epoch))))
    }

    async fn on_chain(&mut self, store: &Store, me: &[u8; 16], epoch: u32) -> Result<bool> {
        let (Some(writer), (chain, index)) = (self.writer, epoch_parts(epoch)) else {
            return Ok(false);
        };
        if self.has_gk.is_none() {
            let any: Option<i64> = db!(store, pool => {
                sqlx::query_scalar("SELECT CAST(1 AS BIGINT) FROM voipc_chains WHERE writer = $1 AND chain > $2 LIMIT 1")
                    .bind(writer)
                    .bind(MAX_CHAIN as i32)
                    .fetch_optional(pool)
                    .await?
            });
            self.has_gk = Some(any.is_some());
        }
        if self.has_gk == Some(true) {
            if let std::collections::hash_map::Entry::Vacant(e) = self.gk.entry(epoch >> 1) {
                e.insert(gk_chain(store, writer, epoch).await?.is_some());
            }
            if self.gk[&(epoch >> 1)] {
                return Ok(true);
            }
        }
        let chain = chain as i32;
        if let std::collections::hash_map::Entry::Vacant(e) = self.lowest.entry(chain) {
            e.insert(match chain_row(store, writer, chain).await? {
                Some((id, ..)) => lowest_on_chain(store, writer, id, me).await?,
                None => None,
            });
        }
        if self.lowest[&chain].is_some_and(|low| i64::from(low) <= i64::from(index)) {
            return Ok(true);
        }
        // Whole-writer reads, so only for what its own rows do not open
        if self.run.is_none() {
            let chains = chain_map(store, writer).await?;
            let held = starts_held(store, writer, me, &chains).await?;
            self.run = Some(run_below(&chains, &held));
        }
        Ok(self.run.as_ref().is_some_and(|r| r.contains(&chain)))
    }
}

/// `fetch` for a channel on chains: a page holds only what this reader can open, or may yet
/// be given a key to, so a newcomer in 300 logs downloads no ciphertext it will never read.
/// At most about a page's worth of rows are looked at per call, however many are left out.
pub(in super::super) async fn chain_fetch(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    after: i64,
) -> Result<AccountReply> {
    let store = relay.store();
    if !is_channel(conv) {
        return Ok(refused("ChainFetch", "not a channel's log"));
    }
    if !is_member(relay, conv, &me.0).await? {
        return Ok(refused("ChainFetch", "not a conversation of yours"));
    }
    let now_ms = now_ms();
    let (start, floor) = read_start(relay, conv, after, now_ms).await?;
    let owed: Vec<[u8; 16]> = db!(store, pool => {
        sqlx::query_scalar::<_, Vec<u8>>("SELECT owner FROM voipc_pending WHERE conv = $1 AND recipient = $2")
            .bind(conv)
            .bind(&me.0[..])
            .fetch_all(pool)
            .await?
    })
    .into_iter()
    .map(id16)
    .collect();
    let mut reach: HashMap<[u8; 16], Reach> = HashMap::new();
    let (mut entries, mut bytes, mut skipped) = (Vec::new(), 0, 0u32);
    let mut upto = start.max(0);
    let mut looked = 0;
    let mut more = false;
    'pages: while entries.is_empty() && looked < 2 * PAGE_ROWS {
        let rows: Vec<EntryRow> = db!(store, pool => {
            sqlx::query_as(
                "SELECT seq, sender, epoch, server_at, ct FROM voipc_log WHERE conv = $1 AND seq > $2 AND keep_until > $3
                  ORDER BY seq LIMIT $4",
            )
            .bind(conv)
            .bind(upto)
            .bind(now_ms)
            .bind(PAGE_ROWS + 1)
            .fetch_all(pool)
            .await?
        });
        more = rows.len() as i64 > PAGE_ROWS;
        for (seq, sender, epoch, server_at, ct) in rows.into_iter().take(PAGE_ROWS as usize) {
            looked += 1;
            let sender = id16(sender);
            let open = sender == me.0 || owed.contains(&sender) || {
                let r = match reach.entry(sender) {
                    std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(Reach::of(store, conv, &sender).await?)
                    }
                };
                r.opens(store, conv, &sender, &me.0, epoch as u32).await?
            };
            if !open {
                skipped += 1;
                upto = seq;
                continue;
            }
            bytes += ct.len() + 64;
            if bytes > PAGE_BYTES && !entries.is_empty() {
                more = true;
                break 'pages;
            }
            upto = seq;
            entries.push(LogEntry {
                seq,
                sender,
                epoch: epoch as u32,
                server_at: server_at as u64,
                ct,
            });
        }
        if !more {
            break;
        }
    }
    Ok(AccountReply::ChainPage {
        conv: conv.to_string(),
        entries,
        more,
        owed: owed.clone(),
        skipped,
        upto,
        floor,
        window: relay.kept_window.clamp(0, i64::from(u32::MAX)) as u32,
    })
}

/// The keys of the chains a reader asks for. A seal or a row serves only someone it was
/// made for; at most one of each per chain, the lowest index, so however many buckets of
/// theirs a writer seals a chain to, a reader pays for the chains of what it reads. A
/// chain it holds nothing on it reaches, if at all, down a run of links from a chain it
/// holds the start of: those chains come first in the answer, from the top.
pub(in super::super) async fn wraps_page(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    asks: &[ChainAsk],
) -> Result<AccountReply> {
    let store = relay.store();
    if !is_channel(conv) {
        return Ok(refused("WrapsPage", "not a channel's log"));
    }
    if !is_member(relay, conv, &me.0).await? {
        return Ok(refused("WrapsPage", "not a conversation of yours"));
    }
    if asks.len() > MAX_CHAIN_ASKS {
        return Ok(refused("WrapsPage", "too many chains at once"));
    }
    let mut keys: Vec<ChainKeys> = Vec::new();
    let mut bytes = 0;
    let mut served = 0;
    for ask in asks {
        let mut these = chain_keys(store, conv, &me.0, ask).await?;
        let size: usize = these.iter().map(keys_size).sum();
        if bytes + size > KEYS_PAGE_BYTES && served > 0 {
            break;
        }
        bytes += size;
        served += 1;
        keys.append(&mut these);
    }
    Ok(AccountReply::WrapsPage {
        conv: conv.to_string(),
        keys,
        served,
    })
}

fn keys_size(k: &ChainKeys) -> usize {
    let opt = |o: &Option<(u32, Vec<u8>)>| o.as_ref().map_or(0, |(_, v)| v.len() + 8);
    48 + k.self_wrap.as_ref().map_or(0, Vec::len)
        + opt(&k.direct)
        + k.seal.as_ref().map_or(0, |s| s.sealed.len() + 24)
        + opt(&k.seat)
        + opt(&k.link)
        + k.down.iter().map(|(_, _, l)| l.len() + 12).sum::<usize>()
        + k.steps.iter().map(|(_, s)| s.len() + 8).sum::<usize>()
}

/// A chain's link and steps from `from` up.
async fn chain_tail(store: &Store, chain_id: i32, from: i16) -> Result<ChainTail> {
    let link: Option<(Option<i32>, Option<Vec<u8>>)> = db!(store, pool => {
        sqlx::query_as("SELECT older, link FROM voipc_chains WHERE id = $1")
            .bind(chain_id)
            .fetch_optional(pool)
            .await?
    });
    let steps: Vec<(i16, Vec<u8>)> = db!(store, pool => {
        sqlx::query_as("SELECT idx, sealed FROM voipc_chain_steps WHERE chain_id = $1 AND idx >= $2 ORDER BY idx")
            .bind(chain_id)
            .bind(from)
            .fetch_all(pool)
            .await?
    });
    Ok(ChainTail {
        link: link.and_then(|(o, l)| Some((o? as u32, l?))),
        steps: steps.into_iter().map(|(i, s)| (i as u32, s)).collect(),
    })
}

struct ChainTail {
    link: Option<(u32, Vec<u8>)>,
    steps: Vec<(u32, Vec<u8>)>,
}

/// The state of one chain this reader can start from: its own row, and the best seal with
/// the seat and version links that reach it.
async fn chain_state(
    store: &Store,
    owner: &[u8; 16],
    chain: u32,
    writer: i32,
    chain_id: i32,
    me: &[u8; 16],
) -> Result<ChainKeys> {
    let direct: Option<(i16, Vec<u8>)> = db!(store, pool => {
        sqlx::query_as("SELECT idx, wrapped FROM voipc_chain_wraps WHERE writer = $1 AND recipient = $2 AND chain_id = $3 AND dead = FALSE")
            .bind(writer)
            .bind(&me[..])
            .bind(chain_id)
            .fetch_optional(pool)
            .await?
    });
    let seats: Vec<(i64, i32, Vec<u8>)> = db!(store, pool => {
        sqlx::query_as("SELECT bucket, version, wrapped FROM voipc_seats WHERE writer = $1 AND recipient = $2 AND dead = FALSE")
            .bind(writer)
            .bind(&me[..])
            .fetch_all(pool)
            .await?
    });
    let mut seal = None;
    let mut seat = None;
    if !seats.is_empty() {
        let seals: Vec<(i64, i32, i16, Vec<u8>)> = db!(store, pool => {
            sqlx::query_as("SELECT bucket, version, idx, sealed FROM voipc_seals WHERE chain_id = $1")
                .bind(chain_id)
                .fetch_all(pool)
                .await?
        });
        // The lowest index, then the fewest links to walk
        let best = seals
            .iter()
            .filter_map(|s| {
                let t = seats
                    .iter()
                    .filter(|t| t.0 == s.0 && t.1 >= s.1)
                    .min_by_key(|t| t.1)?;
                Some((s, t))
            })
            .min_by_key(|(s, t)| (s.2, t.1 - s.1));
        if let Some((s, t)) = best {
            seal = Some(ChainSeal {
                bucket: s.0 as u64,
                version: s.1 as u32,
                index: s.2 as u32,
                sealed: s.3.clone(),
            });
            seat = Some((t.1, t.2.clone()));
        }
    }
    let mut down = Vec::new();
    if let (Some(s), Some((v, _))) = (&seal, &seat) {
        let rows: Vec<(i32, i32, Vec<u8>)> = db!(store, pool => {
            sqlx::query_as(
                "SELECT version, old, link FROM voipc_bucket_links
                  WHERE writer = $1 AND bucket = $2 AND version <= $3 AND version > $4 ORDER BY version DESC",
            )
            .bind(writer)
            .bind(s.bucket as i64)
            .bind(*v)
            .bind(s.version as i32)
            .fetch_all(pool)
            .await?
        });
        down = rows
            .into_iter()
            .map(|(n, o, l)| (n as u32, o as u32, l))
            .collect();
    }
    Ok(ChainKeys {
        owner: *owner,
        chain,
        self_wrap: None,
        direct: direct.map(|(i, r)| (i as u32, r)),
        seal,
        seat: seat.map(|(v, r)| (v as u32, r)),
        down,
        link: None,
        steps: Vec::new(),
    })
}

/// What one ask is answered with: chains above it first, when a run of links is the way in.
async fn chain_keys(
    store: &Store,
    conv: &str,
    me: &[u8; 16],
    ask: &ChainAsk,
) -> Result<Vec<ChainKeys>> {
    let empty = || ChainKeys {
        owner: ask.owner,
        chain: ask.chain,
        self_wrap: None,
        direct: None,
        seal: None,
        seat: None,
        down: Vec::new(),
        link: None,
        steps: Vec::new(),
    };
    let Some(w) = writer_of(store, conv, &ask.owner).await? else {
        return Ok(vec![empty()]);
    };
    let chain_no = ask.chain as i32;
    let row: Option<(i32, Vec<u8>)> = db!(store, pool => {
        sqlx::query_as("SELECT id, self_wrap FROM voipc_chains WHERE writer = $1 AND chain = $2")
            .bind(w.id)
            .bind(chain_no)
            .fetch_optional(pool)
            .await?
    });
    let Some((chain_id, self_wrap)) = row else {
        return Ok(vec![empty()]);
    };
    // Holds a state there already, or it is ours: the rest is only walking up
    if ask.from.is_some() || ask.owner == *me {
        let from = ask.from.unwrap_or(0).min(MAX_CHAIN_STEPS) as i16;
        let tail = chain_tail(store, chain_id, from).await?;
        let mut k = empty();
        k.self_wrap = (ask.owner == *me && ask.from.is_none()).then_some(self_wrap);
        k.link = tail.link;
        k.steps = tail.steps;
        return Ok(vec![k]);
    }
    let mut k = chain_state(store, &ask.owner, ask.chain, w.id, chain_id, me).await?;
    let lowest = [
        k.direct.as_ref().map(|d| d.0),
        k.seal.as_ref().map(|s| s.index),
    ]
    .into_iter()
    .flatten()
    .min();
    let mut out = Vec::new();
    let mut from = lowest.unwrap_or(0);
    if lowest != Some(0) {
        let chains = chain_map(store, w.id).await?;
        let held = starts_held(store, w.id, me, &chains).await?;
        let path = run_up(&chains, &held, chain_no);
        for (i, c) in path.iter().enumerate().rev().take(MAX_RUN_HOPS) {
            let (id, _) = chains[c];
            let mut hop = if i + 1 == path.len() {
                chain_state(store, &ask.owner, *c as u32, w.id, id, me).await?
            } else {
                let mut e = empty();
                e.chain = *c as u32;
                e
            };
            hop.link = chain_tail(store, id, i16::MAX).await?.link;
            out.push(hop);
        }
        if path.len() > MAX_RUN_HOPS {
            return Ok(out);
        }
        if !path.is_empty() {
            from = 0;
        }
    }
    let tail = chain_tail(store, chain_id, from as i16).await?;
    k.link = tail.link;
    k.steps = tail.steps;
    out.push(k);
    Ok(out)
}

/// The members by id alone, for a writer's first post in a channel.
pub(in super::super) async fn member_ids(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    after: Option<[u8; 16]>,
) -> Result<AccountReply> {
    if !is_channel(conv) || !is_member(relay, conv, &me.0).await? {
        return Ok(refused("LogMemberIds", "not a conversation of yours"));
    }
    let rows: Vec<Vec<u8>> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT account FROM voipc_members WHERE conv = $1 AND account > $2 ORDER BY account LIMIT $3")
            .bind(conv)
            .bind(after.as_ref().map_or(EMPTY, |a| &a[..]))
            .bind(MEMBER_IDS_PAGE + 1)
            .fetch_all(pool)
            .await?
    });
    let more = rows.len() as i64 > MEMBER_IDS_PAGE;
    Ok(AccountReply::LogMemberIdsFound {
        conv: conv.to_string(),
        ids: rows
            .into_iter()
            .take(MEMBER_IDS_PAGE as usize)
            .map(id16)
            .collect(),
        more,
    })
}

/// Our own chains, newest first: what a device goes on from. A self-wrap the device
/// cannot open is one it will not write under, whatever is claimed here.
pub(in super::super) async fn own_chains(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    before: Option<u32>,
) -> Result<AccountReply> {
    if !is_channel(conv) || !is_member(relay, conv, &me.0).await? {
        return Ok(refused("OwnChains", "not a conversation of yours"));
    }
    let Some(w) = writer_of(relay.store(), conv, &me.0).await? else {
        return Ok(AccountReply::OwnChains {
            conv: conv.to_string(),
            newest: None,
            chains: Vec::new(),
            more: false,
        });
    };
    let rows: Vec<OwnChainRow> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT chain, top, done, self_wrap, older FROM voipc_chains WHERE writer = $1 AND chain < $2 ORDER BY chain DESC LIMIT $3",
        )
        .bind(w.id)
        .bind(before.map_or(i32::MAX, |b| b as i32))
        .bind(OWN_CHAINS_PAGE + 1)
        .fetch_all(pool)
        .await?
    });
    let more = rows.len() as i64 > OWN_CHAINS_PAGE;
    Ok(AccountReply::OwnChains {
        conv: conv.to_string(),
        newest: w.newest.map(|n| n as u32),
        chains: rows
            .into_iter()
            .take(OWN_CHAINS_PAGE as usize)
            .map(|(chain, top, done, self_wrap, older)| OwnChain {
                chain: chain as u32,
                top: top as u32,
                done,
                self_wrap,
                older: older.map(|o| o as u32),
            })
            .collect(),
        more,
    })
}

/// Our own buckets at their newest versions, those the newest chain is sealed to marked.
pub(in super::super) async fn own_buckets(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    after: Option<u64>,
) -> Result<AccountReply> {
    let store = relay.store();
    if !is_channel(conv) || !is_member(relay, conv, &me.0).await? {
        return Ok(refused("OwnBuckets", "not a conversation of yours"));
    }
    let empty = || AccountReply::OwnBuckets {
        conv: conv.to_string(),
        buckets: Vec::new(),
        more: false,
    };
    let Some(w) = writer_of(store, conv, &me.0).await? else {
        return Ok(empty());
    };
    let newest: HashMap<i64, i32> = db!(store, pool => {
        sqlx::query_as::<_, (i64, i32)>("SELECT bucket, MAX(version) FROM voipc_bucket_lists WHERE writer = $1 GROUP BY bucket")
            .bind(w.id)
            .fetch_all(pool)
            .await?
    })
    .into_iter()
    .collect();
    let seats: Vec<(Vec<u8>, i64, i32, Vec<u8>)> = db!(store, pool => {
        sqlx::query_as("SELECT recipient, bucket, version, wrapped FROM voipc_seats WHERE writer = $1")
            .bind(w.id)
            .fetch_all(pool)
            .await?
    });
    let sealed: HashSet<i64> = match w.newest {
        Some(n) => match chain_row(store, w.id, n).await? {
            Some((id, ..)) => db!(store, pool => {
                sqlx::query_scalar::<_, i64>("SELECT bucket FROM voipc_seals WHERE chain_id = $1")
                    .bind(id)
                    .fetch_all(pool)
                    .await?
            })
            .into_iter()
            .collect(),
            None => HashSet::new(),
        },
        None => HashSet::new(),
    };
    let mut count: HashMap<i64, u32> = HashMap::new();
    let mut own: HashMap<i64, Vec<u8>> = HashMap::new();
    for (who, bucket, version, wrapped) in seats {
        if newest.get(&bucket) != Some(&version) {
            continue;
        }
        if who.as_slice() == me.0 {
            own.insert(bucket, wrapped);
        } else {
            *count.entry(bucket).or_default() += 1;
        }
    }
    let mut buckets: Vec<OwnBucket> = own
        .into_iter()
        .filter(|(b, _)| after.is_none_or(|a| *b as u64 > a))
        .map(|(b, own_row)| OwnBucket {
            bucket: b as u64,
            version: newest[&b] as u32,
            own_row,
            seats: count.get(&b).copied().unwrap_or(0),
            sealed: sealed.contains(&b),
        })
        .collect();
    buckets.sort_unstable_by_key(|b| b.bucket);
    let more = buckets.len() > OWN_BUCKETS_PAGE;
    buckets.truncate(OWN_BUCKETS_PAGE);
    Ok(AccountReply::OwnBuckets {
        conv: conv.to_string(),
        buckets,
        more,
    })
}

pub(in super::super) async fn bucket_lists(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    wanted: &[(u64, u32)],
) -> Result<AccountReply> {
    if !is_channel(conv) || !is_member(relay, conv, &me.0).await? {
        return Ok(refused("BucketLists", "not a conversation of yours"));
    }
    if wanted.len() > MAX_LISTS {
        return Ok(refused("BucketLists", "too many lists at once"));
    }
    let mut lists = Vec::with_capacity(wanted.len());
    if let Some(w) = writer_of(relay.store(), conv, &me.0).await? {
        for (bucket, version) in wanted {
            let sealed: Option<Vec<u8>> = db!(relay.store(), pool => {
                sqlx::query_scalar("SELECT sealed FROM voipc_bucket_lists WHERE writer = $1 AND bucket = $2 AND version = $3")
                    .bind(w.id)
                    .bind(*bucket as i64)
                    .bind(*version as i32)
                    .fetch_optional(pool)
                    .await?
            });
            if let Some(sealed) = sealed {
                lists.push((*bucket, *version, sealed));
            }
        }
    }
    Ok(AccountReply::BucketLists {
        conv: conv.to_string(),
        lists,
    })
}

/// The rows of one of our own chains. A seal past what one frame holds is left out, and its
/// bucket then has no proof of having held the start: it fails to not index 0.
pub(in super::super) async fn own_chain_rows(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    chain: u32,
    after: Option<[u8; 16]>,
) -> Result<AccountReply> {
    let store = relay.store();
    if !is_channel(conv) || !is_member(relay, conv, &me.0).await? {
        return Ok(refused("OwnChainRows", "not a conversation of yours"));
    }
    let (mut seals, mut direct, mut links, mut more) = (Vec::new(), Vec::new(), Vec::new(), false);
    let writer = writer_of(store, conv, &me.0).await?;
    let row = match &writer {
        Some(w) => chain_row(store, w.id, chain as i32).await?,
        None => None,
    };
    if let (Some(w), Some((id, ..))) = (writer, row) {
        if after.is_none() {
            let rows: Vec<(i64, i32, i16, Vec<u8>)> = db!(store, pool => {
                sqlx::query_as("SELECT bucket, version, idx, sealed FROM voipc_seals WHERE chain_id = $1 ORDER BY bucket LIMIT 300")
                    .bind(id)
                    .fetch_all(pool)
                    .await?
            });
            let all_links: Vec<(i64, i32, i32, Vec<u8>)> = db!(store, pool => {
                sqlx::query_as("SELECT bucket, version, old, link FROM voipc_bucket_links WHERE writer = $1 ORDER BY bucket, version DESC")
                    .bind(w.id)
                    .fetch_all(pool)
                    .await?
            });
            let down_to: HashMap<i64, i32> = rows.iter().map(|s| (s.0, s.1)).collect();
            links = all_links
                .into_iter()
                .filter(|l| down_to.get(&l.0).is_some_and(|v| l.1 > *v))
                .take(100)
                .map(|(b, n, o, l)| (b as u64, n as u32, o as u32, l))
                .collect();
            seals = rows
                .into_iter()
                .map(|(b, v, i, s)| ChainSeal {
                    bucket: b as u64,
                    version: v as u32,
                    index: i as u32,
                    sealed: s,
                })
                .collect();
        }
        let rows: Vec<(Vec<u8>, i16, Vec<u8>)> = db!(store, pool => {
            sqlx::query_as(
                "SELECT recipient, idx, wrapped FROM voipc_chain_wraps WHERE writer = $1 AND chain_id = $2 AND recipient > $3 AND dead = FALSE
                  ORDER BY recipient LIMIT $4",
            )
            .bind(w.id)
            .bind(id)
            .bind(after.as_ref().map_or(EMPTY, |a| &a[..]))
            .bind(OWN_ROWS_PAGE as i64 + 1)
            .fetch_all(pool)
            .await?
        });
        more = rows.len() > OWN_ROWS_PAGE;
        direct = rows
            .into_iter()
            .take(OWN_ROWS_PAGE)
            .map(|(r, i, w)| ChainRow {
                recipient: id16(r),
                index: i as u32,
                wrapped: w,
            })
            .collect();
    }
    Ok(AccountReply::OwnChainRows {
        conv: conv.to_string(),
        chain,
        seals,
        direct,
        links,
        more,
    })
}

/// The share flag at rest, for `join`: it tells only writers who share. Set whenever a
/// session says or is told, so a switch turned off on another device reaches it too.
pub async fn set_shares(store: &Store, account: &[u8; 16], on: bool) -> Result<()> {
    db!(store, pool => {
        sqlx::query("UPDATE voipc_writers SET shares = $1 WHERE owner = $2 AND shares <> $1")
            .bind(on)
            .bind(&account[..])
            .execute(pool)
            .await?;
    });
    // Nobody waits on someone who will not answer: each reads past them at its next read
    if !on {
        db!(store, pool => {
            sqlx::query("DELETE FROM voipc_pending WHERE owner = $1")
                .bind(&account[..])
                .execute(pool)
                .await?;
        });
    }
    Ok(())
}

/// Writers marked as sharing who no longer hold the right, whether they are here or not:
/// a session's flag goes with the scope, but an account away has no session to clear.
pub async fn recheck_shares(relay: &Relay) -> Result<()> {
    let owners: Vec<Vec<u8>> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT DISTINCT owner FROM voipc_writers WHERE shares = TRUE").fetch_all(pool).await?
    });
    for owner in owners {
        let id = AccountId(id16(owner));
        let holds = match relay.store().user_by_id(id).await? {
            Some(user) => {
                let scopes = relay.accounts.effective_scopes(&user).await?;
                l4f_accounts::scope::allowed(&scopes, voipc_protocol::types::SHARE_HISTORY)
            }
            None => false,
        };
        if !holds {
            set_shares(relay.store(), &id.0, false).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chains(rows: &[(i32, Option<i32>)]) -> HashMap<i32, (i32, Option<i32>)> {
        rows.iter().map(|(c, o)| (*c, (*c * 10, *o))).collect()
    }

    #[test]
    fn a_run_up_finds_the_nearest_start_by_any_way_there_is() {
        // 2 was never finished, and 3 went on from 1 instead
        let map = chains(&[(1, None), (2, Some(1)), (3, Some(1)), (4, Some(3))]);
        let held = |c: &[i32]| c.iter().map(|c| c * 10).collect::<HashSet<i32>>();
        assert_eq!(run_up(&map, &held(&[4]), 1), [3, 4]);
        assert_eq!(run_up(&map, &held(&[3, 4]), 1), [3], "the nearest");
        assert_eq!(run_up(&map, &held(&[2]), 1), [2], "it can be the way too");
        assert!(run_up(&map, &held(&[1]), 1).is_empty(), "nothing above");
        assert!(run_up(&map, &held(&[]), 1).is_empty(), "nothing held");
        assert!(run_up(&map, &held(&[4]), 4).is_empty(), "the top");
    }
}
