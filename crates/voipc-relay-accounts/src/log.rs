//! The stored-message log on the relay: sealed entries, wrapped epoch keys
//! and published log keys (`voipc_crypto::log` makes and opens them). The
//! relay checks who may read and write a conversation and keeps the bytes; it
//! cannot open any of them.
//!
//! A channel's writers keep their keys as chains and buckets (protocol 21), in `chains`;
//! the hourly sweep that takes what nothing needs any more is `sweep`.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use l4f_accounts::model::AccountId;
use l4f_accounts::store::Store;
use l4f_accounts::util;
use voipc_crypto::group_key::timers::HOLD_MS;
use voipc_crypto::log::{
    endorsed, epoch_parts, kem_endorsed, MAX_CHAIN, OWN_ROW_BYTES, PQ_ROW_BYTES, ROW_BYTES,
};
use voipc_protocol::conv::dm_parties;
use voipc_protocol::gk::{GkChainKey, CHAIN_KEYS_MAX, CHAIN_SEAL_BYTES};
use voipc_protocol::messages::{
    AccountReply, BucketIn, ChainAsk, ChainKeys, ChainRow, ChainSeal, KeptKemInfo, LogEntry,
    LogKeyInfo, OwnBucket, OwnChain, WrapIn, WrapOut, KEPT_KEMS_PER_REPLY,
};

use super::{refused, Relay};

// Spelled out, so that `examples/kept_load.rs`, which loads this file by `#[path]`, finds
// them in `log/` too.
#[path = "log/chains.rs"]
pub mod chains;
#[path = "log/sweep.rs"]
pub mod sweep;
use chains::{chain_gate, owed_on_chain, writer_of};

/// Longest entry the relay files (sealed): a chat message with room to spare.
pub const MAX_ENTRY: usize = 16 * 1024;
/// A page of entries, under the 64 KiB frame it travels in.
const PAGE_BYTES: usize = 44 * 1024;
const PAGE_ROWS: i64 = 200;
/// Most entries a first read may ask to start back from (`fetch`), past the window.
const MAX_TAIL: i64 = 5000;
const MAX_LOGKEY_LOOKUPS: usize = 64;
/// Most people in one `LogPending` or `LogMembersFound`, under the 64 KiB frame. Nothing to
/// do with how many a log may seat (`kept_seats`): a channel's writers page through those.
const MAX_MEMBERS: usize = 256;
/// Joiners one `LogIndex` hands a writer, who asks again once they are answered.
const PENDING_PER_INDEX: usize = 2048;
/// New epochs one writer may start in one conversation per hour: a rekey for
/// every member who joins or leaves, with room to spare. Each is a row per
/// member, so unbounded they filled the database at the message rate
/// (1.0 audit H1-03).
const NEW_EPOCHS_PER_HOUR: i64 = 60;
/// Wraps one fetch returns, under the 64 KiB frame.
const WRAPS_PER_FETCH: i64 = 400;
/// One version's seats, the writer's own row among them: the buckets of 62 and a margin.
const MAX_BUCKET_SEATS: usize = 64;
const MAX_JOIN_MANY: usize = 512;
/// The wait for a seat in a log someone left holding a key, doubling each time they come
/// back, here or anywhere, up to a day. Each leave makes every writer there start a new
/// chain at their next post, so unbounded this is a raid, across every channel at once.
const RESEAT_WAIT_SECS: i64 = 600;
const RESEAT_WAIT_MAX_SECS: i64 = 86_400;
/// Writers one walk takes at a time (`walk`).
const WALK_BATCH: i64 = 500;
/// How often an account's log key may change: each change walks every writer, and gives every
/// writer in every channel the account sits in a step at their next post. The wait doubles
/// with each change, up to a day, as a reseat's does, and starts over after a day with none:
/// at a flat minute one account kept the whole relay walking (R2 F7). Honest apps change it
/// only on a vault reset.
const NEW_LOGKEY_SECS: i64 = 60;
const NEW_LOGKEY_MAX_SECS: i64 = 86_400;
/// gk chains a writer starts in one gk epoch at most (C4). An app starts one at its first
/// post in an epoch and again after an hour, which `NEW_EPOCHS_PER_HOUR` does not count: the
/// epochs bound it. The rest are for an app that lost what it held (a restart in the epoch).
pub const GK_STARTS_PER_EPOCH: i64 = 4;
/// Rows on a writer's gk chains to one joiner, per answer it is owed (`voipc_pending`), past
/// its gk tops in the channel (`gk_tops`): an app answers at each top once, and this is for an
/// answer that goes round again after a new chain took the place of the newest top.
pub const GK_ROWS_SLACK: i64 = 4;

/// How long `strikes` changes in a row ask to wait before the next.
fn logkey_wait(strikes: u32) -> i64 {
    NEW_LOGKEY_SECS
        .saturating_mul(1i64 << strikes.min(16))
        .min(NEW_LOGKEY_MAX_SECS)
}
const EMPTY: &[u8] = &[];
/// How long what a count left under the quota stands (`room_for`).
const ROOM_SECS: i64 = 3600;
/// Nearer the quota than this, every post is counted.
const ROOM_MARGIN: i64 = 1024 * 1024;

/// What an account keeps here: its entries and the keys it wrapped for them. Its chains'
/// keys come from a running count: a sum over seat rows per post would read every seat of
/// every channel it writes in.
async fn used_bytes(relay: &Relay, me: &AccountId) -> Result<i64> {
    let entries: i64 = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT CAST(COALESCE(SUM(LENGTH(ct)), 0) AS BIGINT) FROM voipc_log WHERE sender = $1")
            .bind(&me.0[..])
            .fetch_one(pool)
            .await?
    });
    let wraps: i64 = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT CAST(COALESCE(SUM(LENGTH(wrapped)), 0) AS BIGINT) FROM voipc_wraps WHERE owner = $1")
            .bind(&me.0[..])
            .fetch_one(pool)
            .await?
    });
    let chains: i64 = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT CAST(COALESCE(SUM(key_bytes + open_bytes), 0) AS BIGINT) FROM voipc_writers WHERE owner = $1")
            .bind(&me.0[..])
            .fetch_one(pool)
            .await?
    });
    Ok(entries + wraps + chains)
}

/// Whether a post of `adding` bytes fits. A count reads every entry the account kept, and
/// away from the quota it changes the answer far less often than people post, so what the
/// last one left stands for an hour. Only their own posts can fill it in that time, and a
/// key write counts again (`forget_room`); what a sweep frees shows at the next count.
async fn room_for(relay: &Relay, me: &AccountId, adding: i64) -> Result<bool> {
    let now = util::now();
    if let Some(mut room) = relay.kept_room.get_mut(&me.0) {
        let (left, at) = *room;
        if now - at < ROOM_SECS && left - adding > ROOM_MARGIN {
            *room = (left - adding, at);
            return Ok(true);
        }
    }
    let left = relay.quota - used_bytes(relay, me).await? - adding;
    relay.kept_room.insert(me.0, (left, now));
    Ok(left >= 0)
}

fn forget_room(relay: &Relay, me: &AccountId) {
    relay.kept_room.remove(&me.0);
}

/// Rows as they come back: an account's keys (name, identity, log key,
/// signature), an entry (seq, sender, epoch, server_at, sealed), and a
/// member (account, then its keys).
type KeyRow = (String, Vec<u8>, Vec<u8>, Vec<u8>);
type EntryRow = (i64, Vec<u8>, i64, i64, Vec<u8>);
type MemberRow = (Vec<u8>, String, Vec<u8>, Vec<u8>, Vec<u8>);

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn id16(v: Vec<u8>) -> [u8; 16] {
    v.try_into().unwrap_or([0; 16])
}

fn is_channel(conv: &str) -> bool {
    conv.starts_with("c:")
}

/// A gk chain (part 4, open choice 12): numbered above every 0010 chain, whose 20 bits the
/// 0010 epoch packs; its wire epoch is `chain << 1 | index`, with index 0, or 1 under a link.
/// Only `EpochChainStart` makes one, and each has a `voipc_gk_chains` row.
fn is_gk(chain: i32) -> bool {
    i64::from(chain) > i64::from(MAX_CHAIN)
}

fn gk_parts(epoch: u32) -> (u32, u32) {
    (epoch >> 1, epoch & 1)
}

/// The writer's gk chain an `epoch` is on, if it is on one: its id. A writer's gk epochs lie
/// above all of its 0010 ones (part 4), so this never takes a 0010 epoch for a gk one.
async fn gk_chain(store: &Store, writer: i32, epoch: u32) -> Result<Option<i32>> {
    let chain = epoch >> 1;
    if chain <= MAX_CHAIN {
        return Ok(None);
    }
    Ok(db!(store, pool => {
        sqlx::query_scalar(
            "SELECT c.id FROM voipc_chains c JOIN voipc_gk_chains g ON g.chain_id = c.id WHERE c.writer = $1 AND c.chain = $2",
        )
        .bind(writer)
        .bind(chain as i32)
        .fetch_optional(pool)
        .await?
    }))
}

/// Whether `me` may read `conv`, which is one key lookup: a read never needs every seat.
async fn is_member(relay: &Relay, conv: &str, me: &[u8; 16]) -> Result<bool> {
    if let Some((a, b)) = dm_parties(conv) {
        return Ok(a == *me || b == *me);
    }
    if !is_channel(conv) {
        return Ok(false);
    }
    let row: Option<i64> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT CAST(1 AS BIGINT) FROM voipc_members WHERE conv = $1 AND account = $2")
            .bind(conv)
            .bind(&me[..])
            .fetch_optional(pool)
            .await?
    });
    Ok(row.is_some())
}

/// The members of `conv` if `me` is one: the two parties of a direct
/// conversation, or the stored members of a channel's log.
async fn members(relay: &Relay, conv: &str, me: &[u8; 16]) -> Result<Option<Vec<[u8; 16]>>> {
    if let Some((a, b)) = dm_parties(conv) {
        return Ok((a == *me || b == *me).then(|| vec![a, b]));
    }
    if !is_channel(conv) {
        return Ok(None);
    }
    let rows: Vec<Vec<u8>> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT account FROM voipc_members WHERE conv = $1").bind(conv).fetch_all(pool).await?
    });
    let members: Vec<[u8; 16]> = rows.into_iter().map(id16).collect();
    Ok(members.contains(me).then_some(members))
}

pub async fn publish(
    relay: &Relay,
    me: AccountId,
    logkey: &[u8],
    sig: &[u8],
) -> Result<AccountReply> {
    if logkey.len() != 33 || sig.len() != 64 {
        return Ok(refused("LogKeyPublish", "malformed log key"));
    }
    // One member's junk or low-order key would otherwise leave them unreachable, and
    // every writer in every channel they sit in would stop keeping anything there.
    let identity = relay.identity(me).await?;
    if !identity.is_some_and(|i| endorsed(&i, logkey, sig)) {
        return Ok(refused(
            "LogKeyPublish",
            "That log key is not one your identity vouches for.",
        ));
    }
    let old: Option<(Vec<u8>, i64)> = db!(relay.store(), pool => {
        sqlx::query_as("SELECT logkey, updated_at FROM voipc_logkeys WHERE account = $1")
            .bind(&me.0[..])
            .fetch_optional(pool)
            .await?
    });
    let changed = old.as_ref().is_some_and(|(o, _)| o != logkey);
    // A first key after seats taken without one: what writers gave them till now are blanks,
    // which must count as missing now there is a key to give a real row to. A new account
    // sits nowhere, and walks no writer.
    let blanks_held = old.is_none() && sat_anywhere(relay.store(), &me.0).await?;
    let now = util::now();
    // Changes in a row, as long as each came within a day of the one before
    let strikes = relay
        .logkey_changes
        .get(&me.0)
        .filter(|e| now - e.1 < NEW_LOGKEY_MAX_SECS)
        .map_or(0, |e| e.0);
    let last = old.as_ref().map_or(0, |(_, at)| *at);
    if changed && now - last < logkey_wait(strikes) {
        return Ok(refused(
            "LogKeyPublish",
            "That log key changed a moment ago; try again later.",
        ));
    }
    if changed {
        relay.logkey_changes.insert(me.0, (strikes + 1, now));
    }
    // The mark goes in with the key: from here the walk is owed, whatever happens to it
    let walk_from = (changed || blanks_held).then_some(0i32);
    db!(relay.store(), pool => {
        sqlx::query(
            "INSERT INTO voipc_logkeys (account, logkey, sig, updated_at, walk_after) VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (account) DO UPDATE SET logkey = excluded.logkey, sig = excluded.sig, updated_at = excluded.updated_at,
               walk_after = COALESCE(excluded.walk_after, voipc_logkeys.walk_after)",
        )
        .bind(&me.0[..])
        .bind(logkey)
        .bind(sig)
        .bind(util::now())
        .bind(walk_from)
        .execute(pool)
        .await?;
    });
    finish_walk(relay.store(), &me.0).await?;
    Ok(AccountReply::LogKeyStored)
}

/// Whether `account` holds or left a seat in any channel's log.
async fn sat_anywhere(store: &Store, account: &[u8; 16]) -> Result<bool> {
    let seat: Option<i64> = db!(store, pool => {
        sqlx::query_scalar(
            "SELECT CAST(1 AS BIGINT) FROM voipc_members WHERE account = $1
             UNION ALL SELECT CAST(1 AS BIGINT) FROM voipc_left WHERE account = $1 LIMIT 1",
        )
        .bind(&account[..])
        .fetch_optional(pool)
        .await?
    });
    Ok(seat.is_some())
}

/// Rows to `account` under every writer, marked dead and emptied: it has a new log key or
/// none, and whoever holds the old one is the only one they ever opened for. They stay,
/// since a row says someone holds that chain, and without it they could erase the mark
/// that makes the writer's next post a new chain (the row of a member who is gone) or
/// rotate their bucket. No index goes by recipient, so this is a probe per writer.
pub async fn walk(store: &Store, account: &[u8; 16]) -> Result<()> {
    let mut after = 0i32;
    while let Some(last) = walk_batch(store, account, after, false).await? {
        after = last;
    }
    Ok(())
}

/// The walk a new log key owes, from where the last one stopped: each batch commits with how
/// far it got, so a resume leaves alone the writers behind that, who may have rows under the
/// new key by now. A dying walk comes back here at that account's next publish, or the sweep.
async fn finish_walk(store: &Store, account: &[u8; 16]) -> Result<()> {
    loop {
        let after: Option<i32> = db!(store, pool => {
            sqlx::query_scalar::<_, Option<i32>>("SELECT walk_after FROM voipc_logkeys WHERE account = $1")
                .bind(&account[..])
                .fetch_optional(pool)
                .await?
        })
        .flatten();
        let Some(after) = after else {
            return Ok(());
        };
        if walk_batch(store, account, after, true).await?.is_some() {
            continue;
        }
        // Only if that is still the walk: a newer key starts it over
        let ended = db!(store, pool => {
            sqlx::query("UPDATE voipc_logkeys SET walk_after = NULL WHERE account = $1 AND walk_after = $2")
                .bind(&account[..])
                .bind(after)
                .execute(pool)
                .await?
                .rows_affected()
        });
        if ended > 0 {
            return Ok(());
        }
    }
}

/// One batch of `walk`, past writer `after`: the last writer it took, or `None` at the end.
/// `marked`: also moves the account's mark there, in the same transaction.
async fn walk_batch(
    store: &Store,
    account: &[u8; 16],
    after: i32,
    marked: bool,
) -> Result<Option<i32>> {
    let ids: Vec<i32> = db!(store, pool => {
        sqlx::query_scalar("SELECT id FROM voipc_writers WHERE id > $1 ORDER BY id LIMIT $2")
            .bind(after)
            .bind(WALK_BATCH)
            .fetch_all(pool)
            .await?
    });
    let Some(last) = ids.last().copied() else {
        return Ok(None);
    };
    db!(store, pool => {
        let mut tx = pool.begin().await?;
        for id in &ids {
            sqlx::query("UPDATE voipc_seats SET dead = TRUE, wrapped = $3 WHERE writer = $1 AND recipient = $2 AND dead = FALSE")
                .bind(id)
                .bind(&account[..])
                .bind(EMPTY)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE voipc_chain_wraps SET dead = TRUE, wrapped = $3 WHERE writer = $1 AND recipient = $2 AND dead = FALSE")
                .bind(id)
                .bind(&account[..])
                .bind(EMPTY)
                .execute(&mut *tx)
                .await?;
        }
        if marked {
            sqlx::query("UPDATE voipc_logkeys SET walk_after = $1 WHERE account = $2 AND walk_after = $3")
                .bind(last)
                .bind(&account[..])
                .bind(after)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    });
    Ok(Some(last))
}

/// Whether a sealed message can be kept for `account`: it has published a log key.
pub async fn has_key(relay: &Relay, account: &[u8; 16]) -> Result<bool> {
    let row: Option<(i64,)> = db!(relay.store(), pool => {
        sqlx::query_as("SELECT CAST(1 AS BIGINT) FROM voipc_logkeys WHERE account = $1")
            .bind(&account[..])
            .fetch_optional(pool)
            .await?
    });
    Ok(row.is_some())
}

pub async fn keys(relay: &Relay, accounts: &[[u8; 16]]) -> Result<AccountReply> {
    if accounts.len() > MAX_LOGKEY_LOOKUPS {
        return Ok(refused("LogKeys", "too many accounts at once"));
    }
    let mut found = Vec::with_capacity(accounts.len());
    for a in accounts {
        let row: Option<KeyRow> = db!(relay.store(), pool => {
            sqlx::query_as(
                "SELECT u.username, i.identity_key, k.logkey, k.sig FROM voipc_logkeys k
                   JOIN voipc_identity i ON i.account = k.account JOIN acct_users u ON u.id = k.account
                  WHERE k.account = $1",
            )
            .bind(&a[..])
            .fetch_optional(pool)
            .await?
        });
        if let Some((name, identity, logkey, sig)) = row {
            found.push(LogKeyInfo {
                account: *a,
                name,
                identity,
                logkey,
                sig,
            });
        }
    }
    Ok(AccountReply::LogKeysFound { keys: found })
}

/// This account's Kyber1024 kept key (`item.kept`), checked as the log key is: one its
/// identity vouches for, or a member's junk would leave every sharer giving it blanks. It
/// may change, as the vault may lose the item; rows to the old one then open for nobody.
pub async fn publish_kem(
    relay: &Relay,
    me: AccountId,
    kem: &[u8],
    sig: &[u8],
) -> Result<AccountReply> {
    let identity = relay.identity(me).await?;
    if sig.len() != 64 || !identity.is_some_and(|i| kem_endorsed(&i, &me.0, kem, sig)) {
        return Ok(refused(
            "KeptKemPublish",
            "That kept key is not one your identity vouches for.",
        ));
    }
    db!(relay.store(), pool => {
        sqlx::query(
            "INSERT INTO voipc_log_kems (account, kem, sig, updated_at) VALUES ($1, $2, $3, $4)
             ON CONFLICT (account) DO UPDATE SET kem = excluded.kem, sig = excluded.sig, updated_at = excluded.updated_at",
        )
        .bind(&me.0[..])
        .bind(kem)
        .bind(sig)
        .bind(util::now())
        .execute(pool)
        .await?;
    });
    Ok(AccountReply::KeptKemStored)
}

/// The kept keys of `accounts`, for those that have one, in `KeptKems` pages: what goes
/// right before the `LogKeysFound` of the same `LogKeys`, so a sharer holds a newcomer's kept
/// key by the time it holds its log key.
pub async fn kept_kems(relay: &Relay, accounts: &[[u8; 16]]) -> Result<Vec<AccountReply>> {
    if accounts.len() > MAX_LOGKEY_LOOKUPS {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for a in accounts {
        let row: Option<(Vec<u8>, Vec<u8>)> = db!(relay.store(), pool => {
            sqlx::query_as("SELECT kem, sig FROM voipc_log_kems WHERE account = $1")
                .bind(&a[..])
                .fetch_optional(pool)
                .await?
        });
        if let Some((kem, sig)) = row {
            found.push(KeptKemInfo {
                account: *a,
                kem,
                sig,
            });
        }
    }
    Ok(found
        .chunks(KEPT_KEMS_PER_REPLY)
        .map(|keys| AccountReply::KeptKems {
            keys: keys.to_vec(),
        })
        .collect())
}

/// Files the wraps; also says which recipients to tell (`LogNews`).
pub async fn epoch_put(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    epoch: u32,
    wraps: &[WrapIn],
) -> Result<(AccountReply, Vec<[u8; 16]>)> {
    let Some(members) = members(relay, conv, &me.0).await? else {
        return Ok((
            refused("EpochPut", "not a conversation of yours"),
            Vec::new(),
        ));
    };
    // On a channel this is part of an answer to joiners. Someone who left since it was made
    // is out of it, the rest are still owed it, and only its last chain frame ends their wait
    let on_channel = is_channel(conv);
    let still: Vec<WrapIn> = wraps
        .iter()
        .filter(|w| on_channel && members.contains(&w.recipient))
        .cloned()
        .collect();
    let stored = || AccountReply::EpochStored {
        conv: conv.to_string(),
        epoch,
    };
    if on_channel && still.is_empty() && !wraps.is_empty() {
        return Ok((stored(), Vec::new()));
    }
    let wraps = if on_channel { &still[..] } else { wraps };
    if wraps.is_empty()
        || wraps.len() > members.len()
        || wraps
            .iter()
            .any(|w| !members.contains(&w.recipient) || w.wrapped.len() > 128)
    {
        return Ok((
            refused("EpochPut", "wraps for somebody outside the conversation"),
            Vec::new(),
        ));
    }
    let now = util::now();
    let known: i64 = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT COUNT(*) FROM voipc_wraps WHERE conv = $1 AND owner = $2 AND epoch = $3")
            .bind(conv)
            .bind(&me.0[..])
            .bind(i64::from(epoch))
            .fetch_one(pool)
            .await?
    });
    if known == 0 {
        // A channel's keys go through `chain_put`. An epoch from a version before that can
        // still go to someone a writer shares with, as an old key to what it opens
        if is_channel(conv) {
            return Ok((
                refused("EpochPut", "a channel's new keys are chains"),
                Vec::new(),
            ));
        }
        let recent: i64 = db!(relay.store(), pool => {
            sqlx::query_scalar("SELECT COUNT(DISTINCT epoch) FROM voipc_wraps WHERE conv = $1 AND owner = $2 AND created_at > $3")
                .bind(conv)
                .bind(&me.0[..])
                .bind(now - 3600)
                .fetch_one(pool)
                .await?
        });
        if recent >= NEW_EPOCHS_PER_HOUR {
            return Ok((
                refused(
                    "EpochPut",
                    "Too many new keys for this conversation; try again later.",
                ),
                Vec::new(),
            ));
        }
    }
    let adding: i64 = wraps.iter().map(|w| w.wrapped.len() as i64).sum();
    forget_room(relay, &me);
    if used_bytes(relay, &me).await? + adding > relay.quota {
        return Ok((
            refused(
                "EpochPut",
                "Your stored messages are over this server's limit.",
            ),
            Vec::new(),
        ));
    }
    // One transaction: one commit for the whole epoch, not one per member
    db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        for w in wraps {
            // Insert only: an epoch key once handed out is never replaced, so
            // a second device minting the same epoch at the same moment loses
            // quietly and reads the first one's instead.
            sqlx::query(
                "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT DO NOTHING",
            )
            .bind(conv)
            .bind(&me.0[..])
            .bind(i64::from(epoch))
            .bind(&w.recipient[..])
            .bind(&w.wrapped)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    });
    let told = wraps
        .iter()
        .map(|w| w.recipient)
        .filter(|r| *r != me.0 && !on_channel)
        .collect();
    Ok((stored(), told))
}

pub async fn wraps(relay: &Relay, me: AccountId, conv: &str) -> Result<AccountReply> {
    if !is_member(relay, conv, &me.0).await? {
        return Ok(refused("WrapsFetch", "not a conversation of yours"));
    }
    // shortcut: the newest 400 only (wraps of epochs with nothing left in
    // them go with the sweep), but each writer's newest share of them: one
    // member minting epochs no longer pushes everybody else's keys out of the
    // window (1.0 audit H1-04). Paging if conversations outgrow the share.
    let owners: i64 = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT COUNT(DISTINCT owner) FROM voipc_wraps WHERE recipient = $1 AND conv = $2")
            .bind(&me.0[..])
            .bind(conv)
            .fetch_one(pool)
            .await?
    });
    let share = (WRAPS_PER_FETCH / owners.max(1)).max(8);
    let rows: Vec<(Vec<u8>, i64, Vec<u8>)> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT owner, epoch, wrapped FROM (
                 SELECT owner, epoch, wrapped, created_at,
                        ROW_NUMBER() OVER (PARTITION BY owner ORDER BY created_at DESC) AS rn
                 FROM voipc_wraps WHERE recipient = $1 AND conv = $2
             ) AS w WHERE rn <= $3 ORDER BY created_at DESC LIMIT $4",
        )
        .bind(&me.0[..])
        .bind(conv)
        .bind(share)
        .bind(WRAPS_PER_FETCH)
        .fetch_all(pool)
        .await?
    });
    let wraps = rows
        .into_iter()
        .map(|(owner, epoch, wrapped)| WrapOut {
            owner: id16(owner),
            epoch: epoch as u32,
            wrapped,
        })
        .collect();
    Ok(AccountReply::Wraps {
        conv: conv.to_string(),
        wraps,
    })
}

/// Whether the other person in a DM was given the key of `epoch`, `me`'s own. Not any more once
/// their account was reclaimed: what goes under it they could never read. An epoch this relay
/// was given no row of says nothing.
async fn reaches_both(store: &Store, conv: &str, me: &[u8; 16], epoch: u32) -> Result<bool> {
    let given: Vec<Vec<u8>> = db!(store, pool => {
        sqlx::query_scalar("SELECT recipient FROM voipc_wraps WHERE conv = $1 AND owner = $2 AND epoch = $3")
            .bind(conv)
            .bind(&me[..])
            .bind(i64::from(epoch))
            .fetch_all(pool)
            .await?
    });
    Ok(given.is_empty() || given.iter().any(|r| r[..] != me[..]))
}

pub async fn append(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    epoch: u32,
    ct: &[u8],
    ttl_secs: Option<u32>,
) -> Result<AccountReply> {
    if !relay.cloud {
        return Ok(refused("LogAppend", "This server keeps no messages."));
    }
    let Some(members) = members(relay, conv, &me.0).await? else {
        return Ok(refused("LogAppend", "not a conversation of yours"));
    };
    if ct.is_empty() || ct.len() > MAX_ENTRY {
        return Ok(refused("LogAppend", "That message is too long to keep."));
    }
    let writer = if is_channel(conv) {
        writer_of(relay.store(), conv, &me.0).await?
    } else {
        None
    };
    if let Some(w) = &writer {
        if let Some(rekey) = chain_gate(relay.store(), w, conv, &me.0, epoch, &members).await? {
            return Ok(rekey);
        }
    } else if is_channel(conv) {
        // A writer who has never put a chain here: a first post, to everyone
        if let Some(rekey) =
            owed_on_chain(relay.store(), conv, 0, None, &me.0, &members, Vec::new()).await?
        {
            return Ok(rekey);
        }
    } else if !reaches_both(relay.store(), conv, &me.0, epoch).await? {
        return Ok(AccountReply::LogRekey {
            conv: conv.to_string(),
        });
    }
    if !room_for(relay, &me, ct.len() as i64).await? {
        return Ok(refused(
            "LogAppend",
            "Your stored messages are over this server's limit.",
        ));
    }
    let server_at = now_ms();
    // The message's own timer when it has one, never past the relay's retention.
    let keep = ttl_secs
        .map(|t| i64::from(t) * 1000)
        .unwrap_or(i64::MAX)
        .min(relay.retention_ms);
    let keep_until = server_at.saturating_add(keep);
    let seq: i64 = db!(relay.store(), pool => {
        sqlx::query_scalar(
            "INSERT INTO voipc_log (conv, sender, epoch, server_at, keep_until, ct) VALUES ($1, $2, $3, $4, $5, $6) RETURNING seq",
        )
        .bind(conv)
        .bind(&me.0[..])
        .bind(i64::from(epoch))
        .bind(server_at)
        .bind(keep_until)
        .bind(ct)
        .fetch_one(pool)
        .await?
    });
    if let Some(w) = writer {
        // A write per hour at most, for the sweep's "posted lately"
        let hour = util::now() / 3600;
        db!(relay.store(), pool => {
            sqlx::query("UPDATE voipc_writers SET last_post_hour = $1 WHERE id = $2 AND last_post_hour <> $1")
                .bind(hour)
                .bind(w.id)
                .execute(pool)
                .await?;
        });
    }
    Ok(AccountReply::LogAppended {
        conv: conv.to_string(),
        seq,
        server_at: server_at as u64,
    })
}

/// Where a read of `conv` starts. Negative: at the newest `|after|` entries, then page as
/// usual. A client holds a few hundred per conversation, and a browser reads them back
/// after every reload, so a year's log is not sent to be thrown away. A channel's read
/// starts no lower than the floor the sweep stored; a direct conversation has none.
/// Also says that floor.
async fn read_start(relay: &Relay, conv: &str, after: i64, now_ms: i64) -> Result<(i64, i64)> {
    let after = if after < 0 {
        let first: Option<i64> = db!(relay.store(), pool => {
            sqlx::query_scalar(
                "SELECT seq FROM voipc_log WHERE conv = $1 AND keep_until > $2 ORDER BY seq DESC LIMIT 1 OFFSET $3",
            )
            .bind(conv)
            .bind(now_ms)
            .bind(after.saturating_abs().min(relay.kept_window.max(MAX_TAIL)) - 1)
            .fetch_optional(pool)
            .await?
        });
        first.map_or(0, |seq| seq - 1)
    } else {
        after
    };
    if !is_channel(conv) {
        return Ok((after, 0));
    }
    let floor: Option<i64> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT floor FROM voipc_log_floors WHERE conv = $1")
            .bind(conv)
            .fetch_optional(pool)
            .await?
    });
    let floor = floor.unwrap_or(0);
    Ok((after.max(floor - 1), floor))
}

/// After a restore (`db new-incarnation`): the next entry's number goes far past any the relay
/// gave out before it, the ones lost with the restore too. A device that had read those asks
/// only for what comes after them, and never heard of the entries that got their numbers again.
pub async fn number_past_restore(store: &Store) -> Result<()> {
    // Below 2^53, which a browser counts to, for two million restores
    const PAST: i64 = 1 << 32;
    match store {
        Store::Lite(b) => {
            let moved =
                sqlx::query("UPDATE sqlite_sequence SET seq = seq + $1 WHERE name = 'voipc_log'")
                    .bind(PAST)
                    .execute(&b.0)
                    .await?;
            // No row until something was written
            if moved.rows_affected() == 0 {
                sqlx::query("INSERT INTO sqlite_sequence (name, seq) SELECT 'voipc_log', COALESCE(MAX(seq), 0) + $1 FROM voipc_log")
                    .bind(PAST)
                    .execute(&b.0)
                    .await?;
            }
        }
        Store::Pg(b) => {
            // The highest row too: a restore of the data alone leaves the sequence at its start
            sqlx::query(
                "SELECT setval(pg_get_serial_sequence('voipc_log', 'seq'), $1 + GREATEST(
                   nextval(pg_get_serial_sequence('voipc_log', 'seq')),
                   (SELECT COALESCE(MAX(seq), 0) FROM voipc_log)))",
            )
            .bind(PAST)
            .execute(&b.0)
            .await?;
        }
    }
    Ok(())
}

pub async fn fetch(relay: &Relay, me: AccountId, conv: &str, after: i64) -> Result<AccountReply> {
    if !is_member(relay, conv, &me.0).await? {
        return Ok(refused("LogFetch", "not a conversation of yours"));
    }
    let now_ms = now_ms();
    let (after, _) = read_start(relay, conv, after, now_ms).await?;
    let rows: Vec<EntryRow> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT seq, sender, epoch, server_at, ct FROM voipc_log WHERE conv = $1 AND seq > $2 AND keep_until > $3
              ORDER BY seq LIMIT $4",
        )
        .bind(conv)
        .bind(after)
        .bind(now_ms)
        .bind(PAGE_ROWS + 1)
        .fetch_all(pool)
        .await?
    });
    let mut more = rows.len() as i64 > PAGE_ROWS;
    let mut bytes = 0;
    let mut entries = Vec::new();
    for (seq, sender, epoch, server_at, ct) in rows.into_iter().take(PAGE_ROWS as usize) {
        bytes += ct.len() + 64;
        if bytes > PAGE_BYTES && !entries.is_empty() {
            more = true;
            break;
        }
        entries.push(LogEntry {
            seq,
            sender: id16(sender),
            epoch: epoch as u32,
            server_at: server_at as u64,
            ct,
        });
    }
    let owed: Vec<Vec<u8>> = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT owner FROM voipc_pending WHERE conv = $1 AND recipient = $2").bind(conv).bind(&me.0[..]).fetch_all(pool).await?
    });
    Ok(AccountReply::LogPage {
        conv: conv.to_string(),
        entries,
        more,
        owed: owed.into_iter().map(id16).collect(),
    })
}

/// An account's direct conversations (`index`). The range keeps channels' rows out on both
/// databases: SQLite cannot narrow by a LIKE on a BINARY index, and a pattern starting
/// `d:%` narrows no further on Postgres. Within it this reads every direct row on the relay.
/// An account's direct conversations with something kept: where its id is the first in the
/// name, a range of `voipc_log_conv_seq` (`$1`..`$2`); the second (`$3`), one of
/// `voipc_log_dm_second` (0012). Not one read of every direct row (Round C).
pub const DIRECT_CONVS: &str = "SELECT conv, MAX(seq) FROM voipc_log
     WHERE conv >= $1 AND conv < $2 AND keep_until > $4 GROUP BY conv
     UNION
     SELECT conv, MAX(seq) FROM voipc_log
     WHERE conv >= 'd:' AND conv < 'd;' AND substr(conv, 36) = $3 AND keep_until > $4 GROUP BY conv
     ORDER BY 1";

/// The conversations with something for us, direct ones first, past 512 in several
/// answers, and every joiner still waiting for our keys (one `LogPending` per
/// conversation). A channel's newest entry is a walk down its index, not a read of the
/// whole log: a channel keeps thousands, and this runs at every connect.
pub async fn index(relay: &Relay, me: AccountId) -> Result<(AccountReply, Vec<AccountReply>)> {
    let hex = me.hex();
    let now_ms = now_ms();
    let mut convs: Vec<(String, i64)> = db!(relay.store(), pool => {
        sqlx::query_as(DIRECT_CONVS)
        .bind(format!("d:{hex}:"))
        .bind(format!("d:{hex};"))
        .bind(&hex)
        .bind(now_ms)
        .fetch_all(pool)
        .await?
    });
    let channels: Vec<(String, Option<i64>)> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT m.conv, (SELECT l.seq FROM voipc_log l WHERE l.conv = m.conv AND l.keep_until > $2 ORDER BY l.seq DESC LIMIT 1)
               FROM voipc_members m WHERE m.account = $1 ORDER BY m.conv",
        )
        .bind(&me.0[..])
        .bind(now_ms)
        .fetch_all(pool)
        .await?
    });
    convs.extend(channels.into_iter().filter_map(|(c, n)| Some((c, n?))));
    let rows: Vec<(String, Vec<u8>)> = db!(relay.store(), pool => {
        sqlx::query_as("SELECT conv, recipient FROM voipc_pending WHERE owner = $1 ORDER BY conv LIMIT $2")
            .bind(&me.0[..])
            .bind(PENDING_PER_INDEX as i64 + 1)
            .fetch_all(pool)
            .await?
    });
    let more = rows.len() > PENDING_PER_INDEX;
    let mut pending: Vec<AccountReply> = Vec::new();
    for (conv, r) in rows.into_iter().take(PENDING_PER_INDEX) {
        match pending.last_mut() {
            Some(AccountReply::LogPending { conv: c, joiners })
                if *c == conv && joiners.len() < MAX_MEMBERS =>
            {
                joiners.push(id16(r))
            }
            _ => pending.push(AccountReply::LogPending {
                conv,
                joiners: vec![id16(r)],
            }),
        }
    }
    let mut pages: Vec<Vec<(String, i64)>> = convs.chunks(512).map(<[_]>::to_vec).collect();
    let last = pages.pop().unwrap_or_default();
    pending.extend(
        pages
            .into_iter()
            .map(|convs| AccountReply::LogConvs { convs }),
    );
    if more {
        pending.push(AccountReply::LogPendingMore);
    }
    Ok((AccountReply::LogConvs { convs: last }, pending))
}

/// What taking a seat came to.
enum Seat {
    Taken(Vec<[u8; 16]>),
    /// Already had it: nobody is told again.
    Held,
    Full,
    Wait,
}

/// Makes `me` a stored member of each of `convs`, in one transaction, up to `cap` seats in
/// a log (0: no limit), and says for each which writers to tell: those who share. Writers
/// who do not are told nothing, and give a joiner a fresh step at their next post.
async fn take_seats(relay: &Relay, me: &[u8; 16], convs: &[&str], cap: i64) -> Result<Vec<Seat>> {
    let now = util::now();
    let strikes: i64 = db!(relay.store(), pool => {
        sqlx::query_scalar("SELECT CAST(strikes AS BIGINT) FROM voipc_reseats WHERE account = $1 AND last_at > $2")
            .bind(&me[..])
            .bind(now - RESEAT_WAIT_MAX_SECS)
            .fetch_optional(pool)
            .await?
    })
    .unwrap_or(0);
    let wait = RESEAT_WAIT_SECS
        .saturating_mul(1i64 << strikes.clamp(0, 16))
        .min(RESEAT_WAIT_MAX_SECS);
    let mut out = Vec::with_capacity(convs.len());
    let mut strikes = strikes;
    db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        for conv in convs {
            // The write comes first: on SQLite a read and then a write in one
            // transaction fails if anyone wrote in between.
            let added = sqlx::query("INSERT INTO voipc_members (conv, account, joined_at) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(*conv)
                .bind(&me[..])
                .bind(now)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            if added == 0 {
                out.push(Seat::Held);
                continue;
            }
            let left: Option<i64> = sqlx::query_scalar("SELECT left_at FROM voipc_left WHERE account = $1 AND conv = $2")
                .bind(&me[..])
                .bind(*conv)
                .fetch_optional(&mut *tx)
                .await?;
            let count: i64 = sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_members WHERE conv = $1")
                .bind(*conv)
                .fetch_one(&mut *tx)
                .await?;
            let waits = left.is_some_and(|at| now < at + wait);
            // ponytail: two at once can pass the count by one.
            if waits || (cap > 0 && count > cap) {
                sqlx::query("DELETE FROM voipc_members WHERE conv = $1 AND account = $2")
                    .bind(*conv)
                    .bind(&me[..])
                    .execute(&mut *tx)
                    .await?;
                out.push(if waits { Seat::Wait } else { Seat::Full });
                continue;
            }
            if left.is_some() {
                strikes += 1;
                sqlx::query("DELETE FROM voipc_left WHERE account = $1 AND conv = $2")
                    .bind(&me[..])
                    .bind(*conv)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "INSERT INTO voipc_reseats (account, strikes, last_at) VALUES ($1, $2, $3)
                     ON CONFLICT (account) DO UPDATE SET strikes = excluded.strikes, last_at = excluded.last_at",
                )
                .bind(&me[..])
                .bind(strikes.min(16) as i32)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "INSERT INTO voipc_pending (conv, owner, recipient, created_at)
                 SELECT w.conv, w.owner, $2, $3 FROM voipc_writers w
                   JOIN voipc_members m ON m.conv = w.conv AND m.account = w.owner
                  WHERE w.conv = $1 AND w.owner <> $2 AND w.shares = TRUE
                 ON CONFLICT DO NOTHING",
            )
            .bind(*conv)
            .bind(&me[..])
            .bind(now)
            .execute(&mut *tx)
            .await?;
            let owners: Vec<Vec<u8>> = sqlx::query_scalar("SELECT owner FROM voipc_pending WHERE conv = $1 AND recipient = $2")
                .bind(*conv)
                .bind(&me[..])
                .fetch_all(&mut *tx)
                .await?;
            out.push(Seat::Taken(owners.into_iter().map(id16).collect()));
        }
        tx.commit().await?;
    });
    Ok(out)
}

/// Makes `me` a stored member of a channel's log; `present` says the session
/// is in that channel now (the relay's own admission decided that). Also
/// says which writers to tell: each one that keeps keys here owes us an answer. `None`: no
/// seat was taken now (one held already, or refused).
pub async fn join(
    relay: &Relay,
    me: AccountId,
    conv: &str,
    present: bool,
) -> Result<(AccountReply, Option<Vec<[u8; 16]>>)> {
    if !relay.cloud {
        return Ok((refused("LogJoin", "This server keeps no messages."), None));
    }
    if !is_channel(conv) || !present {
        return Ok((refused("LogJoin", "Join the channel first."), None));
    }
    let joined = || AccountReply::LogJoined {
        conv: conv.to_string(),
    };
    let seat = take_seats(relay, &me.0, &[conv], relay.kept_seats).await?;
    Ok(match seat.into_iter().next() {
        Some(Seat::Taken(owners)) => (joined(), Some(owners)),
        Some(Seat::Full) => (
            refused(
                "LogJoin",
                "This channel keeps history for as many people as it can.",
            ),
            None,
        ),
        Some(Seat::Wait) => (
            refused(
                "LogJoin",
                "You stopped keeping this channel a moment ago. It can keep it for you again later.",
            ),
            None,
        ),
        _ => (joined(), None),
    })
}

/// `join` for many channels at once, which a silent follow sends: those of `present` it
/// could seat, the rest in `refused`, one answer for all reasons. A silent follow takes a
/// log only up to half of `kept_seats`: the rest of its seats are for someone who asked.
/// A returning account is seated already, and writes nothing. Also says, per conversation,
/// the writers to tell, which names every log a seat was taken in now.
pub async fn join_many(
    relay: &Relay,
    me: AccountId,
    convs: &[String],
    present: &[bool],
) -> Result<(AccountReply, Vec<(String, Vec<[u8; 16]>)>)> {
    if !relay.cloud {
        return Ok((
            refused("LogJoinMany", "This server keeps no messages."),
            Vec::new(),
        ));
    }
    if convs.len() > MAX_JOIN_MANY {
        return Ok((
            refused("LogJoinMany", "too many channels at once"),
            Vec::new(),
        ));
    }
    let held: HashSet<String> = db!(relay.store(), pool => {
        sqlx::query_scalar::<_, String>("SELECT conv FROM voipc_members WHERE account = $1")
            .bind(&me.0[..])
            .fetch_all(pool)
            .await?
    })
    .into_iter()
    .collect();
    let (mut joined, mut refused_here) = (Vec::new(), Vec::new());
    let mut wanted: Vec<&str> = Vec::new();
    for (conv, present) in convs.iter().zip(present) {
        if held.contains(conv) {
            joined.push(conv.clone());
        } else if *present && is_channel(conv) && !wanted.contains(&conv.as_str()) {
            wanted.push(conv);
        } else {
            refused_here.push(conv.clone());
        }
    }
    let mut told = Vec::new();
    if !wanted.is_empty() {
        let seats = take_seats(relay, &me.0, &wanted, relay.kept_seats / 2).await?;
        for (conv, seat) in wanted.into_iter().zip(seats) {
            match seat {
                Seat::Taken(owners) => {
                    joined.push(conv.to_string());
                    told.push((conv.to_string(), owners));
                }
                Seat::Held => joined.push(conv.to_string()),
                Seat::Full | Seat::Wait => refused_here.push(conv.to_string()),
            }
        }
    }
    Ok((
        AccountReply::LogJoinedMany {
            joined,
            refused: refused_here,
        },
        told,
    ))
}

/// `me` stops keeping a channel's log, and its seats in the channel's stored group exit (C4).
/// The exit is asked in the store before the membership row goes (dive 4 F7, review R2-1), so
/// a stop between the two still exits them at the group's next start: the row gone and no ask
/// left a seat keyed at every opening until its 90-day expiry.
pub async fn leave(relay: &Relay, me: AccountId, conv: &str) -> Result<AccountReply> {
    if !is_channel(conv) {
        return Ok(refused("LogLeave", "not a channel's log"));
    }
    relay
        .gk_log_leave(conv, me.0, remove(relay.store(), conv, &me.0))
        .await?;
    Ok(AccountReply::LogLeft {
        conv: conv.to_string(),
    })
}

/// Deletes what `me` wrote to the stored logs, in `conv` or everywhere, and
/// the keys it handed out for it. Other people's entries stay: they are
/// theirs. Its next post there starts a new key.
pub async fn purge(relay: &Relay, me: AccountId, conv: Option<&str>) -> Result<AccountReply> {
    let entries: u64 = db!(relay.store(), pool => {
        let mut tx = pool.begin().await?;
        let n = sqlx::query("DELETE FROM voipc_log WHERE sender = $1 AND ($2 IS NULL OR conv = $2)")
            .bind(&me.0[..])
            .bind(conv)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        sqlx::query("DELETE FROM voipc_wraps WHERE owner = $1 AND ($2 IS NULL OR conv = $2)").bind(&me.0[..]).bind(conv).execute(&mut *tx).await?;
        // Chains, buckets and every row in them, through their foreign keys
        sqlx::query("DELETE FROM voipc_writers WHERE owner = $1 AND ($2 IS NULL OR conv = $2)").bind(&me.0[..]).bind(conv).execute(&mut *tx).await?;
        tx.commit().await?;
        n
    });
    Ok(AccountReply::LogPurged {
        conv: conv.map(str::to_string),
        entries,
    })
}

/// Takes `account` out of a channel's log: it leaves, is kicked, or no longer
/// knows the channel's password. Every writer's next entry needs a new key, so if it
/// held one, a seat here waits (`take_seats`). Whether it held a seat: then the caller tells
/// the group key, its exit asked before this (`Relay::gk_ask_exit`, then `Groups::exit_from_log`).
pub async fn remove(store: &Store, conv: &str, account: &[u8; 16]) -> Result<bool> {
    let held: Option<i64> = db!(store, pool => {
        sqlx::query_scalar(
            "SELECT CAST(1 AS BIGINT) FROM voipc_writers w WHERE w.conv = $1 AND w.owner <> $2 AND (
                EXISTS (SELECT 1 FROM voipc_seats s WHERE s.writer = w.id AND s.recipient = $2)
                OR EXISTS (SELECT 1 FROM voipc_chain_wraps r WHERE r.writer = w.id AND r.recipient = $2)
             ) LIMIT 1",
        )
        .bind(conv)
        .bind(&account[..])
        .fetch_optional(pool)
        .await?
    });
    if held.is_some() {
        db!(store, pool => {
            // An account may be going as it leaves: then there is nobody to wait
            sqlx::query(
                "INSERT INTO voipc_left (account, conv, left_at) SELECT id, $2, $3 FROM acct_users WHERE id = $1
                 ON CONFLICT (account, conv) DO UPDATE SET left_at = excluded.left_at",
            )
            .bind(&account[..])
            .bind(conv)
            .bind(util::now())
            .execute(pool)
            .await?;
        });
    }
    unseat(store, conv, account).await
}

/// `remove` with no wait for a seat, for someone a gate put out. The wait stops a person
/// walking out and back at will, and this was someone else's doing: they follow the channel
/// again if they win it back, and each log would count against them, across every channel.
/// Whether it held a seat, as `remove`.
pub async fn unseat(store: &Store, conv: &str, account: &[u8; 16]) -> Result<bool> {
    let gone = db!(store, pool => {
        sqlx::query("DELETE FROM voipc_members WHERE conv = $1 AND account = $2").bind(conv).bind(&account[..]).execute(pool).await?.rows_affected()
    });
    db!(store, pool => {
        sqlx::query("DELETE FROM voipc_pending WHERE conv = $1 AND (owner = $2 OR recipient = $2)").bind(conv).bind(&account[..]).execute(pool).await?;
    });
    Ok(gone > 0)
}

/// The accounts keeping `conv`'s log.
pub async fn members_in(store: &Store, conv: &str) -> Result<Vec<[u8; 16]>> {
    let rows: Vec<Vec<u8>> = db!(store, pool => {
        sqlx::query_scalar("SELECT account FROM voipc_members WHERE conv = $1").bind(conv).fetch_all(pool).await?
    });
    Ok(rows.into_iter().map(id16).collect())
}

/// Keeps only `keep` of a channel's stored members (a new password: those in
/// the channel now are the ones who knew it). The members taken out.
pub async fn keep_only(store: &Store, conv: &str, keep: &[[u8; 16]]) -> Result<Vec<[u8; 16]>> {
    let mut out = Vec::new();
    for a in members_in(store, conv)
        .await?
        .into_iter()
        .filter(|a| !keep.contains(a))
    {
        if remove(store, conv, &a).await? {
            out.push(a);
        }
    }
    Ok(out)
}

pub async fn members_of(relay: &Relay, me: AccountId, conv: &str) -> Result<AccountReply> {
    if !is_channel(conv) || members(relay, conv, &me.0).await?.is_none() {
        return Ok(refused("LogMembers", "not a conversation of yours"));
    }
    let rows: Vec<MemberRow> = db!(relay.store(), pool => {
        sqlx::query_as(
            "SELECT u.id, u.username, i.identity_key, k.logkey, k.sig FROM voipc_members m
               JOIN voipc_logkeys k ON k.account = m.account
               JOIN voipc_identity i ON i.account = m.account
               JOIN acct_users u ON u.id = m.account
              WHERE m.conv = $1 ORDER BY m.account LIMIT $2",
        )
        .bind(conv)
        .bind(MAX_MEMBERS as i64)
        .fetch_all(pool)
        .await?
    });
    let members = rows
        .into_iter()
        .map(|(a, name, identity, logkey, sig)| LogKeyInfo {
            account: id16(a),
            name,
            identity,
            logkey,
            sig,
        })
        .collect();
    Ok(AccountReply::LogMembersFound {
        conv: conv.to_string(),
        members,
    })
}
