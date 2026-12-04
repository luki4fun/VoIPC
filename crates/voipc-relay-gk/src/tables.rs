//! The group key's tables (migration 0013, docs/GROUP-KEY.md §9): typed reads and writes for the
//! group actor's database store, and the two `voipc_meta` keys of restores and the switch. Only
//! stored groups come here: `c:` ids on a relay with accounts.
//!
//! A commit is stored in two steps, so that SQLite's single writer is never held for long:
//! `begin_commit`, then its material (`put_*`) in transactions of at most `STORE_BATCH` rows,
//! each tagged with the commit's id; then `move_head`, one small transaction of set-wise
//! statements. No read here returns a pending commit's material, and `sweep_orphans` takes the
//! material of a commit that never moved the head.
//!
//! `b`, `v` and commit ids are random u64, bound as i64 by their bits and compared for equality
//! only, never ordered in SQL. Epochs, joins, seeds, exit `seq` and times are counters, refused
//! past i64. Exit `seq` counts from 1, so `exits_upto` 0 is none.

use anyhow::{anyhow, bail, Result};
use l4f_accounts::store::Store;
use serde::{Deserialize, Serialize};
use voipc_crypto::group_key::{seat_record, GroupKind, Kind, MemberId, Pool, SeatRef, SeedRolls};
use voipc_protocol::gk::SelfRowIn;

/// Rows one transaction writes or deletes at most (Round C: the writer is soon free again).
pub const STORE_BATCH: usize = 1000;
/// Rows in one INSERT, far under either database's limit on bound values.
const PER_INSERT: usize = 100;
/// Postgres: the first key of `put_seat_keys`'s advisory lock ("gksk"), the second the
/// account's first bytes. Two-key locks never meet l4f's one-key guard.
const SEAT_KEYS_LOCK: i32 = 0x676b_736b;

pub type Gen = [u8; 16];
pub type Digest = [u8; 32];
/// A seat's record (§11.5): kind, id, tag(SK), tag(SX).
pub type SeatRec = [u8; 33];
/// A member's seat id (§11.5): the first 17 bytes of its seats' records.
pub type MemberRec = [u8; 17];
/// A keyholder as a maker: its seat id, then its raw KX.
pub type Maker = [u8; 49];

/// A commit's tag on the material it writes before its head move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CommitId(pub u64);

/// A stored group's head and generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub kind: GroupKind,
    pub gen: Gen,
    /// When the generation began, as the caller counts it.
    pub gen_time: u64,
    /// The database's `gk_incarnation` when this generation began.
    pub incarnation: [u8; 16],
    pub d: Digest,
    pub epoch: u32,
    pub join: u32,
    /// The next exit's `seq`. A head move never lowers it.
    pub exits_next: u64,
    pub rolls: SeedRolls,
    pub gated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupRow {
    pub grp: String,
    pub head: Head,
    /// Unix ms of the last head move.
    pub updated: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub d: Digest,
    pub gen: Gen,
    pub epoch: u32,
    pub j: u32,
    pub kind: Kind,
    /// The signer's clock, unix s.
    pub time: u64,
    pub body: Vec<u8>,
    pub sig: Vec<u8>,
    /// Why it is kept, a bit each; 0 and `sweep_headers` takes it.
    pub keep: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seat {
    pub seat: SeatRec,
    pub dh: [u8; 33],
    pub b: u64,
    pub pool: Pool,
    /// The newest seed it holds.
    pub seed: u32,
    pub last_use: u64,
    pub account: Option<[u8; 16]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct List {
    pub b: u64,
    pub v: u64,
    pub pool: Pool,
    /// The version it ratcheted from.
    pub via: Option<u64>,
    /// The version a row or welcome reaches it by.
    pub base_v: u64,
    pub epoch_made: u32,
    /// Set by `move_head`: the epoch it stopped being current in. `put_lists` ignores it.
    pub epoch_until: Option<u32>,
    /// In list order.
    pub seats: Vec<SeatRec>,
    pub digest: Digest,
    /// Set by `move_head`; `put_lists` ignores it.
    pub current: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WelcomeKind {
    /// To a version: it seats a new seat.
    Seat,
    /// To a seat already seated, in a seed roll.
    Seed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    pub seat: SeatRec,
    pub kind: WelcomeKind,
    pub s: u32,
    /// `(b, v)` of a seat welcome; `None` for a seed welcome.
    pub version: Option<(u64, u64)>,
    pub maker: Maker,
    pub bytes: Vec<u8>,
    /// When the relay stored it, unix ms.
    pub made: u64,
}

/// A row to one seat of one version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BucketRow {
    pub b: u64,
    pub v: u64,
    pub seat: SeatRec,
    pub s: u32,
    pub maker: Maker,
    pub bytes: Vec<u8>,
    pub epoch_made: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seal {
    pub epoch: u32,
    pub b: u64,
    pub v: u64,
    pub bytes: Vec<u8>,
}

/// One piece of an epoch's keyring: `j` 0 the sealed base, then a delta per Join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyringPiece {
    pub epoch: u32,
    pub j: u32,
    pub bytes: Vec<u8>,
}

/// A KRK welcome to the keyholder whose KX is `holder`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Krk {
    pub epoch: u32,
    pub holder: [u8; 32],
    pub maker: Maker,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    pub seq: u64,
    pub gen: Gen,
    pub seat: SeatRec,
    pub cause: u8,
    pub at: u64,
}

/// A keyholder's misses and declines (times), postcard in `voipc_gk_holders.missed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Misses {
    pub missed: Vec<u64>,
    pub declined: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    pub kx: [u8; 32],
    pub m: MemberRec,
    pub device: Option<Vec<u8>>,
    pub rank: u8,
    pub last_online: u64,
    pub missed: Misses,
    /// Its endorsed pair: `KRK` welcomes go to it while it is offline (2i).
    pub pair: Option<voipc_protocol::gk::EndorsedPair>,
}

/// A gated group's names: `kind` 0 an `added` list, 1 a header carrying `removed`, 2 the step
/// before the oldest kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    pub gen: Gen,
    pub epoch: u32,
    pub j: u32,
    pub kind: u8,
    pub time: u64,
    pub names_hash: Digest,
    pub list: Vec<u8>,
}

/// An account's seat keys (origin 0x01), as published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeatKeys {
    pub n: u32,
    pub kem: Vec<u8>,
    pub dh: Vec<u8>,
    pub made: u64,
    pub sig: Vec<u8>,
    pub published: u64,
}

/// What a head move changes beside the new head.
#[derive(Clone, Debug, Default)]
pub struct HeadMove<'a> {
    /// The head the commit was built on, as the relay holds it; `None` before a group's first.
    pub was: Option<Digest>,
    /// Headers to keep from now on: the new head, and whatever else the caller keeps.
    pub headers: &'a [Header],
    /// New `keep` bits of headers kept already.
    pub keep: &'a [(Digest, u32)],
    /// Buckets left with no current version (merged away).
    pub drops: &'a [u64],
    /// A Regenesis: every version this commit did not make stops. Its seats are left to
    /// `sweep_stale`, since no read returns a seat whose bucket has no current version.
    pub retire_all: bool,
    /// Every exit of this generation up to it is done.
    pub exits_upto: u64,
    /// The seats the commit removed (`Applied.removed`, as seat records): their rows go. Not
    /// read from `voipc_gk_exits`, whose write may have failed while memory went on (dive 4
    /// F2), and whose rows a Regenesis left behind may name a seat seated again since (F1).
    pub removed: &'a [Vec<u8>],
    pub names: &'a [Names],
    /// The keyholder entries the commit adds, with their pairs: written with the head, so a
    /// stop before the actor writes its entries loses no new entry's pair (dive 4 F5). A row
    /// already there stays but for a removal marked on it, which goes; the actor's own write
    /// brings it up to date.
    pub holders: &'a [Holder],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Done,
    /// The group's head is not `was`: nothing changed.
    OtherHead,
    /// The commit is not pending (swept, or moved already): nothing changed.
    NotPending,
}

// --- conversions ---

/// A random id's bits.
fn bits(x: u64) -> i64 {
    x as i64
}

fn unbits(x: i64) -> u64 {
    x as u64
}

/// A counter or a time, which the database holds only below i64::MAX.
fn count(x: u64, what: &str) -> Result<i64> {
    i64::try_from(x).map_err(|_| anyhow!("{what} {x} is past what the database holds"))
}

fn u64_of(x: i64, what: &str) -> Result<u64> {
    u64::try_from(x).map_err(|_| anyhow!("{what} {x} is negative"))
}

fn u32_of(x: i64, what: &str) -> Result<u32> {
    u32::try_from(x).map_err(|_| anyhow!("{what} {x} is not a u32"))
}

fn u8_of(x: i16, what: &str) -> Result<u8> {
    u8::try_from(x).map_err(|_| anyhow!("{what} {x} is not a u8"))
}

fn fixed<const N: usize>(v: Vec<u8>, what: &str) -> Result<[u8; N]> {
    let len = v.len();
    v.try_into()
        .map_err(|_| anyhow!("{what} is {len} bytes, not {N}"))
}

fn group_kind_code(k: GroupKind) -> i16 {
    match k {
        GroupKind::Text => 0,
        GroupKind::Voice => 1,
    }
}

fn group_kind_of(x: i16) -> Result<GroupKind> {
    match x {
        0 => Ok(GroupKind::Text),
        1 => Ok(GroupKind::Voice),
        _ => bail!("group kind {x} is unknown"),
    }
}

fn pool_code(p: Pool) -> i16 {
    match p {
        Pool::Accounts => 0,
        Pool::Conns => 1,
    }
}

fn pool_of(x: i16) -> Result<Pool> {
    match x {
        0 => Ok(Pool::Accounts),
        1 => Ok(Pool::Conns),
        _ => bail!("pool {x} is unknown"),
    }
}

/// Header kinds by their postcard index.
const KINDS: [Kind; 7] = [
    Kind::Genesis,
    Kind::Regenesis,
    Kind::Fresh,
    Kind::Join,
    Kind::KeyholdersAdd,
    Kind::KeyholdersRemove,
    Kind::KeyholdersReplace,
];

fn kind_code(k: Kind) -> i16 {
    KINDS.iter().position(|x| *x == k).unwrap_or(0) as i16
}

fn kind_of(x: i16) -> Result<Kind> {
    usize::try_from(x)
        .ok()
        .and_then(|i| KINDS.get(i).copied())
        .ok_or_else(|| anyhow!("header kind {x} is unknown"))
}

fn welcome_code(k: WelcomeKind) -> i16 {
    match k {
        WelcomeKind::Seat => 0,
        WelcomeKind::Seed => 1,
    }
}

fn welcome_of(x: i16) -> Result<WelcomeKind> {
    match x {
        0 => Ok(WelcomeKind::Seat),
        1 => Ok(WelcomeKind::Seed),
        _ => bail!("welcome kind {x} is unknown"),
    }
}

fn records(seats: &[SeatRec]) -> Vec<u8> {
    seats.concat()
}

fn records_of(v: &[u8]) -> Result<Vec<SeatRec>> {
    let (whole, rest) = v.as_chunks::<33>();
    if !rest.is_empty() {
        bail!("a seat list of {} bytes is not whole records", v.len());
    }
    Ok(whole.to_vec())
}

fn postcard_of<T: for<'de> Deserialize<'de>>(v: &[u8], what: &str) -> Result<T> {
    postcard::from_bytes(v).map_err(|e| anyhow!("{what} does not decode: {e}"))
}

/// Runs `$q` (one DELETE with `LIMIT $n` as its last bound value) until it takes nothing, a
/// short transaction each; the rows it took.
macro_rules! in_batches {
    ($store:expr, $q:expr, $($bind:expr),*) => {{
        let mut gone: u64 = 0;
        loop {
            let n = db!($store, pool => {
                sqlx::query($q)$(.bind($bind))*.bind(STORE_BATCH as i64).execute(pool).await?.rows_affected()
            });
            gone += n;
            if n == 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        gone
    }};
}

/// A transaction that writes. SQLite takes its write lock at BEGIN: a deferred transaction that
/// reads and then writes fails at once (BUSY) when another writer got in between, where this one
/// waits its turn (l4f's `begin_write`, log.rs's "the write comes first"). Postgres names READ
/// COMMITTED, under which each statement sees what an earlier lock waited for.
macro_rules! write_tx {
    ($store:expr, $tx:ident => $body:block) => {
        match $store {
            Store::Pg(b) => {
                let mut $tx =
                    b.0.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
                        .await?;
                $body
            }
            Store::Lite(b) => {
                let mut $tx = b.0.begin_with("BEGIN IMMEDIATE").await?;
                $body
            }
        }
    };
}

/// In a write transaction: material only for a commit pending in this group. A commit swept,
/// moved already or of another group would have it read at once and never swept.
macro_rules! ensure_pending {
    ($tx:ident, $grp:expr, $c:expr) => {{
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT commit_id FROM voipc_gk_pending WHERE grp = $1 AND commit_id = $2",
        )
        .bind($grp)
        .bind(bits($c.0))
        .fetch_optional(&mut *$tx)
        .await?;
        if found.is_none() {
            bail!("commit {:016x} is not pending in {}", $c.0, $grp);
        }
    }};
}

// --- voipc_meta: restores and the switch (plan 2i) ---

async fn meta(store: &Store, k: &str) -> Result<Option<Vec<u8>>> {
    Ok(db!(store, pool => {
        sqlx::query_scalar("SELECT v FROM voipc_meta WHERE k = $1").bind(k).fetch_optional(pool).await?
    }))
}

/// The database's incarnation, made at the first start with the switch on.
pub async fn gk_incarnation(store: &Store) -> Result<Option<[u8; 16]>> {
    meta(store, "gk_incarnation")
        .await?
        .map(|v| fixed(v, "voipc_meta.gk_incarnation"))
        .transpose()
}

/// The switch at the last start.
#[cfg(any(test, feature = "test-support"))]
pub async fn gk_switch(store: &Store) -> Result<Option<bool>> {
    Ok(meta(store, "gk_switch").await?.map(|v| v == [1]))
}

/// `db new-incarnation`, after a restore with the relay stopped: every stored group starts a
/// new generation when it next starts.
pub async fn new_incarnation(store: &Store) -> Result<[u8; 16]> {
    let fresh: [u8; 16] = rand::random();
    db!(store, pool => {
        sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ('gk_incarnation', $1) ON CONFLICT (k) DO UPDATE SET v = excluded.v")
            .bind(&fresh[..])
            .execute(pool)
            .await?;
    });
    Ok(fresh)
}

/// At start: notes the switch, and with it on gives the incarnation groups are measured
/// against. A start with it on after one with it off makes a new incarnation, since the exits
/// of the off run reached no keyholder (§5.14).
pub async fn gk_start(store: &Store, on: bool) -> Result<Option<[u8; 16]>> {
    let inc: Option<Vec<u8>> = write_tx!(store, tx => {
        let was: Option<Vec<u8>> = sqlx::query_scalar("SELECT v FROM voipc_meta WHERE k = 'gk_switch'")
            .fetch_optional(&mut *tx)
            .await?;
        let mut inc: Option<Vec<u8>> = sqlx::query_scalar("SELECT v FROM voipc_meta WHERE k = 'gk_incarnation'")
            .fetch_optional(&mut *tx)
            .await?;
        if on && (inc.is_none() || was.as_deref() == Some(&[0u8][..])) {
            let fresh: [u8; 16] = rand::random();
            sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ('gk_incarnation', $1) ON CONFLICT (k) DO UPDATE SET v = excluded.v")
                .bind(&fresh[..])
                .execute(&mut *tx)
                .await?;
            inc = Some(fresh.to_vec());
        }
        sqlx::query("INSERT INTO voipc_meta (k, v) VALUES ('gk_switch', $1) ON CONFLICT (k) DO UPDATE SET v = excluded.v")
            .bind(&[u8::from(on)][..])
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        inc
    });
    if !on {
        return Ok(None);
    }
    inc.map(|v| fixed(v, "voipc_meta.gk_incarnation"))
        .transpose()
}

// --- groups ---

type GroupTuple = (
    String,
    i16,
    Vec<u8>,
    i64,
    Vec<u8>,
    Vec<u8>,
    i64,
    i64,
    i64,
    Vec<u8>,
    bool,
    i64,
);

fn group_row(t: GroupTuple) -> Result<GroupRow> {
    let (grp, kind, gen, gen_time, inc, d, epoch, join, exits_next, rolls, gated, updated) = t;
    Ok(GroupRow {
        grp,
        head: Head {
            kind: group_kind_of(kind)?,
            gen: fixed(gen, "gen")?,
            gen_time: u64_of(gen_time, "gen_time")?,
            incarnation: fixed(inc, "incarnation")?,
            d: fixed(d, "head_d")?,
            epoch: u32_of(epoch, "head_epoch")?,
            join: u32_of(join, "head_join")?,
            exits_next: u64_of(exits_next, "exits_next")?,
            rolls: postcard_of(&rolls, "rolls")?,
            gated,
        },
        updated: u64_of(updated, "updated")?,
    })
}

pub async fn group(store: &Store, grp: &str) -> Result<Option<GroupRow>> {
    let row: Option<GroupTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT grp, kind, gen, gen_time, incarnation, head_d, head_epoch, head_join, exits_next, rolls, gated, updated
             FROM voipc_gk_groups WHERE grp = $1",
        )
        .bind(grp)
        .fetch_optional(pool)
        .await?
    });
    row.map(group_row).transpose()
}

/// Every stored group's id.
pub async fn groups(store: &Store) -> Result<Vec<String>> {
    Ok(db!(store, pool => {
        sqlx::query_scalar("SELECT grp FROM voipc_gk_groups").fetch_all(pool).await?
    }))
}

/// Every generation the group had, with when each began (unix ms).
pub async fn gens(store: &Store, grp: &str) -> Result<Vec<(Gen, u64)>> {
    let rows: Vec<(Vec<u8>, i64)> = db!(store, pool => {
        sqlx::query_as("SELECT gen, started FROM voipc_gk_gens WHERE grp = $1")
            .bind(grp)
            .fetch_all(pool)
            .await?
    });
    rows.into_iter()
        .map(|(g, t)| Ok((fixed(g, "gen")?, u64_of(t, "started")?)))
        .collect()
}

/// A group of an older incarnation loses what its next generation must not reuse: the keyring,
/// the KRK welcomes and every welcome of `gen`, the generation its head had when the actor found
/// it. One batch of each; called until it takes nothing. A new generation that lands meanwhile
/// keeps its own. What kept history reads (headers, seals, rows, lists) stays for the sweeps.
pub async fn reset_step(store: &Store, grp: &str, gen: &Gen) -> Result<u64> {
    let mut gone = 0;
    for q in [
        "DELETE FROM voipc_gk_keyring WHERE (grp, gen, epoch, j) IN
         (SELECT grp, gen, epoch, j FROM voipc_gk_keyring WHERE grp = $1 AND gen = $2 LIMIT $3)",
        "DELETE FROM voipc_gk_krk WHERE (grp, gen, epoch, holder) IN
         (SELECT grp, gen, epoch, holder FROM voipc_gk_krk WHERE grp = $1 AND gen = $2 LIMIT $3)",
        "DELETE FROM voipc_gk_welcomes WHERE (grp, gen, seat, kind, s) IN
         (SELECT grp, gen, seat, kind, s FROM voipc_gk_welcomes WHERE grp = $1 AND gen = $2 LIMIT $3)",
    ] {
        gone += db!(store, pool => {
            sqlx::query(q).bind(grp).bind(&gen[..]).bind(STORE_BATCH as i64).execute(pool).await?.rows_affected()
        });
    }
    Ok(gone)
}

// --- storing a commit (plan 2g) ---

/// The pending row first: from here the commit's material is invisible until its head moves.
pub async fn begin_commit(store: &Store, grp: &str) -> Result<CommitId> {
    let c = CommitId(rand::random());
    db!(store, pool => {
        sqlx::query("INSERT INTO voipc_gk_pending (grp, commit_id, started) VALUES ($1, $2, $3)")
            .bind(grp)
            .bind(bits(c.0))
            .bind(now_ms())
            .execute(pool)
            .await?;
    });
    Ok(c)
}

/// The version ids a commit makes (rule 16), its first material, each `(b, v)`. `Some(v)`: `v`
/// was used in this generation by a commit that moved the head, or by a stale attempt for
/// another bucket, and the commit fails `CHECK`. An id a commit that never moved the head left
/// for the same bucket is taken over, so a rebase may reuse its stale attempt's versions
/// (`put_lists` then checks they are the same, §4.1).
pub async fn put_vids(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    vs: &[(u64, u64)],
) -> Result<Option<u64>> {
    for batch in vs.chunks(STORE_BATCH) {
        let used = write_tx!(store, tx => {
            ensure_pending!(tx, grp, c);
            let mut used = None;
            for (b, v) in batch {
                let n = sqlx::query(
                    "INSERT INTO voipc_gk_vids (grp, gen, v, b, commit_id) VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (grp, gen, v) DO UPDATE SET commit_id = excluded.commit_id
                     WHERE voipc_gk_vids.commit_id IS NOT NULL AND voipc_gk_vids.b = excluded.b",
                )
                .bind(grp)
                .bind(&gen[..])
                .bind(bits(*v))
                .bind(bits(*b))
                .bind(bits(c.0))
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if n == 0 {
                    used = Some(*v);
                    break;
                }
            }
            if used.is_none() {
                tx.commit().await?;
            }
            used
        });
        if used.is_some() {
            return Ok(used);
        }
    }
    Ok(None)
}

/// The commit's new versions, not current until its head moves. `Some((b, v))`: that version is
/// stored already, by a commit that moved the head, or by a stale attempt with other seats or as
/// a ratchet, and the commit fails `CHECK` (§4.1: a rebase reuses a version only with the same
/// seats, and never a ratchet). A stale attempt's same version is taken over.
pub async fn put_lists(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    lists: &[List],
) -> Result<Option<(u64, u64)>> {
    for batch in lists.chunks(STORE_BATCH) {
        let refused = write_tx!(store, tx => {
            ensure_pending!(tx, grp, c);
            let mut refused = None;
            for part in batch.chunks(PER_INSERT) {
                let mut q = sqlx::QueryBuilder::new(
                    "INSERT INTO voipc_gk_lists (grp, gen, b, v, pool, via, base_v, epoch_made, seats, digest, current, commit_id) ",
                );
                q.push_values(part, |mut t, l| {
                    t.push_bind(grp)
                        .push_bind(&gen[..])
                        .push_bind(bits(l.b))
                        .push_bind(bits(l.v))
                        .push_bind(pool_code(l.pool))
                        .push_bind(l.via.map(bits))
                        .push_bind(bits(l.base_v))
                        .push_bind(i64::from(l.epoch_made))
                        .push_bind(records(&l.seats))
                        .push_bind(&l.digest[..])
                        .push_bind(false)
                        .push_bind(bits(c.0));
                });
                q.push(
                    " ON CONFLICT (grp, gen, b, v) DO UPDATE SET epoch_made = excluded.epoch_made,
                     commit_id = excluded.commit_id
                     WHERE NOT voipc_gk_lists.current AND voipc_gk_lists.via IS NULL AND excluded.via IS NULL
                     AND voipc_gk_lists.pool = excluded.pool AND voipc_gk_lists.base_v = excluded.base_v
                     AND voipc_gk_lists.seats = excluded.seats AND voipc_gk_lists.digest = excluded.digest
                     AND EXISTS (SELECT 1 FROM voipc_gk_pending p
                       WHERE p.grp = voipc_gk_lists.grp AND p.commit_id = voipc_gk_lists.commit_id)",
                );
                let n = q.build().persistent(false).execute(&mut *tx).await?.rows_affected();
                if n == part.len() as u64 {
                    continue;
                }
                // Which one: every list written here is this commit's now
                for l in part {
                    let by: Option<i64> = sqlx::query_scalar(
                        "SELECT commit_id FROM voipc_gk_lists WHERE grp = $1 AND gen = $2 AND b = $3 AND v = $4",
                    )
                    .bind(grp)
                    .bind(&gen[..])
                    .bind(bits(l.b))
                    .bind(bits(l.v))
                    .fetch_optional(&mut *tx)
                    .await?;
                    if by != Some(bits(c.0)) {
                        refused = Some((l.b, l.v));
                        break;
                    }
                }
                if refused.is_none() {
                    bail!("a version of this commit was not stored in {grp}");
                }
                break;
            }
            if refused.is_none() {
                tx.commit().await?;
            }
            refused
        });
        if refused.is_some() {
            return Ok(refused);
        }
    }
    Ok(None)
}

/// Seats a commit seats (each `b` its bucket): not seated until the head moves. A row the seat
/// left behind (an orphan's, or one whose bucket is gone) is written over.
pub async fn put_new_seats(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    seats: &[Seat],
) -> Result<()> {
    for s in seats {
        count(s.last_use, "last_use")?;
    }
    for batch in seats.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            ensure_pending!(tx, grp, c);
            for part in batch.chunks(PER_INSERT) {
                let mut q = sqlx::QueryBuilder::new(
                    "INSERT INTO voipc_gk_seats (grp, gen, seat, dh, b, next_b, next_commit, pool, seed, last_use, account) ",
                );
                q.push_values(part, |mut t, s| {
                    t.push_bind(grp)
                        .push_bind(&gen[..])
                        .push_bind(&s.seat[..])
                        .push_bind(&s.dh[..])
                        .push_bind(None::<i64>)
                        .push_bind(bits(s.b))
                        .push_bind(bits(c.0))
                        .push_bind(pool_code(s.pool))
                        .push_bind(i64::from(s.seed))
                        .push_bind(s.last_use as i64)
                        .push_bind(s.account.as_ref().map(|a| &a[..]));
                });
                q.push(
                    " ON CONFLICT (grp, gen, seat) DO UPDATE SET dh = excluded.dh, next_b = excluded.next_b,
                     next_commit = excluded.next_commit, pool = excluded.pool, seed = excluded.seed,
                     last_use = excluded.last_use, account = excluded.account",
                );
                q.build().persistent(false).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

/// Seated seats a commit moves to another bucket (a merge), there once the head moves.
pub async fn put_moves(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    moves: &[(SeatRec, u64)],
) -> Result<()> {
    for batch in moves.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            ensure_pending!(tx, grp, c);
            for (seat, b) in batch {
                let n = sqlx::query(
                    "UPDATE voipc_gk_seats SET next_b = $1, next_commit = $2
                     WHERE grp = $3 AND gen = $4 AND seat = $5 AND b IS NOT NULL",
                )
                .bind(bits(*b))
                .bind(bits(c.0))
                .bind(grp)
                .bind(&gen[..])
                .bind(&seat[..])
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if n == 0 {
                    bail!("a seat this commit moves is not seated in {grp}");
                }
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

/// The commit's rows. Each goes to a version this commit listed (`put_lists` first): a version's
/// rows go with its list, which is how an orphan's are found again without an index by commit.
/// Rows a stale attempt left in a version this commit took over go (they are never read: a row
/// is read only by the commit that owns its version).
pub async fn put_rows(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    rows: &[BucketRow],
) -> Result<()> {
    for batch in rows.chunks(STORE_BATCH) {
        let mut versions: Vec<(u64, u64)> = batch.iter().map(|r| (r.b, r.v)).collect();
        versions.sort_unstable();
        versions.dedup();
        write_tx!(store, tx => {
            ensure_pending!(tx, grp, c);
            for (b, v) in &versions {
                let by: Option<i64> = sqlx::query_scalar(
                    "SELECT commit_id FROM voipc_gk_lists WHERE grp = $1 AND gen = $2 AND b = $3 AND v = $4",
                )
                .bind(grp)
                .bind(&gen[..])
                .bind(bits(*b))
                .bind(bits(*v))
                .fetch_optional(&mut *tx)
                .await?;
                if by != Some(bits(c.0)) {
                    bail!("a row to a version this commit did not list in {grp}");
                }
                // At most the version's seats: the takeover checked they are the same
                sqlx::query(
                    "DELETE FROM voipc_gk_rows WHERE grp = $1 AND gen = $2 AND b = $3 AND v = $4 AND commit_id <> $5",
                )
                .bind(grp)
                .bind(&gen[..])
                .bind(bits(*b))
                .bind(bits(*v))
                .bind(bits(c.0))
                .execute(&mut *tx)
                .await?;
            }
            for part in batch.chunks(PER_INSERT) {
                let mut q = sqlx::QueryBuilder::new(
                    "INSERT INTO voipc_gk_rows (grp, gen, b, v, seat, s, maker, bytes, epoch_made, commit_id) ",
                );
                q.push_values(part, |mut t, r| {
                    t.push_bind(grp)
                        .push_bind(&gen[..])
                        .push_bind(bits(r.b))
                        .push_bind(bits(r.v))
                        .push_bind(&r.seat[..])
                        .push_bind(i64::from(r.s))
                        .push_bind(&r.maker[..])
                        .push_bind(r.bytes.as_slice())
                        .push_bind(i64::from(r.epoch_made))
                        .push_bind(bits(c.0));
                });
                q.push(
                    " ON CONFLICT (grp, gen, b, v, seat) DO UPDATE SET s = excluded.s, maker = excluded.maker,
                     bytes = excluded.bytes, epoch_made = excluded.epoch_made, commit_id = excluded.commit_id",
                );
                q.build().persistent(false).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

/// The commit's seat welcomes (`WelcomeKind::Seat`, each with its version).
pub async fn put_welcomes(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    welcomes: &[Welcome],
) -> Result<()> {
    if welcomes.iter().any(|w| w.kind != WelcomeKind::Seat) {
        bail!("a commit stores seat welcomes only: seed welcomes come in pages");
    }
    write_welcomes(store, grp, Some(c), gen, welcomes).await
}

/// A seed-welcome page, which is no commit: each seat holds `s` from now on.
pub async fn put_seed_welcomes(
    store: &Store,
    grp: &str,
    gen: &Gen,
    welcomes: &[Welcome],
) -> Result<()> {
    if welcomes.iter().any(|w| w.kind != WelcomeKind::Seed) {
        bail!("a seed-welcome page holds seed welcomes only");
    }
    write_welcomes(store, grp, None, gen, welcomes).await
}

async fn write_welcomes(
    store: &Store,
    grp: &str,
    c: Option<CommitId>,
    gen: &Gen,
    welcomes: &[Welcome],
) -> Result<()> {
    for w in welcomes {
        if (w.kind == WelcomeKind::Seat) != w.version.is_some() {
            bail!("a seat welcome names its version, a seed welcome none");
        }
        count(w.made, "made")?;
    }
    for batch in welcomes.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            if let Some(c) = c {
                ensure_pending!(tx, grp, c);
            }
            for part in batch.chunks(PER_INSERT) {
                let mut q = sqlx::QueryBuilder::new(
                    "INSERT INTO voipc_gk_welcomes (grp, gen, seat, kind, s, b, v, maker, bytes, made, commit_id) ",
                );
                q.push_values(part, |mut t, w| {
                    t.push_bind(grp)
                        .push_bind(&gen[..])
                        .push_bind(&w.seat[..])
                        .push_bind(welcome_code(w.kind))
                        .push_bind(i64::from(w.s))
                        .push_bind(w.version.map(|(b, _)| bits(b)))
                        .push_bind(w.version.map(|(_, v)| bits(v)))
                        .push_bind(&w.maker[..])
                        .push_bind(w.bytes.as_slice())
                        .push_bind(w.made as i64)
                        .push_bind(c.map(|c| bits(c.0)));
                });
                q.push(
                    " ON CONFLICT (grp, gen, seat, kind, s) DO UPDATE SET b = excluded.b, v = excluded.v,
                     maker = excluded.maker, bytes = excluded.bytes, made = excluded.made, commit_id = excluded.commit_id",
                );
                q.build().persistent(false).execute(&mut *tx).await?;
            }
            if c.is_none() {
                for w in batch {
                    sqlx::query(
                        "UPDATE voipc_gk_seats SET seed = CASE WHEN seed < $1 THEN $1 ELSE seed END
                         WHERE grp = $2 AND gen = $3 AND seat = $4",
                    )
                    .bind(i64::from(w.s))
                    .bind(grp)
                    .bind(&gen[..])
                    .bind(&w.seat[..])
                    .execute(&mut *tx)
                    .await?;
                }
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

pub async fn put_seals(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    seals: &[Seal],
) -> Result<()> {
    for batch in seals.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            ensure_pending!(tx, grp, c);
            for part in batch.chunks(PER_INSERT) {
                let mut q = sqlx::QueryBuilder::new(
                    "INSERT INTO voipc_gk_seals (grp, gen, epoch, b, v, bytes, commit_id) ",
                );
                q.push_values(part, |mut t, s| {
                    t.push_bind(grp)
                        .push_bind(&gen[..])
                        .push_bind(i64::from(s.epoch))
                        .push_bind(bits(s.b))
                        .push_bind(bits(s.v))
                        .push_bind(s.bytes.as_slice())
                        .push_bind(bits(c.0));
                });
                q.push(
                    " ON CONFLICT (grp, gen, epoch, b, v) DO UPDATE SET bytes = excluded.bytes, commit_id = excluded.commit_id",
                );
                q.build().persistent(false).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

pub async fn put_keyring(
    store: &Store,
    grp: &str,
    c: CommitId,
    gen: &Gen,
    pieces: &[KeyringPiece],
) -> Result<()> {
    write_tx!(store, tx => {
        ensure_pending!(tx, grp, c);
        for p in pieces {
            sqlx::query(
                "INSERT INTO voipc_gk_keyring (grp, gen, epoch, j, bytes, commit_id) VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (grp, gen, epoch, j) DO UPDATE SET bytes = excluded.bytes, commit_id = excluded.commit_id",
            )
            .bind(grp)
            .bind(&gen[..])
            .bind(i64::from(p.epoch))
            .bind(i64::from(p.j))
            .bind(p.bytes.as_slice())
            .bind(bits(c.0))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    });
    Ok(())
}

pub async fn put_krk(store: &Store, grp: &str, c: CommitId, gen: &Gen, krk: &[Krk]) -> Result<()> {
    write_tx!(store, tx => {
        ensure_pending!(tx, grp, c);
        for k in krk {
            sqlx::query(
                "INSERT INTO voipc_gk_krk (grp, gen, epoch, holder, maker, bytes, commit_id) VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (grp, gen, epoch, holder) DO UPDATE SET maker = excluded.maker, bytes = excluded.bytes,
                 commit_id = excluded.commit_id",
            )
            .bind(grp)
            .bind(&gen[..])
            .bind(i64::from(k.epoch))
            .bind(&k.holder[..])
            .bind(&k.maker[..])
            .bind(k.bytes.as_slice())
            .bind(bits(c.0))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    });
    Ok(())
}

/// `move_head`: the commit's lists become current, its seats seated, its version ids used.
pub const LISTS_LAND: &str = "UPDATE voipc_gk_lists SET current = TRUE WHERE (grp, gen, b, v) IN
     (SELECT grp, gen, b, v FROM voipc_gk_lists WHERE grp = $1 AND commit_id = $2)";
/// Seats a head move deletes in one statement (bind parameters stay far under both stores' caps).
const REMOVED_PER_STATEMENT: usize = 400;
pub const SEATS_LAND: &str = "UPDATE voipc_gk_seats SET b = next_b, next_b = NULL, next_commit = NULL
     WHERE (grp, gen, seat) IN (SELECT grp, gen, seat FROM voipc_gk_seats WHERE grp = $1 AND next_commit = $2)";
pub const VIDS_LAND: &str = "UPDATE voipc_gk_vids SET commit_id = NULL WHERE (grp, gen, v) IN
     (SELECT grp, gen, v FROM voipc_gk_vids WHERE grp = $1 AND commit_id = $2)";

/// The one small transaction that makes commit `c` the head: the group's row, its headers and
/// names, the lists' `current`/`epoch_until`, its seats, its version ids, the exits it dealt
/// with and their seats, the keyholder entries it adds, and its pending row. Each step is one
/// statement over many rows, never a statement a row, but for `drops`, `keep` and the entries
/// (at most 8). Only after `Moved::Done` may pushes go out.
///
/// A statement that finds its rows by a secondary index names them by key through a subquery
/// on that index: without ANALYZE, SQLite would rather scan the primary key's `(grp, gen)`
/// prefix, every list or seat the group kept.
pub async fn move_head(
    store: &Store,
    grp: &str,
    c: CommitId,
    head: &Head,
    mv: &HeadMove<'_>,
) -> Result<Moved> {
    let rolls = postcard::to_allocvec(&head.rolls)?;
    let gen_time = count(head.gen_time, "gen_time")?;
    let exits_next = count(head.exits_next, "exits_next")?;
    let exits_upto = count(mv.exits_upto, "exits_upto")?;
    let mut headers = Vec::with_capacity(mv.headers.len());
    for h in mv.headers {
        headers.push((h, count(h.time, "header time")?));
    }
    let mut names = Vec::with_capacity(mv.names.len());
    for n in mv.names {
        names.push((n, count(n.time, "names time")?));
    }
    let mut holders = Vec::with_capacity(mv.holders.len());
    for h in mv.holders {
        let missed = postcard::to_allocvec(&h.missed)?;
        let pair = h.pair.as_ref().map(postcard::to_allocvec).transpose()?;
        holders.push((h, missed, pair, count(h.last_online, "last_online")?));
    }
    let epoch = i64::from(head.epoch);
    let now = now_ms();
    let moved = write_tx!(store, tx => {
        let pending = sqlx::query("DELETE FROM voipc_gk_pending WHERE grp = $1 AND commit_id = $2")
            .bind(grp)
            .bind(bits(c.0))
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if pending == 0 {
            return Ok(Moved::NotPending);
        }
        // gen, head_d, head_epoch, incarnation
        type Row = (Vec<u8>, Vec<u8>, i64, Vec<u8>);
        let row: Option<Row> = sqlx::query_as(
            "SELECT gen, head_d, head_epoch, incarnation FROM voipc_gk_groups WHERE grp = $1",
        )
        .bind(grp)
        .fetch_optional(&mut *tx)
        .await?;
        // A row of an older incarnation (a restore, or the switch off and on, §5.7 "Restore") is no
        // head to race: the actor loaded it as a new generation with no head, and its Genesis
        // goes over it. A row of this incarnation is taken over only by the head it holds, so a
        // read that failed at the actor's start never starts a new generation over a healthy one
        // (dive 3 F6, dive 4 F4)
        let mut stale = mv.was.is_none()
            && row
                .as_ref()
                .is_some_and(|r| r.3.as_slice() != head.incarnation.as_slice());
        // So is a row whose head header the store lost (`load` starts anew over it too)
        if let (true, false, Some(r)) = (mv.was.is_none(), stale, &row) {
            let held: Option<i64> =
                sqlx::query_scalar("SELECT CAST(1 AS BIGINT) FROM voipc_gk_headers WHERE grp = $1 AND d = $2")
                    .bind(grp)
                    .bind(r.1.as_slice())
                    .fetch_optional(&mut *tx)
                    .await?;
            stale = held.is_none();
        }
        let was: Option<&[u8]> = match (&row, stale) {
            (Some(r), true) => Some(r.1.as_slice()),
            _ => mv.was.as_ref().map(|d| &d[..]),
        };
        if row.as_ref().map(|o| o.1.as_slice()) != was {
            return Ok(Moved::OtherHead);
        }
        let old = row.as_ref().map(|r| (r.0.clone(), r.1.clone(), r.2));
        // Written only over the head the commit was built on. A new generation's eager pages
        // are all still to be asked (`eager_after` empty: from the first account, review P3)
        let n = sqlx::query(
            "INSERT INTO voipc_gk_groups (grp, kind, gen, gen_time, incarnation, head_d, head_epoch, head_join, exits_next, rolls, gated, updated, eager_after)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $14)
             ON CONFLICT (grp) DO UPDATE SET kind = excluded.kind, gen = excluded.gen, gen_time = excluded.gen_time,
             incarnation = excluded.incarnation, head_d = excluded.head_d, head_epoch = excluded.head_epoch,
             head_join = excluded.head_join,
             exits_next = CASE WHEN voipc_gk_groups.exits_next > excluded.exits_next THEN voipc_gk_groups.exits_next ELSE excluded.exits_next END,
             rolls = excluded.rolls, gated = excluded.gated, updated = excluded.updated,
             eager_after = CASE WHEN voipc_gk_groups.gen = excluded.gen THEN voipc_gk_groups.eager_after ELSE excluded.eager_after END
             WHERE voipc_gk_groups.head_d = $13",
        )
        .bind(grp)
        .bind(group_kind_code(head.kind))
        .bind(&head.gen[..])
        .bind(gen_time)
        .bind(&head.incarnation[..])
        .bind(&head.d[..])
        .bind(epoch)
        .bind(i64::from(head.join))
        .bind(exits_next)
        .bind(rolls.as_slice())
        .bind(head.gated)
        .bind(now)
        .bind(was.unwrap_or(&[][..]))
        .bind(&[0u8; 0][..])
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n != 1 {
            return Ok(Moved::OtherHead);
        }
        sqlx::query("INSERT INTO voipc_gk_gens (grp, gen, started) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
            .bind(grp)
            .bind(&head.gen[..])
            .bind(now)
            .execute(&mut *tx)
            .await?;
        // A new generation: the old one's lists stop and its open exits are moot
        if let Some((old_gen, _, old_epoch)) = &old {
            if old_gen.as_slice() != head.gen.as_slice() {
                sqlx::query(
                    "UPDATE voipc_gk_lists SET current = FALSE, epoch_until = $1 WHERE (grp, gen, b, v) IN
                     (SELECT grp, gen, b, v FROM voipc_gk_lists WHERE grp = $2 AND gen = $3 AND current = TRUE)",
                )
                .bind(old_epoch + 1)
                .bind(grp)
                .bind(old_gen.as_slice())
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM voipc_gk_exits WHERE grp = $1 AND gen = $2")
                    .bind(grp)
                    .bind(old_gen.as_slice())
                    .execute(&mut *tx)
                    .await?;
            }
        }
        // Versions the commit replaced, and buckets it merged away
        sqlx::query(
            "UPDATE voipc_gk_lists SET current = FALSE, epoch_until = $1
             WHERE grp = $2 AND gen = $3 AND current
             AND b IN (SELECT b FROM voipc_gk_lists WHERE grp = $2 AND commit_id = $4)",
        )
        .bind(epoch)
        .bind(grp)
        .bind(&head.gen[..])
        .bind(bits(c.0))
        .execute(&mut *tx)
        .await?;
        if mv.retire_all {
            sqlx::query(
                "UPDATE voipc_gk_lists SET current = FALSE, epoch_until = $1 WHERE (grp, gen, b, v) IN
                 (SELECT grp, gen, b, v FROM voipc_gk_lists WHERE grp = $2 AND gen = $3 AND current = TRUE)
                 AND commit_id <> $4",
            )
            .bind(epoch)
            .bind(grp)
            .bind(&head.gen[..])
            .bind(bits(c.0))
            .execute(&mut *tx)
            .await?;
        }
        for b in mv.drops {
            sqlx::query(
                "UPDATE voipc_gk_lists SET current = FALSE, epoch_until = $1 WHERE grp = $2 AND gen = $3 AND b = $4 AND current",
            )
            .bind(epoch)
            .bind(grp)
            .bind(&head.gen[..])
            .bind(bits(*b))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(LISTS_LAND)
            .bind(grp)
            .bind(bits(c.0))
            .execute(&mut *tx)
            .await?;
        // A Regenesis seats only its volunteer: every exit it did not carry is over, as the
        // relay's memory has it (`Exits::keep`), and a row left would remove a seat seated
        // again later (dive 4 F1)
        if mv.retire_all {
            sqlx::query(
                "DELETE FROM voipc_gk_exits WHERE grp = $1 AND gen = $2 AND seat NOT IN
                 (SELECT seat FROM voipc_gk_seats WHERE grp = $1 AND gen = $2 AND next_commit = $3)",
            )
            .bind(grp)
            .bind(&head.gen[..])
            .bind(bits(c.0))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(SEATS_LAND)
        .bind(grp)
        .bind(bits(c.0))
        .execute(&mut *tx)
        .await?;
        for part in mv.removed.chunks(REMOVED_PER_STATEMENT) {
            let marks: Vec<String> = (0..part.len()).map(|i| format!("${}", i + 3)).collect();
            let q = format!(
                "DELETE FROM voipc_gk_seats WHERE grp = $1 AND gen = $2 AND seat IN ({})",
                marks.join(", ")
            );
            let mut del = sqlx::query(sqlx::AssertSqlSafe(q))
                .bind(grp)
                .bind(&head.gen[..]);
            for seat in part {
                del = del.bind(seat.as_slice());
            }
            del.execute(&mut *tx).await?;
        }
        sqlx::query("DELETE FROM voipc_gk_exits WHERE grp = $1 AND gen = $2 AND seq <= $3")
            .bind(grp)
            .bind(&head.gen[..])
            .bind(exits_upto)
            .execute(&mut *tx)
            .await?;
        sqlx::query(VIDS_LAND)
            .bind(grp)
            .bind(bits(c.0))
            .execute(&mut *tx)
            .await?;
        for (h, time) in &headers {
            sqlx::query(
                "INSERT INTO voipc_gk_headers (grp, d, gen, epoch, j, kind, time, body, sig, keep) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 ON CONFLICT (grp, d) DO UPDATE SET keep = excluded.keep",
            )
            .bind(grp)
            .bind(&h.d[..])
            .bind(&h.gen[..])
            .bind(i64::from(h.epoch))
            .bind(i64::from(h.j))
            .bind(kind_code(h.kind))
            .bind(*time)
            .bind(h.body.as_slice())
            .bind(h.sig.as_slice())
            .bind(i64::from(h.keep))
            .execute(&mut *tx)
            .await?;
        }
        for (d, keep) in mv.keep {
            sqlx::query("UPDATE voipc_gk_headers SET keep = $1 WHERE grp = $2 AND d = $3")
                .bind(i64::from(*keep))
                .bind(grp)
                .bind(&d[..])
                .execute(&mut *tx)
                .await?;
        }
        for (n, time) in &names {
            sqlx::query(
                "INSERT INTO voipc_gk_names (grp, gen, epoch, j, kind, time, names_hash, list) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (grp, gen, epoch, j, kind) DO UPDATE SET time = excluded.time, names_hash = excluded.names_hash,
                 list = excluded.list",
            )
            .bind(grp)
            .bind(&n.gen[..])
            .bind(i64::from(n.epoch))
            .bind(i64::from(n.j))
            .bind(i16::from(n.kind))
            .bind(*time)
            .bind(&n.names_hash[..])
            .bind(n.list.as_slice())
            .execute(&mut *tx)
            .await?;
        }
        // An entry the set takes in starts with no removal marked: a row left from its last
        // time in the set (its drop not yet written) keeps the rest for `put_holders`
        for (h, missed, pair, last_online) in &holders {
            sqlx::query(
                "INSERT INTO voipc_gk_holders (grp, kx, m, device, rank, last_online, missed, pair) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (grp, kx) DO UPDATE SET forced = FALSE",
            )
            .bind(grp)
            .bind(&h.kx[..])
            .bind(&h.m[..])
            .bind(h.device.as_deref())
            .bind(i16::from(h.rank))
            .bind(*last_online)
            .bind(missed.as_slice())
            .bind(pair.as_deref())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Moved::Done
    });
    Ok(moved)
}

/// Takes the material of every pending commit of `grp` but `except` (the one being stored, if
/// any), in batches, then its pending row: at actor start, every pending commit is an orphan.
/// The orphans swept.
pub async fn sweep_orphans(store: &Store, grp: &str, except: Option<CommitId>) -> Result<usize> {
    let pending: Vec<i64> = db!(store, pool => {
        sqlx::query_scalar("SELECT commit_id FROM voipc_gk_pending WHERE grp = $1")
            .bind(grp)
            .fetch_all(pool)
            .await?
    });
    let mut swept = 0;
    for c in pending {
        if except.is_some_and(|e| bits(e.0) == c) {
            continue;
        }
        // A version's rows go with its list, so before the lists. A list a rebase took over is
        // the rebase's: rows this one left in it are never read, and go at the rebase's
        // `put_rows` or with its sweep
        in_batches!(
            store,
            // From the commit's lists to their rows (CROSS JOIN keeps that order in SQLite)
            "DELETE FROM voipc_gk_rows WHERE (grp, gen, b, v, seat) IN
             (SELECT r.grp, r.gen, r.b, r.v, r.seat FROM voipc_gk_lists l CROSS JOIN voipc_gk_rows r
              WHERE l.grp = $1 AND l.commit_id = $2
              AND r.grp = l.grp AND r.gen = l.gen AND r.b = l.b AND r.v = l.v LIMIT $3)",
            grp,
            c
        );
        in_batches!(
            store,
            "DELETE FROM voipc_gk_lists WHERE (grp, gen, b, v) IN
             (SELECT grp, gen, b, v FROM voipc_gk_lists WHERE grp = $1 AND commit_id = $2 LIMIT $3)",
            grp,
            c
        );
        in_batches!(
            store,
            "DELETE FROM voipc_gk_welcomes WHERE (grp, gen, seat, kind, s) IN
             (SELECT grp, gen, seat, kind, s FROM voipc_gk_welcomes WHERE grp = $1 AND commit_id = $2 LIMIT $3)",
            grp,
            c
        );
        in_batches!(
            store,
            "DELETE FROM voipc_gk_seals WHERE (grp, gen, epoch, b, v) IN
             (SELECT grp, gen, epoch, b, v FROM voipc_gk_seals WHERE grp = $1 AND commit_id = $2 LIMIT $3)",
            grp,
            c
        );
        in_batches!(
            store,
            "DELETE FROM voipc_gk_vids WHERE (grp, gen, v) IN
             (SELECT grp, gen, v FROM voipc_gk_vids WHERE grp = $1 AND commit_id = $2 LIMIT $3)",
            grp,
            c
        );
        in_batches!(
            store,
            "DELETE FROM voipc_gk_seats WHERE (grp, gen, seat) IN
             (SELECT grp, gen, seat FROM voipc_gk_seats WHERE grp = $1 AND next_commit = $2 AND b IS NULL LIMIT $3)",
            grp,
            c
        );
        write_tx!(store, tx => {
            for q in [
                "UPDATE voipc_gk_seats SET next_b = NULL, next_commit = NULL WHERE (grp, gen, seat) IN
                 (SELECT grp, gen, seat FROM voipc_gk_seats WHERE grp = $1 AND next_commit = $2)",
                "DELETE FROM voipc_gk_keyring WHERE (grp, gen, epoch, j) IN
                 (SELECT grp, gen, epoch, j FROM voipc_gk_keyring WHERE grp = $1 AND commit_id = $2)",
                "DELETE FROM voipc_gk_krk WHERE (grp, gen, epoch, holder) IN
                 (SELECT grp, gen, epoch, holder FROM voipc_gk_krk WHERE grp = $1 AND commit_id = $2)",
                "DELETE FROM voipc_gk_pending WHERE grp = $1 AND commit_id = $2",
            ] {
                sqlx::query(q).bind(grp).bind(c).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
        swept += 1;
    }
    Ok(swept)
}

// --- reads (none returns a pending commit's material) ---

type HeaderTuple = (Vec<u8>, Vec<u8>, i64, i64, i16, i64, Vec<u8>, Vec<u8>, i64);

fn header_of(t: HeaderTuple) -> Result<Header> {
    let (d, gen, epoch, j, kind, time, body, sig, keep) = t;
    Ok(Header {
        d: fixed(d, "header d")?,
        gen: fixed(gen, "gen")?,
        epoch: u32_of(epoch, "epoch")?,
        j: u32_of(j, "j")?,
        kind: kind_of(kind)?,
        time: u64_of(time, "time")?,
        body,
        sig,
        keep: u32_of(keep, "keep")?,
    })
}

pub async fn header(store: &Store, grp: &str, d: &Digest) -> Result<Option<Header>> {
    let row: Option<HeaderTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT d, gen, epoch, j, kind, time, body, sig, keep FROM voipc_gk_headers WHERE grp = $1 AND d = $2",
        )
        .bind(grp)
        .bind(&d[..])
        .fetch_optional(pool)
        .await?
    });
    row.map(header_of).transpose()
}

/// Every header kept of a generation, by `(epoch, j)`.
pub async fn headers(store: &Store, grp: &str, gen: &Gen) -> Result<Vec<Header>> {
    let rows: Vec<HeaderTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT d, gen, epoch, j, kind, time, body, sig, keep FROM voipc_gk_headers WHERE grp = $1 AND gen = $2",
        )
        .bind(grp)
        .bind(&gen[..])
        .fetch_all(pool)
        .await?
    });
    let mut out = rows
        .into_iter()
        .map(header_of)
        .collect::<Result<Vec<_>>>()?;
    out.sort_by_key(|h| (h.epoch, h.j));
    Ok(out)
}

/// An epoch's opening header, if kept.
pub async fn opening(store: &Store, grp: &str, gen: &Gen, epoch: u32) -> Result<Option<Header>> {
    let row: Option<HeaderTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT d, gen, epoch, j, kind, time, body, sig, keep FROM voipc_gk_headers WHERE (grp, d) IN
             (SELECT grp, d FROM voipc_gk_headers WHERE grp = $1 AND gen = $2 AND epoch = $3 AND j = 0)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .fetch_optional(pool)
        .await?
    });
    row.map(header_of).transpose()
}

/// The last header kept of an epoch: its last Join, or its opening when none followed (a
/// past epoch's last Join holds every version sealed at that epoch, C4).
pub async fn epoch_last(store: &Store, grp: &str, gen: &Gen, epoch: u32) -> Result<Option<Header>> {
    let row: Option<HeaderTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT d, gen, epoch, j, kind, time, body, sig, keep FROM voipc_gk_headers
             WHERE grp = $1 AND gen = $2 AND epoch = $3 ORDER BY j DESC LIMIT 1",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .fetch_optional(pool)
        .await?
    });
    row.map(header_of).transpose()
}

#[cfg(any(test, feature = "test-support"))]
pub async fn set_keep(store: &Store, grp: &str, d: &Digest, keep: u32) -> Result<bool> {
    Ok(db!(store, pool => {
        sqlx::query("UPDATE voipc_gk_headers SET keep = $1 WHERE grp = $2 AND d = $3")
            .bind(i64::from(keep))
            .bind(grp)
            .bind(&d[..])
            .execute(pool)
            .await?
            .rows_affected()
            == 1
    }))
}

/// Headers with no reason left to stay; the count taken.
#[cfg(any(test, feature = "test-support"))]
pub async fn sweep_headers(store: &Store, grp: &str) -> Result<u64> {
    Ok(in_batches!(
        store,
        "DELETE FROM voipc_gk_headers WHERE (grp, d) IN
         (SELECT grp, d FROM voipc_gk_headers WHERE grp = $1 AND keep = 0 LIMIT $2)",
        grp
    ))
}

type SeatTuple = (Vec<u8>, Vec<u8>, i64, i16, i64, i64, Option<Vec<u8>>);

fn seat_of(t: SeatTuple) -> Result<Seat> {
    let (seat, dh, b, pool, seed, last_use, account) = t;
    Ok(Seat {
        seat: fixed(seat, "seat")?,
        dh: fixed(dh, "dh")?,
        b: unbits(b),
        pool: pool_of(pool)?,
        seed: u32_of(seed, "seed")?,
        last_use: u64_of(last_use, "last_use")?,
        account: account.map(|a| fixed(a, "account")).transpose()?,
    })
}

/// The generation's seated seats: in a bucket with a current version (a pending commit's seats
/// and moves not yet).
pub async fn seats(store: &Store, grp: &str, gen: &Gen) -> Result<Vec<Seat>> {
    let rows: Vec<SeatTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT seat, dh, b, pool, seed, last_use, account FROM voipc_gk_seats s
             WHERE grp = $1 AND gen = $2 AND b IS NOT NULL AND EXISTS (SELECT 1 FROM voipc_gk_lists l
               WHERE l.grp = s.grp AND l.gen = s.gen AND l.b = s.b AND l.current)",
        )
        .bind(grp)
        .bind(&gen[..])
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(seat_of).collect()
}

#[cfg(any(test, feature = "test-support"))]
pub async fn seat(store: &Store, grp: &str, gen: &Gen, seat: &SeatRec) -> Result<Option<Seat>> {
    let row: Option<SeatTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT seat, dh, b, pool, seed, last_use, account FROM voipc_gk_seats s
             WHERE grp = $1 AND gen = $2 AND seat = $3 AND b IS NOT NULL AND EXISTS (SELECT 1 FROM voipc_gk_lists l
               WHERE l.grp = s.grp AND l.gen = s.gen AND l.b = s.b AND l.current)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(&seat[..])
        .fetch_optional(pool)
        .await?
    });
    row.map(seat_of).transpose()
}

type AccountSeatTuple = (
    String,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    i64,
    i16,
    i64,
    i64,
    Option<Vec<u8>>,
);

/// An account's seated seats in every stored group (the head's generation of each): where its
/// deletion, a ban or a seat-key rotation makes exits, with its groups' actors stopped or not.
pub async fn seats_of_account(
    store: &Store,
    account: &[u8; 16],
) -> Result<Vec<(String, Gen, Seat)>> {
    let rows: Vec<AccountSeatTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT grp, gen, seat, dh, b, pool, seed, last_use, account FROM voipc_gk_seats s
             WHERE account = $1 AND b IS NOT NULL AND EXISTS (SELECT 1 FROM voipc_gk_lists l
               WHERE l.grp = s.grp AND l.gen = s.gen AND l.b = s.b AND l.current)",
        )
        .bind(&account[..])
        .fetch_all(pool)
        .await?
    });
    rows.into_iter()
        .map(|(grp, gen, seat, dh, b, pool, seed, last_use, account)| {
            let s = seat_of((seat, dh, b, pool, seed, last_use, account))?;
            Ok((grp, fixed(gen, "gen")?, s))
        })
        .collect()
}

/// The accounts seated in stored group `grp` now: by a seat in its log or by a live follow
/// alone, which no `voipc_members` row names (plan 2d: a gate or a new password takes both).
pub async fn seated_accounts(store: &Store, grp: &str) -> Result<Vec<[u8; 16]>> {
    let rows: Vec<Vec<u8>> = db!(store, pool => {
        sqlx::query_scalar(
            "SELECT DISTINCT account FROM voipc_gk_seats s
             WHERE grp = $1 AND account IS NOT NULL AND b IS NOT NULL AND EXISTS (SELECT 1 FROM voipc_gk_lists l
               WHERE l.grp = s.grp AND l.gen = s.gen AND l.b = s.b AND l.current)",
        )
        .bind(grp)
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(|a| fixed(a, "account")).collect()
}

/// How many seats an account holds in any stored group, of any generation.
pub async fn seats_of(store: &Store, account: &[u8; 16]) -> Result<i64> {
    Ok(db!(store, pool => {
        sqlx::query_scalar("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gk_seats WHERE account = $1")
            .bind(&account[..])
            .fetch_one(pool)
            .await?
    }))
}

/// A seat's last use, written by the caller at most once a day per seat.
pub async fn touch_seats(
    store: &Store,
    grp: &str,
    gen: &Gen,
    seats: &[SeatRec],
    at: u64,
) -> Result<()> {
    let at = count(at, "last_use")?;
    for batch in seats.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            for s in batch {
                sqlx::query("UPDATE voipc_gk_seats SET last_use = $1 WHERE grp = $2 AND gen = $3 AND seat = $4")
                    .bind(at)
                    .bind(grp)
                    .bind(&gen[..])
                    .bind(&s[..])
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

type ListTuple = (
    i64,
    i64,
    i16,
    Option<i64>,
    i64,
    i64,
    Option<i64>,
    Vec<u8>,
    Vec<u8>,
    bool,
);

fn list_of(t: ListTuple) -> Result<List> {
    let (b, v, pool, via, base_v, made, until, seats, digest, current) = t;
    Ok(List {
        b: unbits(b),
        v: unbits(v),
        pool: pool_of(pool)?,
        via: via.map(unbits),
        base_v: unbits(base_v),
        epoch_made: u32_of(made, "epoch_made")?,
        epoch_until: until.map(|u| u32_of(u, "epoch_until")).transpose()?,
        seats: records_of(&seats)?,
        digest: fixed(digest, "digest")?,
        current,
    })
}

/// The head's lists: one per bucket.
pub async fn current_lists(store: &Store, grp: &str, gen: &Gen) -> Result<Vec<List>> {
    let rows: Vec<ListTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT b, v, pool, via, base_v, epoch_made, epoch_until, seats, digest, current FROM voipc_gk_lists
             WHERE (grp, gen, b, v) IN (SELECT grp, gen, b, v FROM voipc_gk_lists WHERE grp = $1 AND gen = $2 AND current = TRUE)",
        )
        .bind(grp)
        .bind(&gen[..])
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(list_of).collect()
}

pub async fn list(store: &Store, grp: &str, gen: &Gen, b: u64, v: u64) -> Result<Option<List>> {
    let row: Option<ListTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT b, v, pool, via, base_v, epoch_made, epoch_until, seats, digest, current FROM voipc_gk_lists l
             WHERE grp = $1 AND gen = $2 AND b = $3 AND v = $4
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = l.grp AND p.commit_id = l.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(bits(b))
        .bind(bits(v))
        .fetch_optional(pool)
        .await?
    });
    row.map(list_of).transpose()
}

/// `lists_at`: the current lists (`voipc_gk_lists_current`), then those that ended after the
/// epoch (`voipc_gk_lists_until`), each found by key in its index first, never every list the
/// generation kept. A pending list is neither current nor ended.
#[cfg(any(test, feature = "test-support"))]
pub const LISTS_AT: &str =
    "SELECT b, v, pool, via, base_v, epoch_made, epoch_until, seats, digest, current
     FROM voipc_gk_lists WHERE (grp, gen, b, v) IN
       (SELECT grp, gen, b, v FROM voipc_gk_lists WHERE grp = $1 AND gen = $2 AND current = TRUE)
     AND epoch_made <= $3
     UNION ALL
     SELECT b, v, pool, via, base_v, epoch_made, epoch_until, seats, digest, current
     FROM voipc_gk_lists WHERE (grp, gen, b, v) IN
       (SELECT grp, gen, b, v FROM voipc_gk_lists WHERE grp = $1 AND gen = $2
        AND epoch_until IS NOT NULL AND epoch_until > $3 AND epoch_made <= $3)";

/// The lists that were current at some point of `epoch`.
#[cfg(any(test, feature = "test-support"))]
pub async fn lists_at(store: &Store, grp: &str, gen: &Gen, epoch: u32) -> Result<Vec<List>> {
    let rows: Vec<ListTuple> = db!(store, pool => {
        sqlx::query_as(LISTS_AT)
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(list_of).collect()
}

type WelcomeTuple = (
    Vec<u8>,
    i16,
    i64,
    Option<i64>,
    Option<i64>,
    Vec<u8>,
    Vec<u8>,
    i64,
);

fn welcome_row(t: WelcomeTuple) -> Result<Welcome> {
    let (seat, kind, s, b, v, maker, bytes, made) = t;
    Ok(Welcome {
        seat: fixed(seat, "seat")?,
        kind: welcome_of(kind)?,
        s: u32_of(s, "s")?,
        version: b.zip(v).map(|(b, v)| (unbits(b), unbits(v))),
        maker: fixed(maker, "maker")?,
        bytes,
        made: u64_of(made, "made")?,
    })
}

pub async fn welcome(
    store: &Store,
    grp: &str,
    gen: &Gen,
    seat: &SeatRec,
    kind: WelcomeKind,
    s: u32,
) -> Result<Option<Welcome>> {
    let row: Option<WelcomeTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT seat, kind, s, b, v, maker, bytes, made FROM voipc_gk_welcomes w
             WHERE grp = $1 AND gen = $2 AND seat = $3 AND kind = $4 AND s = $5
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = w.grp AND p.commit_id = w.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(&seat[..])
        .bind(welcome_code(kind))
        .bind(i64::from(s))
        .fetch_optional(pool)
        .await?
    });
    row.map(welcome_row).transpose()
}

/// Every welcome waiting for a seat.
pub async fn welcomes_of(
    store: &Store,
    grp: &str,
    gen: &Gen,
    seat: &SeatRec,
) -> Result<Vec<Welcome>> {
    let rows: Vec<WelcomeTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT seat, kind, s, b, v, maker, bytes, made FROM voipc_gk_welcomes w
             WHERE grp = $1 AND gen = $2 AND seat = $3
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = w.grp AND p.commit_id = w.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(&seat[..])
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(welcome_row).collect()
}

type RowTuple = (i64, i64, Vec<u8>, i64, Vec<u8>, Vec<u8>, i64);

/// A row is read only when the commit that wrote it owns its version's list and is no longer
/// pending: a stale attempt's row in a version its rebase took over is never read.
const ROWS_READ_BY_VERSION: &str = "SELECT r.b, r.v, r.seat, r.s, r.maker, r.bytes, r.epoch_made
     FROM voipc_gk_rows r JOIN voipc_gk_lists l
       ON l.grp = r.grp AND l.gen = r.gen AND l.b = r.b AND l.v = r.v AND l.commit_id = r.commit_id
     WHERE r.grp = $1 AND r.gen = $2 AND r.b = $3 AND r.v = $4 AND r.seat = $5
     AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = r.grp AND p.commit_id = r.commit_id)";
pub const ROWS_READ_BY_SEAT: &str = "SELECT r.b, r.v, r.seat, r.s, r.maker, r.bytes, r.epoch_made
     FROM voipc_gk_rows r JOIN voipc_gk_lists l
       ON l.grp = r.grp AND l.gen = r.gen AND l.b = r.b AND l.v = r.v AND l.commit_id = r.commit_id
     WHERE (r.grp, r.gen, r.b, r.v, r.seat) IN
       (SELECT grp, gen, b, v, seat FROM voipc_gk_rows WHERE grp = $1 AND gen = $2 AND seat = $3)
     AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = r.grp AND p.commit_id = r.commit_id)";

fn bucket_row(t: RowTuple) -> Result<BucketRow> {
    let (b, v, seat, s, maker, bytes, made) = t;
    Ok(BucketRow {
        b: unbits(b),
        v: unbits(v),
        seat: fixed(seat, "seat")?,
        s: u32_of(s, "s")?,
        maker: fixed(maker, "maker")?,
        bytes,
        epoch_made: u32_of(made, "epoch_made")?,
    })
}

pub async fn row(
    store: &Store,
    grp: &str,
    gen: &Gen,
    b: u64,
    v: u64,
    seat: &SeatRec,
) -> Result<Option<BucketRow>> {
    let row: Option<RowTuple> = db!(store, pool => {
        sqlx::query_as(ROWS_READ_BY_VERSION)
        .bind(grp)
        .bind(&gen[..])
        .bind(bits(b))
        .bind(bits(v))
        .bind(&seat[..])
        .fetch_optional(pool)
        .await?
    });
    row.map(bucket_row).transpose()
}

/// Every row to a seat in a generation: its versions, for `at` and rotation.
pub async fn rows_of_seat(
    store: &Store,
    grp: &str,
    gen: &Gen,
    seat: &SeatRec,
) -> Result<Vec<BucketRow>> {
    let rows: Vec<RowTuple> = db!(store, pool => {
        sqlx::query_as(ROWS_READ_BY_SEAT)
        .bind(grp)
        .bind(&gen[..])
        .bind(&seat[..])
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(bucket_row).collect()
}

type SealTuple = (i64, i64, i64, Vec<u8>);

fn seal_of(t: SealTuple) -> Result<Seal> {
    Ok(Seal {
        epoch: u32_of(t.0, "epoch")?,
        b: unbits(t.1),
        v: unbits(t.2),
        bytes: t.3,
    })
}

/// An epoch's seals, one per version.
pub async fn seals(store: &Store, grp: &str, gen: &Gen, epoch: u32) -> Result<Vec<Seal>> {
    let rows: Vec<SealTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT epoch, b, v, bytes FROM voipc_gk_seals s WHERE grp = $1 AND gen = $2 AND epoch = $3
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = s.grp AND p.commit_id = s.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(seal_of).collect()
}

pub async fn seal(
    store: &Store,
    grp: &str,
    gen: &Gen,
    epoch: u32,
    b: u64,
    v: u64,
) -> Result<Option<Seal>> {
    let row: Option<SealTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT epoch, b, v, bytes FROM voipc_gk_seals s WHERE grp = $1 AND gen = $2 AND epoch = $3 AND b = $4 AND v = $5
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = s.grp AND p.commit_id = s.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .bind(bits(b))
        .bind(bits(v))
        .fetch_optional(pool)
        .await?
    });
    row.map(seal_of).transpose()
}

/// An epoch's keyring pieces in stream order: the base, then each Join's delta.
pub async fn keyring(store: &Store, grp: &str, gen: &Gen, epoch: u32) -> Result<Vec<KeyringPiece>> {
    let rows: Vec<(i64, i64, Vec<u8>)> = db!(store, pool => {
        sqlx::query_as(
            "SELECT epoch, j, bytes FROM voipc_gk_keyring k WHERE grp = $1 AND gen = $2 AND epoch = $3
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = k.grp AND p.commit_id = k.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .fetch_all(pool)
        .await?
    });
    let mut out = rows
        .into_iter()
        .map(|(e, j, bytes)| {
            Ok(KeyringPiece {
                epoch: u32_of(e, "epoch")?,
                j: u32_of(j, "j")?,
                bytes,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    out.sort_by_key(|p| p.j);
    Ok(out)
}

type KrkTuple = (i64, Vec<u8>, Vec<u8>, Vec<u8>);

fn krk_of(t: KrkTuple) -> Result<Krk> {
    Ok(Krk {
        epoch: u32_of(t.0, "epoch")?,
        holder: fixed(t.1, "holder")?,
        maker: fixed(t.2, "maker")?,
        bytes: t.3,
    })
}

pub async fn krk(
    store: &Store,
    grp: &str,
    gen: &Gen,
    epoch: u32,
    holder: &[u8; 32],
) -> Result<Option<Krk>> {
    let row: Option<KrkTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT epoch, holder, maker, bytes FROM voipc_gk_krk k WHERE grp = $1 AND gen = $2 AND epoch = $3 AND holder = $4
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = k.grp AND p.commit_id = k.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .bind(&holder[..])
        .fetch_optional(pool)
        .await?
    });
    row.map(krk_of).transpose()
}

#[cfg(any(test, feature = "test-support"))]
pub async fn krks(store: &Store, grp: &str, gen: &Gen, epoch: u32) -> Result<Vec<Krk>> {
    let rows: Vec<KrkTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT epoch, holder, maker, bytes FROM voipc_gk_krk k WHERE grp = $1 AND gen = $2 AND epoch = $3
             AND NOT EXISTS (SELECT 1 FROM voipc_gk_pending p WHERE p.grp = k.grp AND p.commit_id = k.commit_id)",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(epoch))
        .fetch_all(pool)
        .await?
    });
    rows.into_iter().map(krk_of).collect()
}

// --- exits ---

/// Exits entering a batch, before `EpochExit` goes out; `exits_next` follows them.
pub async fn add_exits(store: &Store, grp: &str, exits: &[Exit]) -> Result<()> {
    let Some(top) = exits.iter().map(|e| e.seq).max() else {
        return Ok(());
    };
    let next = count(top.saturating_add(1), "exit seq")?;
    for batch in exits.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            for e in batch {
                sqlx::query(
                    "INSERT INTO voipc_gk_exits (grp, seq, gen, seat, cause, at) VALUES ($1, $2, $3, $4, $5, $6)
                     ON CONFLICT (grp, seq) DO NOTHING",
                )
                .bind(grp)
                .bind(count(e.seq, "exit seq")?)
                .bind(&e.gen[..])
                .bind(&e.seat[..])
                .bind(i16::from(e.cause))
                .bind(count(e.at, "exit time")?)
                .execute(&mut *tx)
                .await?;
            }
            let n = sqlx::query(
                "UPDATE voipc_gk_groups SET exits_next = CASE WHEN exits_next > $1 THEN exits_next ELSE $1 END WHERE grp = $2",
            )
            .bind(next)
            .bind(grp)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n == 0 {
                bail!("exits in {grp}, which has no head");
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

/// Exits that no longer stand (the seat came back before its batch closed).
#[cfg(any(test, feature = "test-support"))]
pub async fn drop_exits(store: &Store, grp: &str, seqs: &[u64]) -> Result<()> {
    for batch in seqs.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            for s in batch {
                sqlx::query("DELETE FROM voipc_gk_exits WHERE grp = $1 AND seq = $2")
                    .bind(grp)
                    .bind(count(*s, "exit seq")?)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

type ExitTuple = (i64, Vec<u8>, Vec<u8>, i16, i64);

/// The exits no head dealt with yet, by `seq`.
pub async fn exits(store: &Store, grp: &str) -> Result<Vec<Exit>> {
    let rows: Vec<ExitTuple> = db!(store, pool => {
        sqlx::query_as("SELECT seq, gen, seat, cause, at FROM voipc_gk_exits WHERE grp = $1")
            .bind(grp)
            .fetch_all(pool)
            .await?
    });
    let mut out = rows
        .into_iter()
        .map(|(seq, gen, seat, cause, at)| {
            Ok(Exit {
                seq: u64_of(seq, "seq")?,
                gen: fixed(gen, "gen")?,
                seat: fixed(seat, "seat")?,
                cause: u8_of(cause, "cause")?,
                at: u64_of(at, "at")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    out.sort_by_key(|e| e.seq);
    Ok(out)
}

// --- eager seats asked (0014) ---

/// An account's eager seat asked of a stored group: the record its keys made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EagerAsk {
    pub account: [u8; 16],
    pub seat: SeatRec,
}

/// Eager seats asked in `grp` (a log join, a seat-key rotation, a new start's page), each in
/// place of its account's earlier ask there, written before the group's actor is told: kept
/// until a Join seats it or the relay drops it, so an actor's next start asks it again
/// (dive 4 F7). An account named twice keeps its last ask: one statement may not upsert a row
/// twice on Postgres (review P1).
pub async fn put_eager(store: &Store, grp: &str, asks: &[EagerAsk], at: u64) -> Result<()> {
    let at = count(at, "ask time")?;
    let mut seen = std::collections::HashSet::new();
    let mut asks: Vec<&EagerAsk> = asks
        .iter()
        .rev()
        .filter(|a| seen.insert(a.account))
        .collect();
    asks.reverse();
    for batch in asks.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            for part in batch.chunks(PER_INSERT) {
                let mut q = sqlx::QueryBuilder::new("INSERT INTO voipc_gk_eager (grp, account, seat, at) ");
                q.push_values(part, |mut t, a| {
                    t.push_bind(grp)
                        .push_bind(&a.account[..])
                        .push_bind(&a.seat[..])
                        .push_bind(at);
                });
                q.push(" ON CONFLICT (grp, account) DO UPDATE SET seat = excluded.seat, at = excluded.at");
                q.build().persistent(false).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

/// Eager seats seated, refused or dropped: their asks go, each only while it still names that
/// seat (a later rotation's ask stays).
pub async fn drop_eager(store: &Store, grp: &str, asks: &[EagerAsk]) -> Result<()> {
    for batch in asks.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            for a in batch {
                sqlx::query("DELETE FROM voipc_gk_eager WHERE grp = $1 AND account = $2 AND seat = $3")
                    .bind(grp)
                    .bind(&a.account[..])
                    .bind(&a.seat[..])
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

/// Where the eager pages of `grp`'s new start in generation `gen` are, while some are still to
/// be asked (`eager_after`, 0014): `Some(None)` from the first account, `Some(Some(a))` after
/// account `a`. `None` once all were asked, or when the head is another generation's.
pub async fn eager_after(store: &Store, grp: &str, gen: &Gen) -> Result<Option<Option<[u8; 16]>>> {
    let row: Option<Option<Vec<u8>>> = db!(store, pool => {
        sqlx::query_scalar("SELECT eager_after FROM voipc_gk_groups WHERE grp = $1 AND gen = $2")
            .bind(grp)
            .bind(&gen[..])
            .fetch_optional(pool)
            .await?
    });
    Ok(row
        .flatten()
        .map(|a| <[u8; 16]>::try_from(a.as_slice()).ok()))
}

/// The eager pages of `grp`'s new start in generation `gen` asked up to account `upto`
/// (`None`: all of them). Only while some are still to be asked and the head is of that
/// generation: a task of an older start, or one behind another that finished, changes nothing.
pub async fn eager_upto(
    store: &Store,
    grp: &str,
    gen: &Gen,
    upto: Option<&[u8; 16]>,
) -> Result<()> {
    db!(store, pool => {
        sqlx::query(
            "UPDATE voipc_gk_groups SET eager_after = $3 WHERE grp = $1 AND gen = $2 AND eager_after IS NOT NULL",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(upto.map(|a| &a[..]))
        .execute(pool)
        .await?;
    });
    Ok(())
}

/// The eager seats asked in `grp`, by account.
#[cfg(any(test, feature = "test-support"))]
pub async fn eager_asks(store: &Store, grp: &str) -> Result<Vec<EagerAsk>> {
    let rows: Vec<(Vec<u8>, Vec<u8>)> = db!(store, pool => {
        sqlx::query_as("SELECT account, seat FROM voipc_gk_eager WHERE grp = $1 ORDER BY account")
            .bind(grp)
            .fetch_all(pool)
            .await?
    });
    rows.into_iter()
        .map(|(a, s)| {
            Ok(EagerAsk {
                account: fixed(a, "account")?,
                seat: fixed(s, "seat")?,
            })
        })
        .collect()
}

// --- exits asked (0014) ---

/// An exit of an account's seats asked of a stored group ahead of its actor (a log leave, a
/// gate, a new password, a kick or leave of the channel): why, and when it was asked (unix ms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitAsk {
    pub account: [u8; 16],
    pub cause: u8,
    pub at: u64,
}

/// The exits of `accounts`' seats in `grp` asked for `cause` at `at`, each in place of the
/// account's earlier ask there: written before the group's actor is told, kept until the exits
/// it enters are written (`settle_exit_asks`), so an actor's next start enters them (dive 4 F7).
/// An account named twice is asked once.
pub async fn put_exit_asks(
    store: &Store,
    grp: &str,
    accounts: &[[u8; 16]],
    cause: u8,
    at: u64,
) -> Result<()> {
    let at = count(at, "ask time")?;
    let mut seen = std::collections::HashSet::new();
    let accounts: Vec<&[u8; 16]> = accounts.iter().filter(|a| seen.insert(**a)).collect();
    for batch in accounts.chunks(STORE_BATCH) {
        write_tx!(store, tx => {
            for part in batch.chunks(PER_INSERT) {
                let mut q = sqlx::QueryBuilder::new("INSERT INTO voipc_gk_exit_asks (grp, account, cause, at) ");
                q.push_values(part, |mut t, a| {
                    t.push_bind(grp)
                        .push_bind(&a[..])
                        .push_bind(i16::from(cause))
                        .push_bind(at);
                });
                q.push(" ON CONFLICT (grp, account) DO UPDATE SET cause = excluded.cause, at = excluded.at");
                q.build().persistent(false).execute(&mut *tx).await?;
            }
            tx.commit().await?;
        });
    }
    Ok(())
}

/// Exit asks whose exits are written: each `(account, at)` goes while its row is no newer than
/// `at` (a later ask of the account stays for its own message). One statement per ask time and
/// `PER_DELETE` accounts: a new password's asks share one time, and 100k of them are 200
/// statements, not 100k round trips in the group's turn.
pub async fn settle_exit_asks(store: &Store, grp: &str, asks: &[([u8; 16], u64)]) -> Result<()> {
    const PER_DELETE: usize = 500;
    let mut by_at: std::collections::BTreeMap<u64, Vec<&[u8; 16]>> = Default::default();
    for (a, at) in asks {
        by_at.entry(*at).or_default().push(a);
    }
    for (at, accounts) in by_at {
        let at = count(at, "ask time")?;
        for part in accounts.chunks(PER_DELETE) {
            db!(store, pool => {
                let mut q = sqlx::QueryBuilder::new("DELETE FROM voipc_gk_exit_asks WHERE grp = ");
                q.push_bind(grp);
                q.push(" AND at <= ");
                q.push_bind(at);
                q.push(" AND account IN (");
                let mut each = q.separated(", ");
                for a in part {
                    each.push_bind(&a[..]);
                }
                each.push_unseparated(")");
                q.build().persistent(false).execute(pool).await?;
            });
        }
    }
    Ok(())
}

/// Every exit ask of `grp` made at `before` (unix ms) or earlier goes: an actor's start that
/// finds no head to exit seats from (a new generation seats whom it seats anew).
pub async fn drop_exit_asks(store: &Store, grp: &str, before: u64) -> Result<()> {
    db!(store, pool => {
        sqlx::query("DELETE FROM voipc_gk_exit_asks WHERE grp = $1 AND at <= $2")
            .bind(grp)
            .bind(count(before, "ask time")?)
            .execute(pool)
            .await?;
    });
    Ok(())
}

type ExitAskTuple = (Vec<u8>, i16, i64);

/// A page of `grp`'s exit asks after account `after`, by account.
pub async fn exit_asks_page(
    store: &Store,
    grp: &str,
    after: Option<&[u8; 16]>,
    limit: u32,
) -> Result<Vec<ExitAsk>> {
    let rows: Vec<ExitAskTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT account, cause, at FROM voipc_gk_exit_asks WHERE grp = $1 AND account > $2
             ORDER BY account LIMIT $3",
        )
        .bind(grp)
        .bind(after.map_or(&[][..], |a| &a[..]))
        .bind(i64::from(limit))
        .fetch_all(pool)
        .await?
    });
    rows.into_iter()
        .map(|(a, cause, at)| {
            Ok(ExitAsk {
                account: fixed(a, "account")?,
                cause: u8_of(cause, "cause")?,
                at: u64_of(at, "at")?,
            })
        })
        .collect()
}

/// The exit asks of `grp`, by account.
#[cfg(any(test, feature = "test-support"))]
pub async fn exit_asks(store: &Store, grp: &str) -> Result<Vec<ExitAsk>> {
    exit_asks_page(store, grp, None, u32::MAX >> 1).await
}

// --- a channel moved back (0014) ---

/// `grp`'s channel moved back to it: a new generation is asked while the head is of the one it
/// holds now (`moved_back`), here and at the actor's next start. No row, no head: a Genesis
/// comes anyway.
pub async fn set_moved_back(store: &Store, grp: &str) -> Result<()> {
    db!(store, pool => {
        sqlx::query("UPDATE voipc_gk_groups SET moved_back = gen WHERE grp = $1")
            .bind(grp)
            .execute(pool)
            .await?;
    });
    Ok(())
}

/// Whether `grp`'s channel moved back onto generation `gen` and no new one is stored since.
pub async fn moved_back(store: &Store, grp: &str, gen: &Gen) -> Result<bool> {
    let hit: Option<i64> = db!(store, pool => {
        sqlx::query_scalar(
            "SELECT CAST(1 AS BIGINT) FROM voipc_gk_groups WHERE grp = $1 AND gen = $2 AND moved_back = gen",
        )
        .bind(grp)
        .bind(&gen[..])
        .fetch_optional(pool)
        .await?
    });
    Ok(hit.is_some())
}

// --- keyholders ---

type HolderTuple = (
    Vec<u8>,
    Vec<u8>,
    Option<Vec<u8>>,
    i16,
    i64,
    Vec<u8>,
    Option<Vec<u8>>,
);
type GrpHolderTuple = (
    String,
    Vec<u8>,
    Vec<u8>,
    Option<Vec<u8>>,
    i16,
    i64,
    Vec<u8>,
    Option<Vec<u8>>,
);
fn holder_of(t: HolderTuple) -> Result<Holder> {
    let (kx, m, device, rank, last_online, missed, pair) = t;
    Ok(Holder {
        kx: fixed(kx, "kx")?,
        m: fixed(m, "m")?,
        device,
        rank: u8_of(rank, "rank")?,
        last_online: u64_of(last_online, "last_online")?,
        missed: postcard_of(&missed, "missed")?,
        pair: pair.map(|p| postcard_of(&p, "pair")).transpose()?,
    })
}

/// A keyholder entry, written whole.
#[cfg(any(test, feature = "test-support"))]
pub async fn put_holder(store: &Store, grp: &str, h: &Holder) -> Result<()> {
    let missed = postcard::to_allocvec(&h.missed)?;
    let pair = h.pair.as_ref().map(postcard::to_allocvec).transpose()?;
    let last_online = count(h.last_online, "last_online")?;
    db!(store, pool => {
        sqlx::query(
            "INSERT INTO voipc_gk_holders (grp, kx, m, device, rank, last_online, missed, pair) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (grp, kx) DO UPDATE SET m = excluded.m, device = excluded.device, rank = excluded.rank,
             last_online = excluded.last_online, missed = excluded.missed, pair = excluded.pair",
        )
        .bind(grp)
        .bind(&h.kx[..])
        .bind(&h.m[..])
        .bind(h.device.as_deref())
        .bind(i16::from(h.rank))
        .bind(last_online)
        .bind(missed.as_slice())
        .bind(pair.as_deref())
        .execute(pool)
        .await?;
    });
    Ok(())
}

/// When it was last online and what it missed, on its own.
#[cfg(any(test, feature = "test-support"))]
pub async fn set_holder_seen(
    store: &Store,
    grp: &str,
    kx: &[u8; 32],
    last_online: u64,
    missed: &Misses,
) -> Result<bool> {
    let missed = postcard::to_allocvec(missed)?;
    let last_online = count(last_online, "last_online")?;
    Ok(db!(store, pool => {
        sqlx::query("UPDATE voipc_gk_holders SET last_online = $1, missed = $2 WHERE grp = $3 AND kx = $4")
            .bind(last_online)
            .bind(missed.as_slice())
            .bind(grp)
            .bind(&kx[..])
            .execute(pool)
            .await?
            .rows_affected()
            == 1
    }))
}

pub async fn drop_holder(store: &Store, grp: &str, kx: &[u8; 32]) -> Result<bool> {
    Ok(db!(store, pool => {
        sqlx::query("DELETE FROM voipc_gk_holders WHERE grp = $1 AND kx = $2")
            .bind(grp)
            .bind(&kx[..])
            .execute(pool)
            .await?
            .rows_affected()
            == 1
    }))
}

pub async fn holders(store: &Store, grp: &str) -> Result<Vec<Holder>> {
    let rows: Vec<HolderTuple> = db!(store, pool => {
        sqlx::query_as("SELECT kx, m, device, rank, last_online, missed, pair FROM voipc_gk_holders WHERE grp = $1")
            .bind(grp)
            .fetch_all(pool)
            .await?
    });
    rows.into_iter().map(holder_of).collect()
}

/// A member's keyholder entries in every group, or only one device's: a rotation's
/// `KeyholdReplace`, a device removed from its account.
pub async fn holders_of(
    store: &Store,
    m: &MemberRec,
    device: Option<&[u8]>,
) -> Result<Vec<(String, Holder)>> {
    let rows: Vec<GrpHolderTuple> = db!(store, pool => {
        match device {
            Some(d) => sqlx::query_as(
                "SELECT grp, kx, m, device, rank, last_online, missed, pair FROM voipc_gk_holders WHERE m = $1 AND device = $2",
            )
            .bind(&m[..])
            .bind(d)
            .fetch_all(pool)
            .await?,
            None => sqlx::query_as(
                "SELECT grp, kx, m, device, rank, last_online, missed, pair FROM voipc_gk_holders WHERE m = $1",
            )
            .bind(&m[..])
            .fetch_all(pool)
            .await?,
        }
    });
    rows.into_iter()
        .map(|(grp, kx, m, device, rank, last_online, missed, pair)| {
            Ok((
                grp,
                holder_of((kx, m, device, rank, last_online, missed, pair))?,
            ))
        })
        .collect()
}

/// The keyholder entries member `m` made on `device`, in every group: their removal proposed
/// outright (`forced`) before the groups' actors are told (a device removed from its account),
/// so a stop before an actor takes it still proposes it at its next start (dive 4 F6). No
/// actor writes it back (`put_holders` keeps a mark; an entry the set takes in again starts
/// without one, `move_head`). How many.
pub async fn force_device_holders(store: &Store, m: &MemberRec, device: &[u8]) -> Result<u64> {
    Ok(db!(store, pool => {
        sqlx::query("UPDATE voipc_gk_holders SET forced = TRUE WHERE m = $1 AND device = $2")
            .bind(&m[..])
            .bind(device)
            .execute(pool)
            .await?
            .rows_affected()
    }))
}

// --- names (gated groups) ---

type NamesTuple = (i64, i64, i16, i64, Vec<u8>, Vec<u8>);

/// Names from `from` to `to` (each `(epoch, j)`, both in), in order.
pub async fn names(
    store: &Store,
    grp: &str,
    gen: &Gen,
    from: (u32, u32),
    to: (u32, u32),
) -> Result<Vec<Names>> {
    let rows: Vec<NamesTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT epoch, j, kind, time, names_hash, list FROM voipc_gk_names
             WHERE grp = $1 AND gen = $2 AND epoch >= $3 AND epoch <= $4",
        )
        .bind(grp)
        .bind(&gen[..])
        .bind(i64::from(from.0))
        .bind(i64::from(to.0))
        .fetch_all(pool)
        .await?
    });
    let mut out = Vec::new();
    for (epoch, j, kind, time, hash, list) in rows {
        let n = Names {
            gen: *gen,
            epoch: u32_of(epoch, "epoch")?,
            j: u32_of(j, "j")?,
            kind: u8_of(kind, "kind")?,
            time: u64_of(time, "time")?,
            names_hash: fixed(hash, "names_hash")?,
            list,
        };
        if (n.epoch, n.j) >= from && (n.epoch, n.j) <= to {
            out.push(n);
        }
    }
    out.sort_by_key(|n| (n.epoch, n.j, n.kind));
    Ok(out)
}

/// Names outside a head move: the step before the oldest kept, written before `sweep_names`.
pub async fn put_names(store: &Store, grp: &str, names: &[Names]) -> Result<()> {
    write_tx!(store, tx => {
        for n in names {
            sqlx::query(
                "INSERT INTO voipc_gk_names (grp, gen, epoch, j, kind, time, names_hash, list) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (grp, gen, epoch, j, kind) DO UPDATE SET time = excluded.time, names_hash = excluded.names_hash,
                 list = excluded.list",
            )
            .bind(grp)
            .bind(&n.gen[..])
            .bind(i64::from(n.epoch))
            .bind(i64::from(n.j))
            .bind(i16::from(n.kind))
            .bind(count(n.time, "names time")?)
            .bind(&n.names_hash[..])
            .bind(n.list.as_slice())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    });
    Ok(())
}

/// Every name of the generation before `below` (`(epoch, j)`), steps included, and every name
/// of other generations; the count taken. The step at `below` stays.
pub async fn sweep_names(store: &Store, grp: &str, gen: &Gen, below: (u32, u32)) -> Result<u64> {
    let gen = gen.to_vec();
    Ok(in_batches!(
        store,
        "DELETE FROM voipc_gk_names WHERE (grp, gen, epoch, j, kind) IN
         (SELECT grp, gen, epoch, j, kind FROM voipc_gk_names WHERE grp = $1
          AND (gen <> $2 OR epoch < $3 OR (epoch = $3 AND j < $4)) LIMIT $5)",
        grp,
        gen.as_slice(),
        i64::from(below.0),
        i64::from(below.1)
    ))
}

// --- seat keys (§5.11) ---

type SeatKeysTuple = (i64, Vec<u8>, Vec<u8>, i64, Vec<u8>, i64);

fn seat_keys_of(t: SeatKeysTuple) -> Result<SeatKeys> {
    let (n, kem, dh, made, sig, published) = t;
    Ok(SeatKeys {
        n: u32_of(n, "n")?,
        kem,
        dh,
        made: u64_of(made, "made")?,
        sig,
        published: u64_of(published, "published")?,
    })
}

/// How far one publish may move an account's seat-key counter: above every earlier counter of
/// the account, by at most this (from 0 for its first). The app rotates one step at a time and
/// at most a step or two may never reach the relay, so this never stops an honest device; it
/// stops one that holds the account's identity key from jumping to the top of the counter
/// (`u32::MAX`), where no later rotation of the account's own devices could go above it and
/// heal the theft (RV q8-q11).
pub const SEAT_KEYS_STEP: u32 = 4;

/// What `put_seat_keys_or` did with seat keys offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeatKeysPut {
    /// Held, current from now on.
    Stored,
    /// Refused: the account's keys are at this counter, at or above the one offered.
    Behind(u32),
    /// Refused: the counter offered is more than `SEAT_KEYS_STEP` above the account's (this).
    Skips(u32),
}

/// New seat keys, current from now on. `false`: their counter is not above every earlier one
/// of the account, or too far above it (`put_seat_keys_or`), so they are refused.
#[cfg(any(test, feature = "test-support"))]
pub async fn put_seat_keys(store: &Store, account: &[u8; 16], k: &SeatKeys) -> Result<bool> {
    Ok(put_seat_keys_or(store, account, k).await? == SeatKeysPut::Stored)
}

/// New seat keys, current from now on if their counter is above every earlier one of the
/// account by at most `SEAT_KEYS_STEP`; else why not, with the account's highest counter.
pub async fn put_seat_keys_or(
    store: &Store,
    account: &[u8; 16],
    k: &SeatKeys,
) -> Result<SeatKeysPut> {
    let made = count(k.made, "made")?;
    let published = count(k.published, "published")?;
    Ok(write_tx!(store, tx => {
        // Postgres: one publish per account at a time, so the check below sees the other's row
        // (SQLite's write lock, taken at BEGIN, does this)
        if matches!(store, Store::Pg(_)) {
            let key = i32::from_be_bytes([account[0], account[1], account[2], account[3]]);
            sqlx::query("SELECT pg_advisory_xact_lock($1, $2)")
                .bind(SEAT_KEYS_LOCK)
                .bind(key)
                .execute(&mut *tx)
                .await?;
        }
        let top: Option<i64> = sqlx::query_scalar("SELECT MAX(n) FROM voipc_gk_seatkeys WHERE account = $1")
            .bind(&account[..])
            .fetch_one(&mut *tx)
            .await?;
        let top = top.map_or(0, |t| u32::try_from(t).unwrap_or(u32::MAX));
        if top >= k.n {
            return Ok(SeatKeysPut::Behind(top));
        }
        if k.n - top > SEAT_KEYS_STEP {
            return Ok(SeatKeysPut::Skips(top));
        }
        sqlx::query("UPDATE voipc_gk_seatkeys SET current = FALSE WHERE account = $1 AND current")
            .bind(&account[..])
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO voipc_gk_seatkeys (account, n, kem, dh, made, sig, published, current) VALUES ($1, $2, $3, $4, $5, $6, $7, TRUE)",
        )
        .bind(&account[..])
        .bind(i64::from(k.n))
        .bind(k.kem.as_slice())
        .bind(k.dh.as_slice())
        .bind(made)
        .bind(k.sig.as_slice())
        .bind(published)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        SeatKeysPut::Stored
    }))
}

/// The account's current seat keys.
pub async fn seat_keys(store: &Store, account: &[u8; 16]) -> Result<Option<SeatKeys>> {
    let row: Option<SeatKeysTuple> = db!(store, pool => {
        sqlx::query_as("SELECT n, kem, dh, made, sig, published FROM voipc_gk_seatkeys WHERE account = $1 AND current")
            .bind(&account[..])
            .fetch_optional(pool)
            .await?
    });
    row.map(seat_keys_of).transpose()
}

#[cfg(any(test, feature = "test-support"))]
pub async fn seat_keys_at(store: &Store, account: &[u8; 16], n: u32) -> Result<Option<SeatKeys>> {
    let row: Option<SeatKeysTuple> = db!(store, pool => {
        sqlx::query_as("SELECT n, kem, dh, made, sig, published FROM voipc_gk_seatkeys WHERE account = $1 AND n = $2")
            .bind(&account[..])
            .bind(i64::from(n))
            .fetch_optional(pool)
            .await?
    });
    row.map(seat_keys_of).transpose()
}

#[cfg(any(test, feature = "test-support"))]
pub async fn drop_seat_keys(store: &Store, account: &[u8; 16]) -> Result<u64> {
    Ok(db!(store, pool => {
        sqlx::query("DELETE FROM voipc_gk_seatkeys WHERE account = $1")
            .bind(&account[..])
            .execute(pool)
            .await?
            .rows_affected()
    }))
}

#[cfg(any(test, feature = "test-support"))]
type MemberKeysTuple = (Vec<u8>, i64, Vec<u8>, Vec<u8>, i64, Vec<u8>, i64);

/// A page of the accounts keeping `conv`'s log that have current seat keys, after `after`, by
/// account id: the eager seats of a new generation (plan 2d).
#[cfg(any(test, feature = "test-support"))]
pub async fn members_with_seat_keys(
    store: &Store,
    conv: &str,
    after: Option<&[u8; 16]>,
    limit: u32,
) -> Result<Vec<([u8; 16], SeatKeys)>> {
    let rows: Vec<MemberKeysTuple> = db!(store, pool => {
        sqlx::query_as(
            "SELECT k.account, k.n, k.kem, k.dh, k.made, k.sig, k.published
             FROM voipc_members m JOIN voipc_gk_seatkeys k ON k.account = m.account AND k.current
             WHERE m.conv = $1 AND m.account > $2 ORDER BY m.account LIMIT $3",
        )
        .bind(conv)
        .bind(after.map_or(&[][..], |a| &a[..]))
        .bind(i64::from(limit))
        .fetch_all(pool)
        .await?
    });
    rows.into_iter()
        .map(|(a, n, kem, dh, made, sig, published)| {
            Ok((
                fixed(a, "account")?,
                seat_keys_of((n, kem, dh, made, sig, published))?,
            ))
        })
        .collect()
}

// --- an account's own rows (C4, §3.11) ---

/// An account's self-rows and history rows, each kept only for a stored group where the
/// account holds or held that seat under that seed or a later one (its seat, or a row to it),
/// in place of one of the same `(group, gen, seed, seat, kind)`: so at most one each. One
/// already kept is replaced whatever became of its seat: a rotation seals every row
/// `SelfRowsList` gave again, those of seats gone since too. The count kept, replaced ones
/// included (what the app takes as "all stored").
pub async fn put_self_rows(store: &Store, account: &[u8; 16], rows: &[SelfRowIn]) -> Result<u32> {
    let mut kept = 0;
    for r in rows {
        if r.check().is_err() || !r.group.starts_with("c:") {
            continue;
        }
        let replaced = db!(store, pool => {
            sqlx::query(
                "UPDATE voipc_gk_self SET sealed = $1 WHERE grp = $2 AND account = $3 AND gen = $4
                 AND seed = $5 AND tag_sk = $6 AND tag_sx = $7 AND kind = $8",
            )
            .bind(r.sealed.as_slice())
            .bind(&r.group)
            .bind(&account[..])
            .bind(&r.gen[..])
            .bind(i64::from(r.seed))
            .bind(&r.sk[..])
            .bind(&r.sx[..])
            .bind(i16::from(r.kind))
            .execute(pool)
            .await?
            .rows_affected()
        });
        if replaced > 0 {
            kept += 1;
            continue;
        }
        let seat = seat_record(&SeatRef {
            m: MemberId::Account(*account),
            tag_sk: r.sk,
            tag_sx: r.sx,
        });
        let held: Option<i64> = db!(store, pool => {
            sqlx::query_scalar(
                "SELECT CAST(1 AS BIGINT) FROM voipc_gk_seats WHERE grp = $1 AND gen = $2 AND seat = $3 AND seed >= $4
                 UNION ALL SELECT CAST(1 AS BIGINT) FROM voipc_gk_rows WHERE grp = $1 AND gen = $2 AND seat = $3 AND s >= $4
                 LIMIT 1",
            )
            .bind(&r.group)
            .bind(&r.gen[..])
            .bind(&seat[..])
            .bind(i64::from(r.seed))
            .fetch_optional(pool)
            .await?
        });
        if held.is_none() {
            continue;
        }
        db!(store, pool => {
            sqlx::query(
                "INSERT INTO voipc_gk_self (grp, account, gen, seed, tag_sk, tag_sx, kind, sealed) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (grp, account, gen, seed, tag_sk, tag_sx, kind) DO UPDATE SET sealed = excluded.sealed",
            )
            .bind(&r.group)
            .bind(&account[..])
            .bind(&r.gen[..])
            .bind(i64::from(r.seed))
            .bind(&r.sk[..])
            .bind(&r.sx[..])
            .bind(i16::from(r.kind))
            .bind(r.sealed.as_slice())
            .execute(pool)
            .await?;
        });
        kept += 1;
    }
    Ok(kept)
}

/// What an account's identity endorsed, gone (an identity reset, a deleted account's
/// tombstone): its seat keys, its self-rows and its eager seats and exits asked (the reset's or
/// deletion's own exit, `on_account_gone`, takes every seat). No foreign key takes these (plan 2g). Its
/// seats go by their groups' exits, and its keyholder entries by their groups' Removes: the
/// signed head names them, and their rows tell `Groups::on_account_gone` (in this process or,
/// after the shell's reset, the relay's) where they are; each goes once its Remove lands.
pub async fn forget_account(store: &Store, account: &[u8; 16]) -> Result<()> {
    write_tx!(store, tx => {
        sqlx::query("DELETE FROM voipc_gk_seatkeys WHERE account = $1").bind(&account[..]).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM voipc_gk_self WHERE account = $1").bind(&account[..]).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM voipc_gk_eager WHERE account = $1").bind(&account[..]).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM voipc_gk_exit_asks WHERE account = $1").bind(&account[..]).execute(&mut *tx).await?;
        tx.commit().await?;
    });
    Ok(())
}

// --- load ---

/// The bytes a group keeps in the database's big tables, for AdminLoad.
pub async fn stored_bytes(store: &Store, grp: &str) -> Result<u64> {
    let mut total = 0i64;
    for q in [
        "SELECT CAST(COALESCE(SUM(LENGTH(bytes) + LENGTH(maker)), 0) AS BIGINT) FROM voipc_gk_rows WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(bytes) + LENGTH(maker)), 0) AS BIGINT) FROM voipc_gk_welcomes WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(bytes)), 0) AS BIGINT) FROM voipc_gk_seals WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(bytes)), 0) AS BIGINT) FROM voipc_gk_keyring WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(bytes)), 0) AS BIGINT) FROM voipc_gk_krk WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(seats)), 0) AS BIGINT) FROM voipc_gk_lists WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(body) + LENGTH(sig)), 0) AS BIGINT) FROM voipc_gk_headers WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(list)), 0) AS BIGINT) FROM voipc_gk_names WHERE grp = $1",
        // What a restart asks again (0014): up to `kept_seats` eager seats, and the exits asked
        "SELECT CAST(COALESCE(SUM(LENGTH(account) + LENGTH(seat)), 0) AS BIGINT) FROM voipc_gk_eager WHERE grp = $1",
        "SELECT CAST(COALESCE(SUM(LENGTH(account)), 0) AS BIGINT) FROM voipc_gk_exit_asks WHERE grp = $1",
    ] {
        let n: i64 = db!(store, pool => {
            sqlx::query_scalar(q).bind(grp).fetch_one(pool).await?
        });
        total += n;
    }
    u64_of(total, "stored bytes")
}

/// Milliseconds since the Unix epoch: the relay's clock for rows (accounts/log.rs has the same).
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
