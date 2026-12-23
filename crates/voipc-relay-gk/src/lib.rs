//! The group epoch key on the relay (docs/GROUP-KEY.md, plan 2a): `Groups`, the registry of
//! every live group, each run by one tokio task (`actor`) over its `GroupState`. A group's
//! inbox is bounded by bytes, never blocking a session: past `INBOX_MAX_BYTES` fetches and
//! posts are refused `RATE`; commit parts take their own lane (their caps are the open
//! commit's). Seated fetches are answered from the published `HeadSnapshot` outside the
//! actor, plain posts checked against `HeadView`. Every multi-part sequence to a session
//! is queued whole under the group's send lock, so none interleaves with another.
//!
//! The hooks other slices call: `on_*` and `set_device`, `set_kept_seats` (R2: session.rs,
//! state.rs; K2: the accounts paths; V2: voice rooms), `past_epoch`, `rows_of`,
//! `row_makers` (K2), `stats`, `warnings` (R2's Load). Sweeps run on a task of their own
//! from `attach`.

/// Dispatch over the two backends the relay is built with, as the relay's `accounts.rs` has it:
/// the statement text is the same (`$N` binds by number on both), the pool types are not.
macro_rules! db {
    ($store:expr, $pool:ident => $body:block) => {
        match $store {
            Store::Pg(b) => {
                let $pool = &b.0;
                $body
            }
            Store::Lite(b) => {
                let $pool = &b.0;
                $body
            }
        }
    };
}

pub mod due;
pub mod group;
pub mod holders;
pub mod names;
pub mod push;
pub mod session;
pub mod snapshot;
pub mod store;
pub mod tables;
pub mod voice;

pub use session::{SessionKeys, Sessions};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dashmap::{DashMap, DashSet};
use tokio::sync::{mpsc, oneshot};
use tracing::warn;
use voipc_crypto::group_key::commit::{Joiner, Pair, ReplaceAsk};
use voipc_crypto::group_key::timers::{
    ACTOR_IDLE_MS, INBOX_MAX_BYTES, MATERIAL_SWEEP_MS, OPEN_PER_CONN_BYTES, SEAT_EXPIRY_SECS,
    SEAT_KEYS_ROTATE_SECS,
};
use voipc_crypto::group_key::{seat_record, GroupKind, SeatRef};
use voipc_protocol::gk::{
    refused_what, refused_why, CommitPiece, EpochRef, FloorRef, GkWriter, HeaderIn, NamesRef,
    RowMaker,
};
use voipc_protocol::messages::ServerMessage;
use voipc_protocol::types::{ChannelId, GroupLoad, UserId};

use group::{Fetch, Fetched, GroupState, OpenCaps, Out};
use holders::Volunteer;
use snapshot::{header_in, HeadSnapshot, HeadView};
use store::{DbStore, Fail, Store};
use voipc_relay_control::ControlTx;

/// A message's charge to the inbox when it carries nothing large.
const SMALL: usize = 256;

/// The relay's clock for the group key, unix ms: the wall clock at start plus tokio's
/// monotonic time since (paused in tests).
#[derive(Clone, Copy)]
pub struct Clock {
    unix0: u64,
    t0: tokio::time::Instant,
}

impl Clock {
    // It reads the wall clock: no `Default` would say that
    #[allow(clippy::new_without_default)]
    pub fn new() -> Clock {
        Clock {
            unix0: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            t0: tokio::time::Instant::now(),
        }
    }

    pub fn now(&self) -> u64 {
        self.unix0 + self.t0.elapsed().as_millis() as u64
    }

    /// When this relay process's group keys started (`Groups::new`): one value for the run.
    pub fn started(&self) -> u64 {
        self.unix0
    }

    fn at(&self, ms: u64) -> tokio::time::Instant {
        self.t0 + Duration::from_millis(ms.saturating_sub(self.unix0))
    }
}

/// What an actor is asked.
enum Msg {
    Follow {
        sid: UserId,
        account: Option<[u8; 16]>,
        /// A voice room's `anonymous` flag as this join found it (`room_seat_m`).
        anonymous: bool,
    },
    Leave {
        sid: UserId,
        cause: u8,
    },
    AccountExit {
        account: [u8; 16],
        cause: u8,
    },
    /// The seats of `accounts` exit (`exit`: a log leave, a gate, a new password), or (not
    /// `exit`) each one's no session here holds (a leave or kick of an account that keeps no
    /// log, whose own `Leave` went first). `at`: when the exit was asked in the store
    /// (`Groups::ask_exit`), settled once what this enters is written.
    AskedExit {
        accounts: Vec<[u8; 16]>,
        cause: u8,
        at: Option<u64>,
        exit: bool,
    },
    /// The channel's group id came back to this stored group: a new generation.
    MovedBack,
    Eager {
        joiner: Joiner,
        account: [u8; 16],
    },
    /// `account` rotated to counter `n`: its seats below it not yet seated go
    /// (`GroupState::supersede`).
    Supersede {
        account: [u8; 16],
        n: u32,
    },
    Volunteer {
        sid: UserId,
        v: Option<Volunteer>,
        device: Option<Vec<u8>>,
    },
    Fetch {
        sid: UserId,
        f: Fetch,
    },
    /// A voice room's member that sits fetched again, answered from the snapshot: its roster
    /// goes to it whole again (`GroupState::room_roster_again`).
    RosterAgain {
        sid: UserId,
    },
    Commit {
        sid: UserId,
        due: u64,
        part: u16,
        last: bool,
        piece: CommitPiece,
        bytes: usize,
    },
    Decline {
        sid: UserId,
        due: u64,
        why: u8,
    },
    Resign {
        sid: UserId,
        entry: Option<[u8; 32]>,
    },
    Replace {
        sid: UserId,
        ask: ReplaceAsk,
    },
    Lists {
        sid: UserId,
        gen: [u8; 16],
        versions: Vec<(u64, u64)>,
    },
    Keyring {
        sid: UserId,
        gen: [u8; 16],
        have: Option<(u32, u32)>,
    },
    PostBlob {
        sid: UserId,
        gen: [u8; 16],
        epoch: u32,
        blob: Vec<u8>,
        reply: oneshot::Sender<Result<(), u8>>,
    },
    Blobs {
        sid: UserId,
        gen: [u8; 16],
        epoch: u32,
        writer: GkWriter,
    },
    Names {
        sid: UserId,
        from: NamesRef,
        to: NamesRef,
    },
    FloorAhead {
        sid: UserId,
        header: HeaderIn,
    },
    Gate {
        gated: bool,
    },
    /// A voice room's `anonymous` flag changed.
    Anonymous {
        anonymous: bool,
    },
    /// A seed-welcome page's welcomes (`EpochWelcomes`).
    Welcomes {
        sid: UserId,
        due: u64,
        gen: [u8; 16],
        seed: u32,
        welcomes: Vec<voipc_protocol::gk::SeedWelcomeOut>,
        /// What the commit lane carries for it.
        bytes: usize,
    },
    /// A seat behind a running roll fetched: first in the next page.
    SeedWanted {
        seat: SeatRef,
    },
    /// An account's newest seat-key counter, since when (unix ms).
    Counter {
        account: [u8; 16],
        n: u32,
        since: u64,
    },
    DeviceRemoved {
        account: [u8; 16],
        device: Vec<u8>,
    },
    /// Eager seats a page at a time, read off the actor.
    EagerMany(Vec<([u8; 16], Joiner)>),
    /// The 10-minute sweep (orphans), and the daily one (names).
    Sweep {
        daily: bool,
    },
    /// Seats unused for 90 days.
    Expire(Vec<SeatRef>),
    /// An account's seat keys rotated: its seats other than `keep` exit (a memory group's;
    /// a stored group's go by `AccountExit`).
    Rotated {
        account: [u8; 16],
        keep: SeatRef,
    },
    /// Told once everything queued before it was handled and the turn's writes are done
    /// (`Groups::drain`).
    Flush {
        ack: oneshot::Sender<()>,
    },
}

/// A live group: its inbox, what is read outside its actor, its send lock.
pub struct Handle {
    pub id: String,
    pub kind: GroupKind,
    tx: mpsc::UnboundedSender<(Msg, usize)>,
    inbox: AtomicUsize,
    head: RwLock<Option<HeadView>>,
    snap: RwLock<Option<Arc<HeadSnapshot>>>,
    /// Sessions seated at the snapshot's head, with their seat.
    seated: DashMap<UserId, SeatRef>,
    /// Online keyholders' sessions.
    keyholders: DashSet<UserId>,
    /// Sessions with a due out: only their commit parts take the lane.
    asked: DashSet<UserId>,
    /// The `kh` header last sent to each session, by digest: sent again whenever a fetch's
    /// floor names another (a vault floor another device raised), never used up by an answer
    /// that carried none (1c).
    kh_sent: DashMap<UserId, [u8; 32]>,
    /// Sessions whose answers were built with their seat's keying: the first answer to a
    /// connection always is, since a new connection holds no `BK` whatever its floor (a
    /// restart, a second device of the account), then only when the version moved.
    keyed: DashSet<UserId>,
    /// One sequence at a time to this group's sessions (part 13): shared with the handle
    /// that follows this one (`successor`).
    send: Arc<Mutex<()>>,
    /// Told when the group is retired (its id moved, its conversation purged).
    stop: tokio::sync::Notify,
    store: Arc<Store>,
    stats: Mutex<GroupLoad>,
    /// The admin warnings its actor raised last (plan 2j).
    warnings: Mutex<Vec<String>>,
}

type Inbox = mpsc::UnboundedReceiver<(Msg, usize)>;

impl Handle {
    fn new(
        id: &str,
        kind: GroupKind,
        channel: ChannelId,
        store: Arc<Store>,
    ) -> (Arc<Handle>, Inbox) {
        let (tx, rx) = mpsc::unbounded_channel();
        let h = Arc::new(Handle {
            id: id.to_string(),
            kind,
            tx,
            inbox: AtomicUsize::new(0),
            head: RwLock::default(),
            snap: RwLock::default(),
            seated: DashMap::new(),
            keyholders: DashSet::new(),
            asked: DashSet::new(),
            kh_sent: DashMap::new(),
            keyed: DashSet::new(),
            send: Arc::default(),
            stop: tokio::sync::Notify::new(),
            store,
            stats: Mutex::new(GroupLoad {
                channel_id: channel,
                kind: match kind {
                    GroupKind::Text => voipc_protocol::gk::group_kind::TEXT,
                    GroupKind::Voice => voipc_protocol::gk::group_kind::VOICE,
                },
                ..GroupLoad::default()
            }),
            warnings: Mutex::default(),
        });
        (h, rx)
    }

    /// The handle that names this group once this one's inbox closed with messages in it
    /// (`stop_idle`), read by the same actor: what is read outside the actor as this one
    /// showed it, the send lock this one's, an inbox of its own. This one's snapshot goes
    /// (under the send lock), so an answer built from it outside the actor is not queued
    /// after the actor publishes on the new one (`deliver_from`).
    fn successor(&self) -> (Arc<Handle>, Inbox) {
        let (tx, rx) = mpsc::unbounded_channel();
        let _one = self.send.lock().unwrap_or_else(|e| e.into_inner());
        let h = Arc::new(Handle {
            id: self.id.clone(),
            kind: self.kind,
            tx,
            inbox: AtomicUsize::new(0),
            head: RwLock::new(*self.head.read().unwrap_or_else(|e| e.into_inner())),
            snap: RwLock::new(self.snap.write().unwrap_or_else(|e| e.into_inner()).take()),
            seated: self.seated.clone(),
            keyholders: self.keyholders.clone(),
            asked: self.asked.clone(),
            kh_sent: self.kh_sent.clone(),
            keyed: self.keyed.clone(),
            send: self.send.clone(),
            stop: tokio::sync::Notify::new(),
            store: self.store.clone(),
            stats: Mutex::new(self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            warnings: Mutex::new(
                self.warnings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
        });
        (h, rx)
    }
}

/// A message for group `id`'s actor that must land: started if it was not, sent again where
/// the map names the group now when the handle it was sent to had closed (`stop_idle`), each
/// try one lookup and one send. `false` only past `SEND_TRIES` closed handles in a row.
fn send_live(
    shared: &Arc<Shared>,
    id: &str,
    kind: GroupKind,
    channel: ChannelId,
    msg: Msg,
) -> bool {
    let mut msg = msg;
    for _ in 0..SEND_TRIES {
        let h = start(shared, id, kind, channel);
        #[cfg(any(test, feature = "test-support"))]
        shared.stop_between(&h);
        match queue(shared, &h, (msg, 0)) {
            Ok(()) => return true,
            Err(mpsc::error::SendError((m, _))) => msg = m,
        }
    }
    warn!(
        group = id,
        "a message to a group whose actor kept stopping was dropped"
    );
    false
}

/// A message for group `id`'s actor while it lives, sent again where the map names the group
/// now when the handle it was sent to had closed (`stop_idle`). `false` with no actor live.
fn send_current(shared: &Shared, id: &str, msg: Msg) -> bool {
    let mut msg = msg;
    for _ in 0..SEND_TRIES {
        let Some(h) = shared.map.get(id).map(|h| h.clone()) else {
            return false;
        };
        match queue(shared, &h, (msg, 0)) {
            Ok(()) => return true,
            Err(mpsc::error::SendError((m, _))) => msg = m,
        }
    }
    false
}

/// Lookups a message to a group is tried with: each failed one met a handle whose actor
/// stopped or moved on to a new handle between its lookup and its send.
const SEND_TRIES: usize = 8;
/// A group's load that failed is tried again after this, doubling up to the most.
const LOAD_RETRY_MS: u64 = 1_000;
const LOAD_RETRY_MOST_MS: u64 = 30_000;

/// An idle actor stops (`actor`), under its map entry's lock so that no lookup finds the
/// handle meanwhile: its inbox is closed, so a send to it from here on fails and the sender
/// looks again (`post`, `send_live`), and what was queued before that is drained, sends under
/// way included. With nothing queued the entry goes and the actor ends (`None`). A message
/// that came in during its last turn is never dropped with the inbox: the entry names a
/// successor handle with the drained messages queued first, and the same actor reads it on,
/// so one actor runs the group and its state stays. A group retired meanwhile (`retire`)
/// stops with what was sent to it.
fn stop_idle(shared: &Shared, h: &Arc<Handle>, rx: &mut Inbox) -> Option<(Arc<Handle>, Inbox)> {
    use dashmap::mapref::entry::Entry;
    let mut e = match shared.map.entry(h.id.clone()) {
        Entry::Occupied(e) if Arc::ptr_eq(e.get(), h) => e,
        _ => return None,
    };
    rx.close();
    let mut left = vec![];
    loop {
        match rx.try_recv() {
            Ok(m) => left.push(m),
            Err(mpsc::error::TryRecvError::Disconnected) => break,
            // A send counted before the close and not yet in the queue: in it in a moment
            Err(mpsc::error::TryRecvError::Empty) => std::thread::yield_now(),
        }
    }
    if left.is_empty() {
        e.remove();
        return None;
    }
    let (next, next_rx) = h.successor();
    // Each still counted as work under way from its first queueing (`queue`)
    for (m, charge) in left {
        next.inbox.fetch_add(charge, Ordering::Relaxed);
        let _ = next.tx.send((m, charge));
    }
    e.insert(next.clone());
    Some((next, next_rx))
}

/// The live group `id`, its actor started if it was not (a stored group whose channel was
/// deleted starts a new generation), knowing its channel's gate from its first due. A group a sweep or an account hook started takes its channel, and that channel's
/// gate, from the first hook that names one: no due goes before a follow, which names it.
/// So does a group another channel named before (a deleted one whose conversation came
/// back in a new channel).
fn start(shared: &Arc<Shared>, id: &str, kind: GroupKind, channel: ChannelId) -> Arc<Handle> {
    use dashmap::mapref::entry::Entry;
    let e = match shared.map.entry(id.to_string()) {
        Entry::Occupied(e) => {
            let h = e.get().clone();
            let mut s = h.stats.lock().unwrap_or_else(|e| e.into_inner());
            if channel != 0 && s.channel_id != channel {
                s.channel_id = channel;
                let gated = shared.gated.contains(&channel);
                let _ = queue(shared, &h, (Msg::Gate { gated }, 0));
            }
            drop(s);
            return h;
        }
        Entry::Vacant(e) => e,
    };
    let store = match (id.starts_with("c:"), shared.db.get()) {
        (true, Some(db)) => Store::Db(db.clone()),
        _ => Store::memory(),
    };
    let (h, rx) = Handle::new(id, kind, channel, Arc::new(store));
    e.insert(h.clone());
    let mut g = GroupState::new(id.to_string(), kind, h.store.stored(), shared.caps.clone());
    g.new_gen = shared.gone.remove(id).is_some();
    g.kept_seats = shared.kept_seats.load(Ordering::Relaxed);
    g.gate = shared.gated.contains(&channel);
    tokio::spawn(actor(shared.clone(), h.clone(), rx, g));
    h
}

/// A seat used: its generation and record.
type Used = ([u8; 16], [u8; 33]);

/// What the actors share with the registry.
pub struct Shared {
    clock: Clock,
    conns: DashMap<UserId, ControlTx>,
    caps: Arc<OpenCaps>,
    /// Commit parts queued on the lanes, bytes per connection (≤ 12 MB, 1e).
    lane: DashMap<UserId, usize>,
    db: OnceLock<Arc<DbStore>>,
    map: DashMap<String, Arc<Handle>>,
    /// The account of each signed-in session this relay's groups met: `EpochReseated` goes
    /// to them.
    accounts: DashMap<UserId, [u8; 16]>,
    /// Rotations not yet re-seated everywhere, per account (2d "Rotation").
    reseat: DashMap<[u8; 16], Reseat>,
    /// Seats used (a fetch answered, a post) since the daily write of `last_use`, per
    /// stored group: `(gen, seat record)`.
    used: DashMap<String, HashSet<Used>>,
    /// The device each session signed in with, where it named one (`set_device`).
    devices: DashMap<UserId, Vec<u8>>,
    /// Eager seats queued at most per group (`[accounts] kept_seats`).
    kept_seats: AtomicUsize,
    /// Each stored group's bytes in the database, as the last sweep counted them.
    db_bytes: DashMap<String, u64>,
    /// The channels whose gate is on, as `on_gate` last told: a group's start reads its own.
    gated: DashSet<ChannelId>,
    /// Stored groups whose channel was deleted: a new generation at their next start here
    /// (their store keeps it too, written a moment later, for a start after a restart).
    gone: DashSet<String>,
    /// Tests: how long an actor idles before it stops (`ACTOR_IDLE_MS` else).
    #[cfg(any(test, feature = "test-support"))]
    idle_ms: std::sync::atomic::AtomicU64,
    /// Tests: a gate the next idle stop waits at: told when it is reached, then let go.
    #[cfg(any(test, feature = "test-support"))]
    idle_gate: Mutex<Option<IdleGate>>,
    /// Tests: the next hook's post lets the gated actor stop between its lookup and its
    /// send, with this `go`.
    #[cfg(any(test, feature = "test-support"))]
    stop_between: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// Tests: the work under way (`Busy`).
    #[cfg(any(test, feature = "test-support"))]
    work: Arc<AtomicUsize>,
    /// Tests: the next commit's store write takes this long in real time first.
    #[cfg(any(test, feature = "test-support"))]
    stall: Mutex<Option<(u64, Stalled)>>,
    /// Tests: the next new start's eager pages stop before the first is read.
    #[cfg(any(test, feature = "test-support"))]
    eager_cut: std::sync::atomic::AtomicBool,
    /// Tests: no group asks a refresh while set (`hold_refresh_for_test`).
    #[cfg(any(test, feature = "test-support"))]
    refresh_held: std::sync::atomic::AtomicBool,
}

/// Tests: what a stalled store write saw (`stall_next_commit_for_test`): the relay's clock
/// at its start and at its end, and the real time it took.
#[cfg(any(test, feature = "test-support"))]
pub type Stalled = Arc<Mutex<Option<(u64, u64, Duration)>>>;

/// One piece of the relay's work under way: an actor's turn (with the message it takes) or
/// a task of the relay's own (an eager read, a sweep). Tests count them (`Shared::work`):
/// one that pauses tokio's clock moves it only at real time while any is under way
/// (gk_e2e_j8h.rs `World::settle`), as a relay's clock moves while its database works.
/// Nothing outside tests.
#[cfg(any(test, feature = "test-support"))]
struct Busy(Arc<AtomicUsize>);
#[cfg(not(any(test, feature = "test-support")))]
struct Busy;

impl Busy {
    /// Work starting now.
    fn start(shared: &Shared) -> Busy {
        #[cfg(any(test, feature = "test-support"))]
        shared.work.fetch_add(1, Ordering::Relaxed);
        Busy::taken(shared)
    }

    /// The work a queued message was counted as (`queue`), from its turn on.
    #[cfg(any(test, feature = "test-support"))]
    fn taken(shared: &Shared) -> Busy {
        Busy(shared.work.clone())
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn taken(_: &Shared) -> Busy {
        Busy
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Queues `m` in `h`'s inbox: work under way until the turn that takes it ends (`Busy`).
/// The inbox's own send, the message given back by a closed one (`stop_idle`).
#[cfg_attr(not(any(test, feature = "test-support")), allow(unused_variables))]
#[allow(clippy::result_large_err)]
fn queue(
    shared: &Shared,
    h: &Handle,
    m: (Msg, usize),
) -> Result<(), mpsc::error::SendError<(Msg, usize)>> {
    #[cfg(any(test, feature = "test-support"))]
    shared.work.fetch_add(1, Ordering::Relaxed);
    let sent = h.tx.send(m);
    #[cfg(any(test, feature = "test-support"))]
    if sent.is_err() {
        shared.work.fetch_sub(1, Ordering::Relaxed);
    }
    sent
}

/// Tests: an ended actor's inbox, what was queued in it dropped with its work (`Busy`).
#[cfg(any(test, feature = "test-support"))]
fn drop_inbox(shared: &Shared, rx: &mut Inbox) {
    rx.close();
    while rx.try_recv().is_ok() {
        let _ = Busy::taken(shared);
    }
}

/// Tests: `(reached, go)` of an idle stop's gate.
#[cfg(any(test, feature = "test-support"))]
type IdleGate = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

/// A rotation's progress: counter `n`, the new seat, the groups still to seat it.
pub struct Reseat {
    pub n: u32,
    pub seat: SeatRef,
    pub left: HashSet<String>,
}

impl Shared {
    /// `EpochReseated{n, left}` to every session of `account`.
    fn reseated(&self, account: &[u8; 16], n: u32, left: u32) {
        let msg = ServerMessage::EpochReseated { n, left };
        for e in self.accounts.iter().filter(|e| e.value() == account) {
            if let Some(tx) = self.conns.get(e.key()) {
                let _ = voipc_relay_control::send_msg(&tx, &msg);
            }
        }
    }

    /// `seat` is seated in group `id`, or can no longer be: a rotation waiting on it moves.
    fn reseat_done(&self, id: &str, seat: &SeatRef) {
        let Some(account) = seat.m.account() else {
            return;
        };
        let left = self
            .reseat
            .get_mut(&account)
            .and_then(|mut r| (r.seat == *seat && r.left.remove(id)).then(|| (r.n, r.left.len())));
        if let Some((n, left)) = left {
            if left == 0 {
                self.reseat.remove_if(&account, |_, r| r.left.is_empty());
            }
            self.reseated(&account, n, left as u32);
        }
    }
}

impl Shared {
    /// How long an actor idles before it stops.
    #[cfg(not(any(test, feature = "test-support")))]
    fn idle_ms(&self) -> u64 {
        ACTOR_IDLE_MS
    }

    #[cfg(any(test, feature = "test-support"))]
    fn idle_ms(&self) -> u64 {
        self.idle_ms.load(Ordering::Relaxed)
    }

    /// Charges `bytes` of commit parts to `sid`'s lane; `false` past its cap.
    fn lane_take(&self, sid: UserId, bytes: usize) -> bool {
        let mut q = self.lane.entry(sid).or_default();
        if *q + bytes > OPEN_PER_CONN_BYTES {
            return false;
        }
        *q += bytes;
        true
    }

    fn lane_free(&self, sid: UserId, bytes: usize) {
        if let Some(mut q) = self.lane.get_mut(&sid) {
            *q = q.saturating_sub(bytes);
        }
        self.lane.remove_if(&sid, |_, q| *q == 0);
    }
}

/// Every group with a key on this relay.
pub struct Groups {
    /// `group_key` in server.toml, read at start.
    pub on: bool,
    /// 16 random bytes per start: the run in every `r:<run>:<channel id>` group id.
    pub run: [u8; 16],
    shared: Arc<Shared>,
    by_channel: DashMap<ChannelId, String>,
    follows: DashMap<UserId, HashSet<String>>,
    vols: DashMap<UserId, Volunteer>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A stored conversation's group id: the conversation id itself, which `log_conv` makes
/// `c:<…>` (spec §11.1; the app's `group_id` takes the log id as it is). A bare name is put
/// under `c:`.
fn stored_id(conv: &str) -> String {
    if conv.starts_with("c:") {
        conv.to_string()
    } else {
        format!("c:{conv}")
    }
}

impl Groups {
    pub fn new(on: bool) -> Groups {
        Groups {
            on,
            run: rand::random(),
            shared: Arc::new(Shared {
                clock: Clock::new(),
                conns: DashMap::new(),
                caps: Arc::default(),
                lane: DashMap::new(),
                db: OnceLock::new(),
                map: DashMap::new(),
                accounts: DashMap::new(),
                reseat: DashMap::new(),
                used: DashMap::new(),
                devices: DashMap::new(),
                kept_seats: AtomicUsize::new(group::KEPT_SEATS),
                db_bytes: DashMap::new(),
                gated: DashSet::new(),
                gone: DashSet::new(),
                #[cfg(any(test, feature = "test-support"))]
                idle_ms: std::sync::atomic::AtomicU64::new(ACTOR_IDLE_MS),
                #[cfg(any(test, feature = "test-support"))]
                idle_gate: Mutex::default(),
                #[cfg(any(test, feature = "test-support"))]
                stop_between: Mutex::default(),
                #[cfg(any(test, feature = "test-support"))]
                work: Arc::default(),
                #[cfg(any(test, feature = "test-support"))]
                stall: Mutex::default(),
                #[cfg(any(test, feature = "test-support"))]
                eager_cut: std::sync::atomic::AtomicBool::new(false),
                #[cfg(any(test, feature = "test-support"))]
                refresh_held: std::sync::atomic::AtomicBool::new(false),
            }),
            by_channel: DashMap::new(),
            follows: DashMap::new(),
            vols: DashMap::new(),
        }
    }

    /// The frame right after `Authenticated` (plan 1f.8): which paths this relay uses.
    pub fn hello(&self) -> ServerMessage {
        ServerMessage::GroupKeys {
            on: self.on,
            run: self.run,
            clock: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        }
    }

    /// The accounts database and its `gk_incarnation` (`accounts::gk::gk_start`): from
    /// here `c:` groups are stored, and swept every 10 minutes and daily by a task of their
    /// own (plan 2e). Without it every group is in memory (2h). With the switch off the
    /// relay attaches it too (any incarnation): kept reads are served read-only (1h).
    pub fn attach(&self, db: l4f_accounts::store::Store, incarnation: [u8; 16]) {
        if self
            .shared
            .db
            .set(Arc::new(DbStore { db, incarnation }))
            .is_ok()
            && self.on
        {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(sweeper(Arc::downgrade(&self.shared)));
            }
        }
    }

    /// Whether `attach` ran: the relay's own process, not a shell command's.
    pub fn attached(&self) -> bool {
        self.shared.db.get().is_some()
    }

    /// `[accounts] kept_seats`: eager seats queued at most per group (default 5000); 0 is
    /// no limit there, as the logs it caps take it.
    pub fn set_kept_seats(&self, n: u32) {
        let n = if n == 0 { usize::MAX } else { n as usize };
        self.shared.kept_seats.store(n, Ordering::Relaxed);
    }

    pub fn now(&self) -> u64 {
        self.shared.clock.now()
    }

    /// Waits until every stored group's actor has handled what was queued before this call
    /// and written it, at most `timeout`: a shutdown's or a self-update's last step before
    /// the pool closes (dive 4 F7). An actor's inbox is read in order, so its `Flush` answers
    /// once the hooks' messages before it (an exit, a forced removal, an eager seat) are
    /// written. A group still loading, or slower than that, is left as it is and said.
    pub async fn drain(&self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        let ids: Vec<String> = self
            .shared
            .map
            .iter()
            .filter(|h| h.store.stored())
            .map(|h| h.key().clone())
            .collect();
        let mut acks = Vec::with_capacity(ids.len());
        for id in ids {
            let (ack, done) = oneshot::channel();
            if send_current(&self.shared, &id, Msg::Flush { ack }) {
                acks.push((id, done));
            }
        }
        let (n, mut late) = (acks.len(), vec![]);
        for (id, done) in acks {
            if !matches!(tokio::time::timeout_at(deadline, done).await, Ok(Ok(()))) {
                late.push(id);
            }
        }
        if late.is_empty() {
            if n > 0 {
                tracing::info!("group keys: {n} stored groups wrote what they had queued");
            }
        } else {
            let named: Vec<&str> = late.iter().take(10).map(String::as_str).collect();
            warn!(
                "group keys: {} of {n} stored groups had not written what they had queued \
                 within {} ms (first ones: {})",
                late.len(),
                timeout.as_millis(),
                named.join(", ")
            );
        }
    }

    /// A channel's group id: `c:<conv>` for a stored conversation on a relay with
    /// accounts, else `r:<run>:<channel id>` (§11.1).
    pub fn id_for(&self, channel: ChannelId, stored_conv: Option<&str>) -> String {
        match (stored_conv, self.shared.db.get()) {
            (Some(conv), Some(_)) => stored_id(conv),
            _ => format!("r:{}:{channel}", hex(&self.run)),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<Handle>> {
        self.shared.map.get(id).map(|h| h.clone())
    }

    /// Queues `msg` for group `id`'s actor, started if it was not: a hook's message, which
    /// must land (`send_live`).
    fn post_live(&self, id: &str, kind: GroupKind, channel: ChannelId, msg: Msg) {
        send_live(&self.shared, id, kind, channel, msg);
    }

    /// Queues `msg` for group `id`'s live actor; `false` with none, or when its inbox is
    /// full (`RATE`). A handle whose actor stopped between the lookup and the send refused
    /// it (`stop_idle`): the map names its successor then, or no group.
    fn post(&self, id: &str, msg: Msg, bytes: usize, lane: bool) -> bool {
        let mut msg = msg;
        for _ in 0..SEND_TRIES {
            let Some(h) = self.get(id) else {
                return false;
            };
            if !lane && h.inbox.load(Ordering::Relaxed) + bytes > INBOX_MAX_BYTES {
                return false;
            }
            let charge = if lane { 0 } else { bytes };
            h.inbox.fetch_add(charge, Ordering::Relaxed);
            match queue(&self.shared, &h, (msg, charge)) {
                Ok(()) => return true,
                Err(mpsc::error::SendError((m, _))) => {
                    h.inbox.fetch_sub(charge, Ordering::Relaxed);
                    msg = m;
                }
            }
        }
        false
    }

    fn send_now(&self, sid: UserId, msg: ServerMessage) {
        if let Some(tx) = self.shared.conns.get(&sid) {
            let _ = voipc_relay_control::send_msg(&tx, &msg);
        }
    }

    fn refuse(&self, sid: UserId, group: &str, what: u8, why: u8) {
        self.send_now(
            sid,
            ServerMessage::EpochRefused {
                group: group.to_string(),
                what,
                why,
                detail: String::new(),
            },
        );
    }

    // ── Hooks (R2: session.rs and state.rs) ──────────────────────────────

    /// A session's control queue, for what its groups send it.
    pub fn on_connect(&self, sid: UserId, tx: ControlTx) {
        self.shared.conns.insert(sid, tx);
    }

    /// A session follows a text channel: it may fetch its group (a voice room's join is
    /// `on_room_join`).
    pub fn on_follow(
        &self,
        channel: ChannelId,
        group: &str,
        kind: GroupKind,
        sid: UserId,
        account: Option<[u8; 16]>,
    ) {
        self.follow_in(channel, group, kind, sid, account, false);
    }

    fn follow_in(
        &self,
        channel: ChannelId,
        group: &str,
        kind: GroupKind,
        sid: UserId,
        account: Option<[u8; 16]>,
        anonymous: bool,
    ) {
        if !self.on {
            return;
        }
        self.by_channel.insert(channel, group.to_string());
        if let Some(a) = account {
            self.shared.accounts.insert(sid, a);
        }
        self.follows
            .entry(sid)
            .or_default()
            .insert(group.to_string());
        let msg = Msg::Follow {
            sid,
            account,
            anonymous,
        };
        self.post_live(group, kind, channel, msg);
        if let Some(v) = self.vols.get(&sid).map(|v| v.clone()) {
            let device = self.shared.devices.get(&sid).map(|d| d.clone());
            let msg = Msg::Volunteer {
                sid,
                v: Some(v),
                device,
            };
            self.post_live(group, kind, channel, msg);
        }
    }

    /// Whether the channel's gate is on, as `on_gate` last told.
    pub fn gated(&self, channel: ChannelId) -> bool {
        self.shared.gated.contains(&channel)
    }

    /// The device a session signed in with (a device-key sign-in): the keyholder entries it
    /// makes are that device's, so removing the device from its account removes them.
    pub fn set_device(&self, sid: UserId, device: Vec<u8>) {
        self.shared.devices.insert(sid, device);
    }

    fn leave_channel(&self, channel: ChannelId, sid: UserId, cause: u8) {
        let Some(id) = self.by_channel.get(&channel).map(|g| g.clone()) else {
            return;
        };
        if let Some(mut f) = self.follows.get_mut(&sid) {
            f.remove(&id);
        }
        self.post(&id, Msg::Leave { sid, cause }, 0, true);
    }

    pub fn on_unfollow(&self, channel: ChannelId, sid: UserId) {
        self.leave_channel(channel, sid, group::cause::LEAVE);
    }

    /// A kick, voice kick or eject from `channel`, with its `cause`.
    pub fn on_kick(&self, channel: ChannelId, sid: UserId, cause: u8) {
        self.leave_channel(channel, sid, cause);
    }

    /// The connection ended: it leaves every group, its volunteering ends.
    pub fn on_session_end(&self, sid: UserId) {
        self.vols.remove(&sid);
        self.shared.devices.remove(&sid);
        if let Some((_, groups)) = self.follows.remove(&sid) {
            for id in groups {
                self.post(
                    &id,
                    Msg::Leave {
                        sid,
                        cause: group::cause::DISCONNECT,
                    },
                    0,
                    true,
                );
            }
        }
        // Its open commits are let go by each group's `Leave`
        self.shared.conns.remove(&sid);
        self.shared.accounts.remove(&sid);
        self.shared.lane.remove(&sid);
    }

    /// The channel's gate turned on or off (or went with its channel): kept for the group's
    /// next start, and told to the live one.
    pub fn on_gate(&self, channel: ChannelId, gated: bool) {
        if gated {
            self.shared.gated.insert(channel);
        } else {
            self.shared.gated.remove(&channel);
        }
        if let Some(id) = self.by_channel.get(&channel).map(|g| g.clone()) {
            self.post(&id, Msg::Gate { gated }, 0, true);
        }
    }

    /// The channel's group id moved (anonymous or `hide_members` flip, `refresh_log`):
    /// the old group stops (an `r:` one is gone, a `c:` one is frozen in its store); the
    /// new one starts with no keyring; back to a stored `c:` group, a new generation: its
    /// actor is told before any follower comes back (started if it was not; one a hook
    /// started meanwhile runs on), and keeps that in its store for a start after a restart
    /// (`moved_back`). Followers follow again under the new id.
    pub fn on_group_moved(&self, channel: ChannelId, old: &str, new: &str) {
        self.retire(old);
        self.by_channel.insert(channel, new.to_string());
        for mut f in self.follows.iter_mut() {
            f.remove(old);
        }
        if new.starts_with("c:") && new != old {
            self.post_live(new, GroupKind::Text, channel, Msg::MovedBack);
        }
    }

    /// The channel is deleted: its group stops as a moved one does, and the channel names
    /// it no more and keeps no gate, so a hook that starts the group again (its rows outlive
    /// the channel) takes no channel that is gone. A stored group starts a new generation if
    /// it comes back (its conversation in a new channel): kept in its store, with no actor
    /// started (a purge may be taking its rows).
    pub fn on_channel_gone(&self, channel: ChannelId, id: &str) {
        self.retire(id);
        for mut f in self.follows.iter_mut() {
            f.remove(id);
        }
        self.by_channel.remove(&channel);
        self.shared.gated.remove(&channel);
        if let (true, Some(db)) = (id.starts_with("c:"), self.shared.db.get()) {
            self.shared.gone.insert(id.to_string());
            let (db, grp) = (db.clone(), id.to_string());
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    if let Err(e) = crate::tables::set_moved_back(&db.db, &grp).await {
                        warn!(group = %grp, "keeping that the channel went failed: {e}");
                    }
                });
            }
        }
    }

    /// A conversation is purged: its group stops (K2 deletes its rows in batches).
    pub fn on_purge(&self, conv: &str) {
        self.retire(&stored_id(conv));
    }

    /// Stops group `id`'s actor; what a memory group held is gone with it.
    fn retire(&self, id: &str) {
        if let Some((_, h)) = self.shared.map.remove(id) {
            h.stop.notify_one();
        }
    }

    // ── Hooks (K2: the accounts paths) ───────────────────────────────────
    //
    // With the switch off each returns at once: the database is attached for kept reads
    // alone (1h), so no group starts and no gk table is written.

    /// An account that keeps a channel's history is seated eagerly in its stored group
    /// (plan 2d), with its published seat keys. `ik`: its identity key, raw.
    pub async fn on_log_join(&self, conv: &str, account: [u8; 16], ik: [u8; 32]) {
        if !self.on {
            return;
        }
        let id = stored_id(conv);
        let Some(joiner) = self.account_joiner(account, ik).await else {
            return;
        };
        if let Some(db) = self.shared.db.get() {
            ask_eager(db, &id, &[joiner.seat], self.now()).await;
        }
        let channel = self.channel_of(&id);
        self.post_live(
            &id,
            GroupKind::Text,
            channel,
            Msg::Eager { joiner, account },
        );
    }

    /// Every seat of `account` in a stored conversation's group exits (its membership went:
    /// `ask_exit`, then `exit_from_log`). The relay's own paths ask before the membership row
    /// goes and post after (`log::leave`, `leave_log`, `log_keep_only`); tests take both at once.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn on_log_leave(&self, conv: &str, account: [u8; 16], cause: u8) {
        let at = self.ask_exit(conv, &[account], cause).await;
        self.exit_from_log(conv, vec![account], cause, at);
    }

    /// The exit of `accounts`' seats in a stored conversation's group, asked in the store
    /// ahead of its actor (dive 4 F7): kept until what the exit enters is written, so a stop
    /// before then (a crash, an actor still loading, a drain that ran out) still exits them at
    /// the group's next start. When it was asked; `None` when it was not (the switch off, no
    /// database, or the write failed: said, and the exit goes to the live group all the same).
    pub async fn ask_exit(&self, conv: &str, accounts: &[[u8; 16]], cause: u8) -> Option<u64> {
        let db = self
            .shared
            .db
            .get()
            .filter(|_| self.on && !accounts.is_empty())?;
        let (grp, at) = (stored_id(conv), self.now());
        match crate::tables::put_exit_asks(&db.db, &grp, accounts, cause, at).await {
            Ok(()) => Some(at),
            Err(e) => {
                warn!(group = %grp, "keeping exits asked failed: {e}");
                None
            }
        }
    }

    /// Every seat of `accounts` in a stored conversation's group exits with `cause` (a log
    /// leave, a gate, a new password), `at` its ask (`ask_exit`): one message however many
    /// accounts, taken in one walk of the group.
    pub fn exit_from_log(&self, conv: &str, accounts: Vec<[u8; 16]>, cause: u8, at: Option<u64>) {
        if !self.on || accounts.is_empty() {
            return;
        }
        let id = stored_id(conv);
        let channel = self.channel_of(&id);
        let msg = Msg::AskedExit {
            accounts,
            cause,
            at,
            exit: true,
        };
        self.post_live(&id, GroupKind::Text, channel, msg);
    }

    /// The exit asked of an account that keeps no log of the conversation (`ask_exit`), as it
    /// left the channel or was kicked: its session's own `Leave` went to the group first, and
    /// the group exits the account's seats unless another session of it holds one there (its
    /// other device, as `GroupState::leave` keeps it), then settles the ask.
    pub fn exit_unless_held(&self, conv: &str, account: [u8; 16], cause: u8, at: u64) {
        if !self.on {
            return;
        }
        let id = stored_id(conv);
        let channel = self.channel_of(&id);
        let msg = Msg::AskedExit {
            accounts: vec![account],
            cause,
            at: Some(at),
            exit: false,
        };
        self.post_live(&id, GroupKind::Text, channel, msg);
    }

    /// A ban, identity reset or account deletion: its seats exit everywhere, online or not,
    /// and its keyholder entries go (each group it sits in or holds keys of).
    pub async fn on_account_gone(&self, account: [u8; 16], cause: u8) {
        if !self.on {
            return;
        }
        // Its sessions from before a reset volunteer no more, in no group they follow later
        // (`GroupState::account_exit`)
        if cause == group::cause::RESET {
            self.vols
                .retain(|_, v| v.m != voipc_crypto::group_key::MemberId::Account(account));
        }
        let mut ids: HashSet<String> = self.shared.map.iter().map(|h| h.key().clone()).collect();
        if let Some(db) = self.shared.db.get() {
            if let Ok(seats) = crate::tables::seats_of_account(&db.db, &account).await {
                ids.extend(seats.into_iter().map(|(grp, _, _)| grp));
            }
            let m = voipc_crypto::group_key::MemberId::Account(account).seat_id();
            if let Ok(rows) = crate::tables::holders_of(&db.db, &m, None).await {
                ids.extend(rows.into_iter().map(|(grp, _)| grp));
            }
        }
        for id in ids {
            let channel = self.channel_of(&id);
            self.post_live(
                &id,
                store_kind(&id),
                channel,
                Msg::AccountExit { account, cause },
            );
        }
    }

    /// A seat-key rotation (`SeatKeysPublish` with a higher `n`): in each group where an
    /// old seat of the account sits, it exits and the new seat is queued eagerly.
    pub async fn on_seat_keys(&self, account: [u8; 16], pair: Pair, ik: [u8; 32]) {
        let Some(db) = self.shared.db.get().filter(|_| self.on) else {
            return;
        };
        let Ok(seats) = crate::tables::seats_of_account(&db.db, &account).await else {
            return;
        };
        let new = pair
            .keys
            .seat(voipc_crypto::group_key::MemberId::Account(account));
        let joiner = Joiner {
            seat: new,
            ik,
            keys: pair.keys,
            endorsement: pair.endorsement,
            returning: false,
        };
        let groups: HashSet<String> = seats
            .iter()
            .filter(|(_, _, s)| s.seat != seat_record(&new))
            .map(|(grp, _, _)| grp.clone())
            .collect();
        // `EpochReseated{n, left}` as each group seats the new seat, `left = 0` at the end
        // (at once with none): the device drops its old seat keys then, not after 7 days
        let n = joiner.endorsement.n;
        if groups.is_empty() {
            self.shared.reseat.remove(&account);
            self.shared.reseated(&account, n, 0);
        } else {
            self.shared.reseat.insert(
                account,
                Reseat {
                    n,
                    seat: new,
                    left: groups.clone(),
                },
            );
            self.shared.reseated(&account, n, groups.len() as u32);
        }
        // A live memory group's old seat exits too (plan 2d "Rotation": in each group where
        // the old seat sits), so no seat sits whose keys no seed welcome can reach
        for h in self.shared.map.iter() {
            if h.kind == GroupKind::Text && !h.store.stored() {
                let _ = queue(
                    &self.shared,
                    h.value(),
                    (Msg::Rotated { account, keep: new }, 0),
                );
            }
        }
        // Where the new seat sits already (the same keys again, above keys another holder of
        // the account's identity published): nothing exits it, so the seats it went above,
        // still waiting there, go (RV q8-q11). A seat waits only in a live group
        let again: HashSet<&String> = seats
            .iter()
            .filter(|(_, _, s)| s.seat == seat_record(&new))
            .map(|(grp, _, _)| grp)
            .collect();
        for id in again {
            let _ = send_current(&self.shared, id, Msg::Supersede { account, n });
        }
        for id in &groups {
            ask_eager(db, id, &[new], self.now()).await;
            let channel = self.channel_of(id);
            let exit = Msg::AccountExit {
                account,
                cause: group::cause::ROTATION,
            };
            self.post_live(id, GroupKind::Text, channel, exit);
            let eager = Msg::Eager {
                joiner: joiner.clone(),
                account,
            };
            self.post_live(id, GroupKind::Text, channel, eager);
        }
        // Its keyholder entries are measured against this counter from now (removal after
        // seven days below it, plan 2d): every live group, and each stored one it holds keys of
        let since = self.now();
        let mut kh: HashSet<String> = self.shared.map.iter().map(|h| h.key().clone()).collect();
        let m = voipc_crypto::group_key::MemberId::Account(account).seat_id();
        if let Ok(rows) = crate::tables::holders_of(&db.db, &m, None).await {
            kh.extend(rows.into_iter().map(|(grp, _)| grp));
        }
        for id in kh {
            let channel = self.channel_of(&id);
            let msg = Msg::Counter { account, n, since };
            self.post_live(&id, store_kind(&id), channel, msg);
        }
        // Eager seats in every stored group of its conversations it has no seat in (plan 2d:
        // an account's first `SeatKeysPublish`), a page of conversations at a time
        let seated: HashSet<String> = seats.iter().map(|(grp, _, _)| grp.clone()).collect();
        let mut after: Option<String> = None;
        loop {
            let page =
                match store::member_convs(&db.db, &account, after.as_deref(), EAGER_PAGE).await {
                    Ok(p) => p,
                    Err(e) => {
                        warn!("reading an account's conversations failed: {e}");
                        break;
                    }
                };
            let n_page = page.len();
            for conv in page {
                let id = stored_id(&conv);
                after = Some(conv);
                if seated.contains(&id) || groups.contains(&id) {
                    continue;
                }
                let stored = self.get(&id).is_some()
                    || crate::tables::group(&db.db, &id)
                        .await
                        .is_ok_and(|g| g.is_some());
                if !stored {
                    continue;
                }
                ask_eager(db, &id, &[new], self.now()).await;
                let channel = self.channel_of(&id);
                // No seat here: the seats it went above may wait here still
                self.post_live(&id, GroupKind::Text, channel, Msg::Supersede { account, n });
                let eager = Msg::Eager {
                    joiner: joiner.clone(),
                    account,
                };
                self.post_live(&id, GroupKind::Text, channel, eager);
            }
            if n_page < EAGER_PAGE as usize {
                break;
            }
        }
    }

    /// A device removed from `account` (`DeviceForget`): the keyholder entries it made are
    /// proposed for removal (plan 2d), in every live group and each stored group where the
    /// database names that device for one.
    pub async fn on_device_removed(&self, account: [u8; 16], device: &[u8]) {
        if !self.on {
            return;
        }
        let mut ids: HashSet<String> = self.shared.map.iter().map(|h| h.key().clone()).collect();
        if let Some(db) = self.shared.db.get() {
            let m = voipc_crypto::group_key::MemberId::Account(account).seat_id();
            // Marked in the store first (dive 4 F6): a stop before a group's actor takes the
            // message still proposes the removal at its next start
            if let Err(e) = crate::tables::force_device_holders(&db.db, &m, device).await {
                warn!("marking a removed device's keyholder entries failed: {e}");
            }
            if let Ok(rows) = crate::tables::holders_of(&db.db, &m, Some(device)).await {
                ids.extend(rows.into_iter().map(|(grp, _)| grp));
            }
        }
        for id in ids {
            let channel = self.channel_of(&id);
            let msg = Msg::DeviceRemoved {
                account,
                device: device.to_vec(),
            };
            self.post_live(&id, store_kind(&id), channel, msg);
        }
    }

    fn channel_of(&self, id: &str) -> ChannelId {
        self.by_channel
            .iter()
            .find(|e| e.value() == id)
            .map_or(0, |e| *e.key())
    }

    async fn account_joiner(&self, account: [u8; 16], ik: [u8; 32]) -> Option<Joiner> {
        let pair = self.account_pair(account).await?;
        Some(Joiner {
            seat: pair
                .keys
                .seat(voipc_crypto::group_key::MemberId::Account(account)),
            ik,
            keys: pair.keys,
            endorsement: pair.endorsement,
            returning: false,
        })
    }

    /// An account's published seat keys (origin 0x01), as a pair.
    pub async fn account_pair(&self, account: [u8; 16]) -> Option<Pair> {
        let db = self.shared.db.get()?;
        let k = crate::tables::seat_keys(&db.db, &account).await.ok()??;
        let wire = voipc_protocol::gk::EndorsedPair {
            origin: voipc_protocol::gk::origin::VAULT_SEAT,
            u: 0,
            kem: k.kem,
            dh: k.dh,
            n: k.n,
            made: k.made,
            sig: k.sig,
        };
        voipc_crypto::group_key::wire::pair(&wire, voipc_protocol::gk::GkMember::Account(account))
            .ok()
    }

    // ── What other slices read ───────────────────────────────────────────

    /// The keyholders that made live rows to `seat` (C4 `RowMakers`).
    pub async fn row_makers(&self, group: &str, gen: &[u8; 16], seat: &SeatRef) -> Vec<RowMaker> {
        let Some(db) = self.shared.db.get() else {
            return vec![];
        };
        let rows = crate::tables::rows_of_seat(&db.db, group, gen, &seat_record(seat))
            .await
            .unwrap_or_default();
        rows.into_iter()
            .filter_map(|r| {
                let mut m = [0u8; 49];
                m.copy_from_slice(&r.maker);
                Some(RowMaker {
                    from: maker_ref(&m)?.into(),
                    s: r.s,
                    b: r.b,
                    v: r.v,
                })
            })
            .collect()
    }

    /// One row per live group, for `AdminLoad` (R2 picks which to show, 2j): `mem_bytes`
    /// as its actor last counted, `db_bytes` as the last sweep did (stored groups).
    pub fn stats(&self) -> Vec<GroupLoad> {
        self.shared
            .map
            .iter()
            .map(|h| {
                let mut s = h.stats.lock().unwrap_or_else(|e| e.into_inner()).clone();
                s.db_bytes = self.shared.db_bytes.get(h.key()).map_or(0, |b| *b);
                s
            })
            .collect()
    }

    /// The admin warnings of the live groups (plan 2j): each kind at most once in 10
    /// minutes, logged at warn when raised, as `(channel, "#<channel id>: <what>")`. R2's
    /// Load lists them with its warnings and shows the groups they name.
    pub fn warnings(&self) -> Vec<(ChannelId, String)> {
        let mut out = vec![];
        for h in self.shared.map.iter() {
            let channel = h.stats.lock().unwrap_or_else(|e| e.into_inner()).channel_id;
            for w in h.warnings.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                out.push((channel, format!("#{channel}: {w}")));
            }
        }
        out
    }

    /// One `at` entry's answer for member `m` of stored group `group` (C4, plan 2d), from
    /// the database: `None` when it is not to be had (an `r:` group, material swept, no seat
    /// of `m` then). `have`: the member's floor, whose `kh` the keyholder links lead back
    /// from.
    pub async fn past_epoch(
        &self,
        group: &str,
        m: voipc_crypto::group_key::MemberId,
        at: EpochRef,
        have: Option<&FloorRef>,
    ) -> Option<voipc_protocol::gk::InPiece> {
        if !group.starts_with("c:") {
            return None;
        }
        let db = self.shared.db.get()?;
        let anchor = have.filter(|f| f.gen == at.gen).map(|f| f.kh);
        match store::past(&db.db, group, m, at, anchor).await {
            Ok(p) => p,
            Err(e) => {
                warn!(group, "reading a past epoch failed: {e}");
                None
            }
        }
    }

    /// An account's self-rows and history rows (`SelfRowsList`, §3.11), every group,
    /// generation and seed: at most `limit` (≤ 256) after `after`, the `next` of the page
    /// before; with the next page's `after` while more remain.
    pub async fn rows_of(
        &self,
        account: [u8; 16],
        after: Option<&[u8]>,
        limit: u16,
    ) -> (Vec<voipc_protocol::gk::SelfRowIn>, Option<Vec<u8>>) {
        let Some(db) = self.shared.db.get() else {
            return (vec![], None);
        };
        store::rows_of(&db.db, &account, after, limit.min(256))
            .await
            .unwrap_or_else(|e| {
                warn!("reading an account's self-rows failed: {e}");
                (vec![], None)
            })
    }

    /// Whether a post under `(gen, epoch)` of `group` may go out now (rule 1f.1).
    pub fn post_ok(&self, group: &str, gen: &[u8; 16], epoch: u32) -> bool {
        self.get(group).is_some_and(|h| {
            h.head
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|v| v.post_ok(gen, epoch, self.now()))
        })
    }
}

fn maker_ref(m: &[u8; 49]) -> Option<voipc_crypto::group_key::commit::HolderRef> {
    let rec: [u8; 33] = {
        let mut r = [0u8; 33];
        r[..17].copy_from_slice(&m[..17]);
        r
    };
    Some(voipc_crypto::group_key::commit::HolderRef {
        m: store::seat_of(&rec)?.m,
        kx: m[17..].try_into().ok()?,
    })
}

fn store_kind(id: &str) -> GroupKind {
    if id.starts_with("c:") {
        GroupKind::Text
    } else {
        GroupKind::Voice
    }
}

// ── The actor ─────────────────────────────────────────────────────────────

/// Queues each session's frames whole, under the group's send lock; a failed send stops
/// that sequence (1e). `false` when one did not go whole.
fn deliver(shared: &Shared, h: &Handle, out: Vec<Out>) -> bool {
    if out.is_empty() {
        return true;
    }
    let _one = h.send.lock().unwrap_or_else(|e| e.into_inner());
    queue_all(shared, out)
}

/// One answer built from `snap`, queued whole unless the snapshot moved meanwhile (`None`):
/// the actor publishes a new one before it queues the new header's pushes, so an answer
/// from the old one is never queued after them (a member would take the push, then meet
/// the old head below its floor).
fn deliver_from(shared: &Shared, h: &Handle, snap: &Arc<HeadSnapshot>, out: Out) -> Option<bool> {
    let _one = h.send.lock().unwrap_or_else(|e| e.into_inner());
    let now = h.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
    if !now.is_some_and(|x| Arc::ptr_eq(&x, snap)) {
        return None;
    }
    Some(queue_all(shared, vec![out]))
}

/// Under the send lock: each session's frames in order, a failed send ending its sequence.
fn queue_all(shared: &Shared, out: Vec<Out>) -> bool {
    let mut whole = true;
    for Out(sid, frames) in out {
        let Some(tx) = shared.conns.get(&sid).map(|t| t.clone()) else {
            whole = false;
            continue;
        };
        for f in &frames {
            if voipc_relay_control::send_msg(&tx, f).is_err() {
                whole = false;
                break;
            }
        }
    }
    whole
}

/// Publishes the snapshot fetches outside the actor are answered from, who is seated and
/// who holds keys: before the actor queues a new head's pushes, so no answer from the old
/// snapshot follows them (`deliver_from`).
fn publish_snap(h: &Handle, g: &GroupState) {
    let snap = g.snapshot().map(Arc::new);
    *h.snap.write().unwrap_or_else(|e| e.into_inner()) = snap;
    h.seated.clear();
    for (sid, seat) in g.seated_sids() {
        h.seated.insert(sid, seat);
    }
    h.keyholders.clear();
    for v in g.holders.online(&g.vols) {
        h.keyholders.insert(v.sid);
    }
}

/// Publishes the Load row, and the head view last, after the pushes were queued (1f.4).
fn publish(h: &Handle, g: &GroupState, now: u64) {
    {
        let mut s = h.stats.lock().unwrap_or_else(|e| e.into_inner());
        s.seats = g.seats.len() as u32;
        s.keyholders = g.holders.set.len() as u32;
        s.keyholders_online = h.keyholders.len() as u32;
        s.last_commit_secs = if g.last_commit == 0 {
            0
        } else {
            (now.saturating_sub(g.last_commit) / 1000) as u32
        };
        s.joins_waiting = g.joins.len() as u32;
        s.exits_waiting = g.exits.waiting() as u32;
        s.missed_deadlines = g.missed_total;
        s.mem_bytes = g.mem_bytes() + h.store.mem_bytes();
    }
    *h.warnings.lock().unwrap_or_else(|e| e.into_inner()) = g.warnings(now);
    *h.head.write().unwrap_or_else(|e| e.into_inner()) = g.head_view();
}

/// One session's entries in what is read outside the actor.
fn touch(h: &Handle, g: &GroupState, sid: UserId) {
    match g.seat_of(sid) {
        Some(seat) if g.head.is_some() && !g.new_gen => {
            h.seated.insert(sid, seat);
        }
        _ => {
            h.seated.remove(&sid);
        }
    }
    if g.is_keyholder(sid) {
        h.keyholders.insert(sid);
    } else {
        h.keyholders.remove(&sid);
    }
}

/// What an answer sent that its connection remembers once it is queued: the `kh` header's
/// digest, and that it carried the seat's keying; and what the group learns of the seat:
/// it was used, and it is behind a running roll with no seed welcome stored.
struct Sent {
    kh: Option<[u8; 32]>,
    keyed: bool,
    behind: bool,
    gen: [u8; 16],
    /// The seed of the seed welcome it carried.
    seed: Option<u32>,
}

fn took(shared: &Shared, h: &Handle, sid: UserId, seat: &SeatRef, s: Sent) {
    if let Some(d) = s.kh {
        h.kh_sent.insert(sid, d);
    }
    if s.keyed {
        h.keyed.insert(sid);
    }
    if s.behind {
        send_current(shared, &h.id, Msg::SeedWanted { seat: *seat });
    }
    if let Some(x) = s.seed {
        h.store.seed_sent(seat, x);
    }
    used(shared, h, s.gen, seat);
}

/// A stored group's seat was used (a fetch answered, a post): its `last_use` moves at the
/// daily write (plan 2d, at most once a day per seat).
fn used(shared: &Shared, h: &Handle, gen: [u8; 16], seat: &SeatRef) {
    if h.store.stored() {
        shared
            .used
            .entry(h.id.clone())
            .or_default()
            .insert((gen, seat_record(seat)));
    }
}

/// A seated session's answer (2d "Fetch"): the head since `have`, its leaf, path and seal,
/// its keying on the connection's first answer and whenever its version moved since `have`
/// (with the account's self-rows when the base is a row: a new connection lost `s_m`), a
/// seed welcome waiting.
async fn answer(
    h: &Handle,
    snap: &HeadSnapshot,
    sid: UserId,
    seat: &SeatRef,
    have: Option<&FloorRef>,
    own_join: bool,
) -> (Vec<ServerMessage>, Sent) {
    let kh_sent = h.kh_sent.get(&sid).map(|d| *d);
    let keyholder = h.keyholders.contains(&sid);
    let mut p = snap.head_piece(have, kh_sent, keyholder);
    let kh = p.kh.as_ref().and(have).map(|f| f.kh);
    snap.seat_piece(seat, &mut p);
    if own_join {
        p.own_join = Some(header_in(&snap.head));
    }
    let gen = snap.gen();
    let first = !h.keyed.contains(&sid);
    let keyed = own_join || first || snap.moved_since(seat, have);
    if keyed {
        let base = match snap.base_of(seat) {
            Some(at) => h.store.base(&h.id, &gen, seat, at).await,
            None => None,
        };
        if let Some((s, _, false, _)) = &base {
            p.self_rows = h.store.self_rows(&h.id, &gen, seat, *s).await;
        }
        p.seat = snap.keying(seat, base);
    }
    // The seed welcome under the seed of the row it is keyed by (a connection that never
    // took it, a seat offline through a roll, §5.6), else a running roll's
    let hd = snap.head.header();
    let row_seed = p.seat.as_ref().filter(|k| k.row.is_some()).map(|k| k.s);
    if let Some(s) = row_seed {
        p.seed_welcome = h.store.seed_welcome(&h.id, &gen, seat, s).await;
    }
    // Pages go on past a roll that ended at its 24 h with seats behind (§5.6)
    let rolls = hd.seed_floor < hd.seed || snap.left_behind;
    // A row under an older seed with no self-row opens only by that seed's welcome (a seat
    // no device opened its welcome of, back while a roll runs): it goes, and the head seed's
    // comes with a later answer. Else the member takes no key until its bucket is re-keyed
    // under the head seed, up to an hour (dive 3 P3)
    let only =
        row_seed.is_some_and(|s| s < hd.seed) && p.seed_welcome.is_some() && p.self_rows.is_empty();
    if rolls && !only && p.seed_welcome.as_ref().is_none_or(|w| w.s != hd.seed) {
        p.seed_welcome = h
            .store
            .seed_welcome(&h.id, &gen, seat, hd.seed)
            .await
            .or(p.seed_welcome);
    }
    let behind = rolls && p.seed_welcome.as_ref().is_none_or(|w| w.s < hd.seed);
    let sent = Sent {
        kh,
        keyed,
        behind,
        gen,
        seed: p.seed_welcome.as_ref().map(|w| w.s),
    };
    (push::epoch_in(&h.id, p), sent)
}

/// The group as the store holds it. A read that failed is no reason for a new generation
/// (§5.7 names those): the load is tried again from the state the group started with, with
/// a growing wait, while what comes in waits in the inbox (dive 4 F4). `None`: stopped.
pub async fn load_retrying(
    store: &Store,
    g: GroupState,
    clock: Clock,
    stop: &tokio::sync::Notify,
) -> Option<GroupState> {
    let blank = |g: &GroupState| {
        let mut b = GroupState::new(g.id.clone(), g.kind, g.stored, g.caps.clone());
        b.new_gen = g.new_gen;
        b.kept_seats = g.kept_seats;
        b.gate = g.gate;
        b
    };
    let start = blank(&g);
    let mut g = g;
    let mut wait = LOAD_RETRY_MS;
    loop {
        match store.load(&mut g).await {
            Ok(()) => return Some(g),
            Err(e) => {
                warn!(group = %g.id, "loading the group failed, trying again in {wait} ms: {e}")
            }
        }
        g = blank(&start);
        tokio::select! {
            _ = stop.notified() => return None,
            _ = tokio::time::sleep_until(clock.at(clock.now() + wait)) => {}
        }
        wait = (wait * 2).min(LOAD_RETRY_MOST_MS);
    }
}

async fn actor(
    shared: Arc<Shared>,
    mut h: Arc<Handle>,
    mut rx: mpsc::UnboundedReceiver<(Msg, usize)>,
    g: GroupState,
) {
    let clock = shared.clock;
    let Some(loaded) = load_retrying(&h.store, g, clock, &h.stop).await else {
        #[cfg(any(test, feature = "test-support"))]
        drop_inbox(&shared, &mut rx);
        return;
    };
    let mut g = loaded;
    let mut out = vec![];
    let now = clock.now();
    g.restarted(now, clock.started());
    let conns: Vec<SeatRef> = g.seats.keys().filter(|s| s.m.is_conn()).copied().collect();
    for s in conns {
        g.exit(s, group::cause::RESTART, now, &mut out);
    }
    // Exit asks whose exits wait to be written, and the first exit whose write failed: both
    // carried from turn to turn until the database takes them (dive 4 F7, F2)
    let store::Reconciled {
        mut unwritten,
        asks: mut exit_asks,
    } = h.store.reconcile(&mut g, now, &mut out).await;
    // A new start's eager pages that a stop cut off go on from where they stopped (review P3)
    if let Some((gen, after)) = h.store.eager_left(&g).await {
        eager_all(&shared, &h, g.kept_seats, gen, after);
    }
    publish_snap(&h, &g);
    publish(&h, &g, now);
    // The keyholder set and who of it is online, as the database last had them
    let mut kh_was = holders_now(&g);
    let mut idle_since: Option<u64> = None;
    // The snapshot and the seated map are rebuilt when the head moves; one session's
    // entry when only it changed (a 100k join storm is not 100k rebuilds)
    let mut was = g.head.as_ref().map(|x| x.sh.d());
    let mut ticked = 0;
    loop {
        #[cfg(any(test, feature = "test-support"))]
        {
            g.refresh_held = shared.refresh_held.load(Ordering::Relaxed);
        }
        let wake = g.wake(ticked);
        let idle_at = idle_since.map(|t| t + shared.idle_ms());
        let next = [wake, idle_at].into_iter().flatten().min();
        let msg = tokio::select! {
            _ = h.stop.notified() => {
                #[cfg(any(test, feature = "test-support"))]
                drop_inbox(&shared, &mut rx);
                return;
            }
            m = rx.recv() => match m {
                Some((m, charge)) => {
                    h.inbox.fetch_sub(charge, Ordering::Relaxed);
                    if let Msg::Commit { sid, bytes, .. } | Msg::Welcomes { sid, bytes, .. } = &m {
                        shared.lane_free(*sid, *bytes);
                    }
                    Some(m)
                }
                None => return,
            },
            _ = async {
                match next {
                    Some(t) => tokio::time::sleep_until(clock.at(t)).await,
                    None => std::future::pending().await,
                }
            } => None,
        };
        // The turn's work: the message's from when it was queued, a timer's from now
        let _turn = match msg {
            Some(_) => Busy::taken(&shared),
            None => Busy::start(&shared),
        };
        let now = clock.now();
        let mark = g.due_mark();
        let exits_from = g.exits.next;
        let mut answers: Vec<(UserId, SeatRef, Option<FloorRef>, bool)> = vec![];
        // Eager seats seated, refused or dropped in this turn: their asks go once its pushes
        // are out (a stop before that leaves the ask to the next start, which drops it)
        let mut settled: Vec<SeatRef> = vec![];
        let touched = match &msg {
            Some(
                Msg::Fetch { sid, .. }
                | Msg::Leave { sid, .. }
                | Msg::Volunteer { sid, .. }
                | Msg::Follow { sid, .. },
            ) => Some(*sid),
            _ => None,
        };
        // Many sessions' seats may move: an account's exit, a voice room's seats named anew
        let named = (g.anonymous, g.gate);
        let mut all = matches!(
            msg,
            Some(Msg::AccountExit { .. } | Msg::AskedExit { .. } | Msg::MovedBack)
        );
        let mut flushed = None;
        match msg {
            None => {
                g.tick(now, &mut out);
                ticked = now;
            }
            Some(Msg::Flush { ack }) => flushed = Some(ack),
            Some(m) => {
                let (o, a, s) = (&mut out, &mut answers, &mut settled);
                handle_msg(&shared, &h, &mut g, m, now, o, a, s, &mut exit_asks).await
            }
        }
        if let Some(t) = g.unsure_due(now) {
            settle_unsure(
                &shared,
                &h,
                &mut g,
                t,
                now,
                &mut out,
                &mut answers,
                &mut settled,
            )
            .await;
        }
        all |= (g.anonymous, g.gate) != named;
        // The turn's exits, and any a failed write left, from the first not written
        if g.exits.next != exits_from || unwritten.is_some() {
            let from = unwritten.map_or(exits_from, |u| u.min(exits_from));
            unwritten = (!h.store.exits_entered(&h.id, &g, from, now).await).then_some(from);
        }
        // A seed-welcome page, with the KEM keys of its seats (plan 2d "Seed rolls")
        if let Some(want) = g.page_wanted(now) {
            let (keyed, gone) = page_keys(&shared, &g, &want).await;
            g.ask_page(keyed, gone, now, &mut out);
        }
        // The keyholder entries, their pairs, when each was last online and a removal
        // proposed outright outlive a restart (2i, dive 4 F6): written when one changes
        let kh_now = holders_now(&g);
        if kh_now != kh_was && h.store.put_holders(&g, now).await {
            kh_was = kh_now;
        }
        // Before the dues go out: a keyholder's first part may come back at once
        let page = g.page.as_ref().map(|p| p.sid);
        h.asked
            .retain(|s| g.dues.iter().any(|d| d.sid == *s) || page == Some(*s));
        for d in &g.dues {
            h.asked.insert(d.sid);
        }
        if let Some(s) = page {
            h.asked.insert(s);
        }
        let head = g.head.as_ref().map(|x| x.sh.d());
        if head != was || all {
            publish_snap(&h, &g);
        }
        g.sent_at(mark, now, clock.now());
        deliver(&shared, &h, std::mem::take(&mut out));
        publish(&h, &g, now);
        was = head;
        if let Some(sid) = touched {
            touch(&h, &g, sid);
        }
        answer_all(&shared, &h, answers).await;
        if !settled.is_empty() {
            h.store.eager_settled(&h.id, &settled).await;
        }
        settle_exits(&h, &g, &mut exit_asks, unwritten).await;
        // Everything before it is handled and written (`Groups::drain`)
        if let Some(ack) = flushed {
            let _ = ack.send(());
        }
        if g.idle() {
            let since = *idle_since.get_or_insert(now);
            // What is queued is read first: the stop takes only what came in meanwhile
            if now >= since + shared.idle_ms() && rx.is_empty() {
                #[cfg(any(test, feature = "test-support"))]
                shared.at_idle_gate().await;
                let Some((next, next_rx)) = stop_idle(&shared, &h, &mut rx) else {
                    #[cfg(any(test, feature = "test-support"))]
                    drop_inbox(&shared, &mut rx);
                    return;
                };
                (h, rx) = (next, next_rx);
            }
        } else {
            idle_since = None;
        }
    }
}

/// Exit asks (account, when asked) whose exits are all written go: none waits for a write that
/// failed (`unwritten`), and no seat of the account exits only once a due out lands
/// (`exit_late`, memory alone). The rest wait for a later turn, as do those whose delete
/// failed.
async fn settle_exits(
    h: &Handle,
    g: &GroupState,
    asks: &mut Vec<([u8; 16], u64)>,
    unwritten: Option<u64>,
) {
    if asks.is_empty() || unwritten.is_some() {
        return;
    }
    let (done, wait): (Vec<_>, Vec<_>) = asks.drain(..).partition(|(a, _)| !g.exiting_late(a));
    *asks = wait;
    if !h.store.exits_settled(&h.id, &done).await {
        asks.extend(done);
    }
}

type Answer = (UserId, SeatRef, Option<FloorRef>, bool);

/// The keyholder set, its online entries and those whose removal is proposed outright, by KX.
type HoldersNow = (Vec<[u8; 32]>, Vec<[u8; 32]>, Vec<[u8; 32]>);

fn holders_now(g: &GroupState) -> HoldersNow {
    (
        g.holders.set.iter().map(|k| k.kx).collect(),
        g.holders
            .online(&g.vols)
            .iter()
            .map(|v| v.pair.kx())
            .collect(),
        g.holders.forced.iter().map(|r| r.kx).collect(),
    )
}

/// A page's seats with their identity keys and pairs, and the seats no seed welcome can
/// reach.
type PageKeys = (Vec<(SeatRef, [u8; 32], Pair)>, Vec<(SeatRef, u8)>);

/// The identity keys and pairs of `seats` a seed-welcome page asks: an account seat's from
/// its published seat keys (`voipc_gk_seatkeys`), a connection seat's and every voice seat's
/// from its join. A seat whose keys are not found, or make another seat (rotated since), is
/// gone (cause `ROTATION`): it can never take this seed, so it exits and the roll can end
/// (plan 2d).
/// When the database read fails nobody is gone: the account seats wait for the next page.
async fn page_keys(shared: &Shared, g: &GroupState, seats: &[SeatRef]) -> PageKeys {
    // A voice seat is its connection's pair, an account's too: its keys are its join's
    let voice = g.kind == GroupKind::Voice;
    let accounts: Vec<[u8; 16]> = match voice {
        true => vec![],
        false => seats.iter().filter_map(|s| s.m.account()).collect(),
    };
    let mut read = true;
    let found = match shared.db.get() {
        Some(db) if !accounts.is_empty() => match store::seat_kems(&db.db, &accounts).await {
            Ok(f) => f,
            Err(e) => {
                warn!(group = %g.id, "reading seat keys failed: {e}");
                read = false;
                HashMap::new()
            }
        },
        _ => HashMap::new(),
    };
    let (mut keyed, mut gone) = (vec![], vec![]);
    for s in seats {
        let keys = match s.m.account() {
            Some(_) if voice => g.conn_keys.get(s),
            Some(_) if !read => continue,
            Some(a) => found.get(&a),
            None => g.conn_keys.get(s),
        };
        match keys.filter(|(_, pair)| pair.keys.seat(s.m) == *s) {
            Some((ik, pair)) => keyed.push((*s, *ik, pair.clone())),
            None => gone.push((*s, group::cause::ROTATION)),
        }
    }
    (keyed, gone)
}

/// Commit `t` is in the store: the group takes it, and what waited for it is answered.
#[allow(clippy::too_many_arguments)]
async fn commit_stored(
    shared: &Arc<Shared>,
    h: &Handle,
    g: &mut GroupState,
    t: group::Taken,
    now: u64,
    out: &mut Vec<Out>,
    answers: &mut Vec<Answer>,
    settled: &mut Vec<SeatRef>,
) {
    let dealt: Vec<SeatRef> = t
        .applied
        .seated
        .iter()
        .map(|(s, _)| *s)
        .chain(t.applied.refused.iter().map(|r| r.seat))
        .collect();
    let anew = t.applied.header.header().kind.starts_anew();
    let applied = g.apply(t, now, out);
    answers.extend(answers_after(g, applied));
    h.store.prune(g);
    if let (Some(step), Some(gen)) = (g.names.take_swept(), g.gen()) {
        h.store.names_step(&h.id, &gen, &step).await;
    }
    for s in &dealt {
        shared.reseat_done(&h.id, s);
    }
    // Eager seats seated or refused: asked no more
    settled.extend(dealt);
    if let Some(gen) = g.gen().filter(|_| anew && g.stored) {
        eager_all(shared, h, g.kept_seats, gen, None);
    }
}

/// How long one look for a commit whose answer was lost may take.
const LANDED_WAIT: Duration = Duration::from_secs(2);

/// A commit whose COMMIT had no answer, looked for in the database again: there, it is taken
/// as if its answer had just come; not there, its due is asked again. Told as failed while it
/// was there, the group stayed a head behind until the relay restarted, and every later
/// commit was refused as built on another.
#[allow(clippy::too_many_arguments)]
async fn settle_unsure(
    shared: &Arc<Shared>,
    h: &Handle,
    g: &mut GroupState,
    t: group::Taken,
    now: u64,
    out: &mut Vec<Out>,
    answers: &mut Vec<Answer>,
    settled: &mut Vec<SeatRef>,
) {
    // Sessions wait on this actor for some answers: a database that hangs holds it no longer
    match tokio::time::timeout(LANDED_WAIT, h.store.landed(&h.id, &t)).await {
        Ok(Ok(true)) => commit_stored(shared, h, g, t, now, out, answers, settled).await,
        Ok(Ok(false)) => g.commit_lost(t, now, out),
        Ok(Err(_)) | Err(_) => g.commit_unsure(t, now),
    }
}

/// Whether `seat`'s keying is gone for a new connection: a memory group keeps a welcome
/// only until it went out, rows only of re-keyed versions, and a seed welcome only until it
/// went out (2b), so a seat seated by a welcome another connection took has no base, and
/// one keyed by a row has no `s_m` to open it without its seed's welcome (no self-rows).
///
/// A stored group keeps welcomes and self-rows, but a seat seated while no device of its
/// account was there (an eager seat) has its member secret only in its Join's welcome: once
/// its bucket is re-keyed by rows, the relay keys it by a row, which opens only with that
/// secret. With no seed welcome under the row's seed and no self-row of the account, the seat
/// is seated again: the new Join's welcome carries the same secret (it is the seed's and the
/// seat's), and the rows made meanwhile open with it (dive 3 F2).
async fn lost(h: &Handle, seat: &SeatRef) -> bool {
    let stored = h.store.stored();
    let snap = h.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
    let Some((snap, at)) = snap.and_then(|s| s.base_of(seat).map(|at| (s, at))) else {
        return false;
    };
    let gen = snap.gen();
    match h.store.base(&h.id, &gen, seat, at).await {
        None => !stored,
        Some((_, _, true, _)) => false,
        Some((s, _, false, _)) => {
            h.store.seed_welcome(&h.id, &gen, seat, s).await.is_none()
                && (!stored || !h.store.self_row_held(&h.id, &gen, seat, s).await)
        }
    }
}

/// The answers a taken commit owes (`apply`'s list), each from the floor its session's
/// queued fetch named, as a seated fetch's is (2d "walk+head since `have`"): one built from
/// no floor walks to the generation's start, past a same-generation floor, and the member
/// refuses it.
fn answers_after(g: &mut GroupState, applied: Vec<(UserId, bool)>) -> Vec<Answer> {
    let mut answers = vec![];
    for (sid, own_join) in applied {
        if let Some(m) = g.members.get_mut(&sid) {
            let have = m.have.take();
            if let Some(seat) = m.seat {
                answers.push((sid, seat, have, own_join));
            }
        }
    }
    answers
}

/// The actor's answers (joiners seated, fetchers it held) from the published snapshot. A
/// memory group's welcome goes once every session of its seat had its answer queued
/// whole; one not queued keeps it for the next fetch (2b).
async fn answer_all(shared: &Shared, h: &Handle, answers: Vec<Answer>) {
    if answers.is_empty() {
        return;
    }
    let snap = h.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(snap) = snap else { return };
    let mut sent: HashMap<SeatRef, bool> = HashMap::new();
    for (sid, seat, have, own_join) in answers {
        let (frames, s) = answer(h, &snap, sid, &seat, have.as_ref(), own_join).await;
        let whole = deliver(shared, h, vec![Out(sid, frames)]);
        if whole {
            took(shared, h, sid, &seat, s);
        }
        *sent.entry(seat).or_insert(true) &= whole;
    }
    for (seat, whole) in sent {
        if whole {
            h.store.welcomed(&seat);
        }
    }
}

/// Eager seats asked a page at a time (plan 2d).
const EAGER_PAGE: u32 = 256;

/// Eager seats asked of stored group `grp`, written before its actor is told and kept until
/// a Join seats them or the relay drops them (`Store::eager_settled`): a restart meanwhile,
/// or while they wait for a keyholder, asks them again (`Store::reconcile`, dive 4 F7). A
/// failed write is said (`false`); the seat is still asked of the live actor.
async fn ask_eager(db: &DbStore, grp: &str, seats: &[SeatRef], now: u64) -> bool {
    let asks = store::eager_asks(seats);
    if asks.is_empty() {
        return true;
    }
    if let Err(e) = crate::tables::put_eager(&db.db, grp, &asks, now).await {
        warn!(group = grp, "keeping eager seats asked failed: {e}");
        return false;
    }
    true
}

/// After a stored group's Genesis or Regenesis (`gen`, its new generation): every account
/// that keeps its conversation's log with published seat keys is queued eagerly, online or
/// not (plan 2d "Eager seats"), since they never send `LogJoin` again; not one whose keys the
/// relay first held more than the seat expiry and a rotation's age ago (120 days). Read a page
/// at a time off the actor, at most `kept_seats`, each page queued to it. Where the pages are
/// is kept with the group (`eager_after`, set by the start's head move), moved on once a page's
/// asks are written and cleared at the end: an actor's start after a stop that cut them goes
/// on after `from` (review P3).
fn eager_all(
    shared: &Arc<Shared>,
    h: &Handle,
    kept_seats: usize,
    gen: [u8; 16],
    from: Option<[u8; 16]>,
) {
    let Store::Db(db) = &*h.store else {
        return;
    };
    // Only accounts that signed in within the seat expiry (RV r-attackers): one gone longer
    // has seat keys first published more than the expiry and a rotation's age ago (the app
    // rotates them at a sign-in once they are that old). Its seat expired or would have, so
    // a new start must not hand it the next 90 days; it is seated again when it fetches
    let since = shared
        .clock
        .now()
        .saturating_sub((SEAT_EXPIRY_SECS + SEAT_KEYS_ROTATE_SECS) * 1000);
    let busy = Busy::start(shared);
    #[cfg(any(test, feature = "test-support"))]
    let cut = shared.eager_cut.swap(false, Ordering::Relaxed);
    let (db, shared, conv) = (db.clone(), Arc::downgrade(shared), h.id.clone());
    tokio::spawn(async move {
        let _busy = busy;
        #[cfg(any(test, feature = "test-support"))]
        if cut {
            return;
        }
        let mut after = from;
        // Whether every ask so far is written: where the pages are moves on only then, so
        // the next start reads a page whose asks were lost again
        let (mut queued, mut kept) = (0, true);
        loop {
            // The group id is its conversation's (`stored_id`), as `voipc_members` names it
            let page =
                match store::eager_page(&db.db, &conv, since, after.as_ref(), EAGER_PAGE).await {
                    Ok(p) => p,
                    Err(e) => {
                        warn!(group = %conv, "reading the eager seats failed: {e}");
                        return;
                    }
                };
            let full = page.len() == EAGER_PAGE as usize;
            queued += page.len();
            let Some(s) = shared.upgrade() else {
                return;
            };
            if let Some((a, _)) = page.last() {
                after = Some(*a);
                // Kept until seated, so a restart meanwhile asks them again (dive 4 F7)
                let seats: Vec<SeatRef> = page.iter().map(|(_, j)| j.seat).collect();
                kept &= ask_eager(&db, &conv, &seats, s.clock.now()).await;
            }
            let more = full && queued < kept_seats;
            if kept {
                let upto = if more { after.as_ref() } else { None };
                if let Err(e) = crate::tables::eager_upto(&db.db, &conv, &gen, upto).await {
                    warn!(group = %conv, "keeping where the eager seats are failed: {e}");
                    kept = false;
                }
            }
            // To the group's actor whichever handle names it now (`stop_idle`)
            if page.is_empty() || !send_current(&s, &conv, Msg::EagerMany(page)) || !more {
                return;
            }
        }
    });
}

/// Session `sid` leaves `g` with `cause` (`Msg::Leave`): the seat its leave took out of the
/// join queue unseated, whose eager ask is settled with it (review P2). An unfollow or a kick
/// of the seat's last session is an exit (§5.4): the live relay does not seat it, so neither
/// may the next start. A disconnect, or a seat another session holds, keeps the join, and the
/// ask with it.
pub fn leave(
    g: &mut GroupState,
    sid: UserId,
    cause: u8,
    now: u64,
    out: &mut Vec<Out>,
) -> Option<SeatRef> {
    let seat = g.members.get(&sid).and_then(|m| m.seat);
    g.leave(sid, cause, now, out);
    seat.filter(|s| g.stored && !g.joins.has(s) && !g.seats.contains_key(s))
}

#[allow(clippy::too_many_arguments)]
async fn handle_msg(
    shared: &Arc<Shared>,
    h: &Handle,
    g: &mut GroupState,
    m: Msg,
    now: u64,
    out: &mut Vec<Out>,
    answers: &mut Vec<(UserId, SeatRef, Option<FloorRef>, bool)>,
    settled: &mut Vec<SeatRef>,
    exit_asks: &mut Vec<([u8; 16], u64)>,
) {
    match m {
        Msg::Follow {
            sid,
            account,
            anonymous,
        } => {
            if g.kind == GroupKind::Voice {
                g.room_anonymous(anonymous, now, out);
            }
            g.follow(sid, account)
        }
        Msg::Leave { sid, cause } => {
            h.kh_sent.remove(&sid);
            h.keyed.remove(&sid);
            settled.extend(leave(g, sid, cause, now, out));
        }
        Msg::AccountExit { account, cause } => g.account_exit(&account, cause, now, out),
        Msg::AskedExit {
            accounts,
            cause,
            at,
            exit,
        } => {
            let asks: HashMap<[u8; 16], u8> = accounts.iter().map(|a| (*a, cause)).collect();
            match exit {
                true => g.accounts_exit(&asks, now, out),
                false => g.accounts_exit_unheld(&asks, now, out),
            }
            if let Some(at) = at.filter(|_| g.stored) {
                exit_asks.extend(accounts.into_iter().map(|a| (a, at)));
            }
        }
        Msg::MovedBack => {
            if g.stored && g.head.is_some() {
                h.store.moved_back(&h.id).await;
            }
            g.moved_back(now, out);
        }
        Msg::Supersede { account, n } => g.supersede(&account, n, now, out),
        Msg::Eager { joiner, account } => {
            let seat = joiner.seat;
            g.eager(joiner, account, now, out);
            if g.seats.contains_key(&seat) {
                shared.reseat_done(&h.id, &seat);
            }
            // Seated already, below a rotation or past `kept_seats`: its ask goes
            if !g.joins.has(&seat) {
                settled.push(seat);
            }
        }
        Msg::Volunteer { sid, v, device } => {
            if let Some(d) = device {
                g.devices.insert(sid, d);
            }
            g.volunteer(sid, v, now, out)
        }
        Msg::Fetch { sid, f } => {
            let have = f.have;
            let again = f.clone();
            if let Fetched::Seated(seat) = g.fetch(sid, f, now, out) {
                if !h.keyed.contains(&sid) && lost(h, &seat).await {
                    g.rejoin(sid, again, now, out);
                } else {
                    answers.push((sid, seat, have, false));
                }
            }
        }
        Msg::Commit {
            sid,
            due,
            part,
            last,
            piece,
            bytes,
        } => {
            let Some(t) = g.commit_part(sid, due, part, last, piece, bytes, now, out) else {
                return;
            };
            #[cfg(any(test, feature = "test-support"))]
            shared.stall_commit().await;
            match h.store.commit(g, &t, now).await {
                Ok(()) => commit_stored(shared, h, g, t, now, out, answers, settled).await,
                Err(Fail::Check(d)) => {
                    warn!(group = %h.id, "a commit's version ids were used: {d}");
                    g.versions_used(t, now, out);
                }
                Err(Fail::Store(e)) => {
                    warn!(group = %h.id, "storing a commit failed: {e}");
                    g.store_failed(t, now, out);
                }
                Err(Fail::Unsure(e)) => {
                    warn!(group = %h.id, "a commit's answer was lost, and the database does not say yet whether its head moved: {e}");
                    g.commit_unsure(t, now);
                }
            }
        }
        Msg::Decline { sid, due, why } => g.decline(sid, due, why, now, out),
        Msg::Resign { sid, entry } => g.resign(sid, entry, now, out),
        Msg::Replace { sid, ask } => g.replace(sid, ask, now, out),
        Msg::Lists { sid, gen, versions } => g.lists(sid, gen, &versions, out),
        Msg::Keyring { sid, gen, have } => {
            // A keyholder's own asks are refused as `COMMIT`'s, never as its fetch's, so a
            // member's live state never reads them (C3b member.rs says the same)
            let (Some(kx), Some(head)) = (g.holder_kx(sid), g.head.as_ref()) else {
                g.refuse(out, sid, refused_what::COMMIT, refused_why::NOT_MEMBER);
                return;
            };
            let hd = head.sh.header();
            if hd.gen != gen {
                g.refuse(out, sid, refused_what::COMMIT, refused_why::OLD_EPOCH);
                return;
            }
            let from = match have {
                Some((e, j)) if e == hd.epoch => j + 1,
                _ => 0,
            };
            let krk = h.store.krk(&h.id, &gen, head.kh.header().epoch, &kx).await;
            let stream = h.store.keyring(&h.id, &gen, hd.epoch, from).await;
            out.push(Out(
                sid,
                push::keyring_in(&h.id, gen, (hd.epoch, hd.join), krk, &stream),
            ));
        }
        Msg::PostBlob {
            sid,
            gen,
            epoch,
            blob,
            reply,
        } => {
            let _ = reply.send(g.post_blob(sid, gen, epoch, blob, now, out));
        }
        Msg::Blobs {
            sid,
            gen,
            epoch,
            writer,
        } => g.blobs(sid, gen, epoch, writer, out),
        Msg::Names { sid, from, to } => g.names(sid, &from, &to, out),
        Msg::FloorAhead { sid, header } => g.floor_ahead(sid, &header, now, out),
        Msg::Gate { gated } => g.set_gate(gated, now, out),
        Msg::Anonymous { anonymous } => g.room_anonymous(anonymous, now, out),
        Msg::RosterAgain { sid } => g.room_roster_again(sid, out),
        Msg::Welcomes {
            sid,
            due,
            gen,
            seed,
            welcomes,
            ..
        } => {
            let Some((by, took)) = g.take_welcomes(sid, due, gen, seed, welcomes, out) else {
                return;
            };
            if let Err(e) = h.store.seeds(&h.id, &gen, seed, &by, &took, now).await {
                warn!(group = %h.id, "storing seed welcomes failed: {e}");
                // The relay's failure: no miss for the keyholder, the page asked again
                g.page_unstored(due, now);
                return;
            }
            let mut pushed = vec![];
            g.seeded(by, seed, &took, now, &mut pushed);
            if h.store.stored() {
                out.extend(pushed);
                return;
            }
            // A memory group pushes them and keeps one only for a seat a push missed (an
            // account seat offline, a full queue): 2b, so 100k seats keep no 110 MB
            let mut whole: HashMap<SeatRef, bool> = HashMap::new();
            for o in pushed {
                let seat = g.members.get(&o.0).and_then(|m| m.seat);
                let ok = deliver(shared, h, vec![o]);
                if let Some(seat) = seat {
                    *whole.entry(seat).or_insert(true) &= ok;
                }
            }
            for (seat, ok) in whole {
                if ok {
                    h.store.seed_sent(&seat, seed);
                }
            }
        }
        Msg::SeedWanted { seat } => g.seed_wanted(seat),
        Msg::Counter { account, n, since } => g.counter(account, n, since, now, out),
        Msg::DeviceRemoved { account, device } => g.device_removed(&account, &device, now, out),
        Msg::EagerMany(page) => {
            for (account, joiner) in page {
                let seat = joiner.seat;
                g.eager(joiner, account, now, out);
                if !g.joins.has(&seat) {
                    settled.push(seat);
                }
            }
        }
        Msg::Sweep { daily } => {
            h.store.sweep_live(g, now, daily).await;
            if daily && !g.stored {
                g.expire_away(now, out);
            }
        }
        Msg::Expire(seats) => g.expire(&seats, now, out),
        Msg::Rotated { account, keep } => g.rotated(&account, &keep, now, out),
        // Taken by `actor` itself
        Msg::Flush { ack } => {
            let _ = ack.send(());
        }
    }
}

// ── Sweeps (plan 2e) ──────────────────────────────────────────────────────

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// The relay's sweeps, while its groups live: every 10 minutes, then daily too (`sweep`).
async fn sweeper(shared: std::sync::Weak<Shared>) {
    let mut tick = tokio::time::interval(Duration::from_millis(MATERIAL_SWEEP_MS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick is at once: each actor sweeps its orphans as it starts
    tick.tick().await;
    let mut daily_at = 0;
    loop {
        tick.tick().await;
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let now = shared.clock.now();
        let daily = now >= daily_at;
        if daily {
            daily_at = now + DAY_MS;
        }
        let _busy = Busy::start(&shared);
        sweep(&shared, now, daily).await;
    }
}

/// Every 10 minutes: each live group's orphans (its actor, between commits) and each
/// stored group's epoch material, headers, keyrings and stale rows (`store::sweep_material`,
/// which spares a pending commit's), and its bytes for Load. Daily also: the `last_use` of
/// every seat used since (at most once a day per seat), names past 90 days (each live
/// group's actor), and seats unused for 90 days exit (their group's actor is started).
async fn sweep(shared: &Arc<Shared>, now: u64, daily: bool) {
    for h in shared.map.iter() {
        let _ = queue(shared, h.value(), (Msg::Sweep { daily }, 0));
    }
    let Some(db) = shared.db.get() else {
        return;
    };
    if daily {
        let ids: Vec<String> = shared.used.iter().map(|e| e.key().clone()).collect();
        for id in ids {
            let Some((_, set)) = shared.used.remove(&id) else {
                continue;
            };
            let mut by_gen: HashMap<[u8; 16], Vec<[u8; 33]>> = HashMap::new();
            for (gen, rec) in set {
                by_gen.entry(gen).or_default().push(rec);
            }
            for (gen, recs) in by_gen {
                if let Err(e) = crate::tables::touch_seats(&db.db, &id, &gen, &recs, now).await {
                    warn!(group = %id, "writing seats' last use failed: {e}");
                }
            }
        }
    }
    let grps = match crate::tables::groups(&db.db).await {
        Ok(g) => g,
        Err(e) => {
            warn!("listing the stored groups failed: {e}");
            return;
        }
    };
    for grp in grps {
        if let Err(e) = store::sweep_material(&db.db, &grp, now).await {
            warn!(group = %grp, "sweeping epoch material failed: {e}");
        }
        if let Ok(n) = crate::tables::stored_bytes(&db.db, &grp).await {
            shared.db_bytes.insert(grp.clone(), n);
        }
        if daily {
            let before = now.saturating_sub(SEAT_EXPIRY_SECS * 1000);
            match store::expired(&db.db, &grp, before).await {
                Ok(seats) if !seats.is_empty() => {
                    send_live(shared, &grp, GroupKind::Text, 0, Msg::Expire(seats));
                }
                Ok(_) => {}
                Err(e) => warn!(group = %grp, "reading expired seats failed: {e}"),
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Shared {
    /// A store write that takes real time first (`stall_next_commit_for_test`): off the
    /// runtime's thread, as a database's round trips are.
    async fn stall_commit(&self) {
        let Some((ms, seen)) = self.stall.lock().unwrap().take() else {
            return;
        };
        let (from, real) = (self.clock.now(), std::time::Instant::now());
        tokio::task::spawn_blocking(move || std::thread::sleep(Duration::from_millis(ms)))
            .await
            .unwrap();
        *seen.lock().unwrap() = Some((from, self.clock.now(), real.elapsed()));
    }

    /// The idle stop's gate, once: `reached` told, then it waits for `go`.
    async fn at_idle_gate(&self) {
        let gate = self.idle_gate.lock().unwrap().take();
        if let Some((reached, go)) = gate {
            reached.notify_one();
            go.notified().await;
        }
    }

    /// `stop_between`: the gated actor of `h` is let go and waited for until its handle is
    /// out of the map (a multi-thread runtime runs it meanwhile).
    fn stop_between(&self, h: &Arc<Handle>) {
        let Some(go) = self.stop_between.lock().unwrap().take() else {
            return;
        };
        go.notify_one();
        for _ in 0..10_000 {
            if !self
                .map
                .get(&h.id)
                .is_some_and(|x| Arc::ptr_eq(x.value(), h))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the gated actor never stopped");
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Groups {
    /// Actors stop after `ms` idle.
    pub fn idle_ms_for_test(&self, ms: u64) {
        self.shared.idle_ms.store(ms, Ordering::Relaxed);
    }

    /// The next idle stop waits at a gate: `(reached, go)`.
    pub fn gate_idle_stop_for_test(&self) -> IdleGate {
        let gate: IdleGate = (Arc::default(), Arc::default());
        *self.shared.idle_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    /// The next hook's post lets the gated actor go (`go` of its gate) between its lookup of
    /// the group and its send, and waits until that actor is out of the map.
    pub fn stop_between_for_test(&self, go: Arc<tokio::sync::Notify>) {
        *self.shared.stop_between.lock().unwrap() = Some(go);
    }

    /// One sweep now, as the timer runs it.
    pub async fn sweep_for_test(&self, daily: bool) {
        sweep(&self.shared, self.now(), daily).await;
    }

    /// Whether the relay has work under way: a message queued for an actor or its turn, an
    /// actor's timer turn, an eager read, a sweep (`Busy`).
    pub fn busy_for_test(&self) -> bool {
        self.shared.work.load(Ordering::Relaxed) > 0
    }

    /// The next commit's store write takes `ms` of real time first, as Postgres can under
    /// load: what the relay's clock read at its start and at its end, and the real time it
    /// took.
    pub fn stall_next_commit_for_test(&self, ms: u64) -> Stalled {
        let seen = Stalled::default();
        *self.shared.stall.lock().unwrap() = Some((ms, seen.clone()));
        seen
    }

    /// The next new start's eager pages stop before the first is read, as a stop (a crash, a
    /// shutdown) right after its head move cuts them.
    pub fn cut_eager_for_test(&self) {
        self.shared.eager_cut.store(true, Ordering::Relaxed);
    }

    /// No group asks a refresh while `held` (from each actor's next turn on): a scene that
    /// must land many commits in one epoch is not cut by the 5-minute refresh, however much
    /// real time a slow database takes for it.
    pub fn hold_refresh_for_test(&self, held: bool) {
        self.shared.refresh_held.store(held, Ordering::Relaxed);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Handle {
    pub fn inbox_full_for_test(&self) {
        self.inbox.store(INBOX_MAX_BYTES, Ordering::Relaxed);
    }

    /// Each commit of this memory group takes `ms` to store.
    pub fn slow_commits_for_test(&self, ms: u64) {
        self.store.slow_commits(ms);
    }

    /// Seed welcomes a memory group keeps.
    pub fn seed_kept_for_test(&self) -> usize {
        self.store.seed_kept()
    }

    /// Whether a new connection of `seat` finds its keying gone (`lost`).
    pub async fn lost_for_test(&self, seat: &SeatRef) -> bool {
        lost(self, seat).await
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Groups {
    pub fn deliver_for_test(&self, id: &str, out: Vec<Out>) {
        let h = self.get(id).expect("live");
        deliver(&self.shared, &h, out);
    }

    pub fn lane_for_test(&self, sid: UserId) -> usize {
        self.shared.lane.get(&sid).map_or(0, |q| *q)
    }

    /// Whether `sid`'s offer is kept, for the groups it follows later.
    pub fn volunteers_for_test(&self, sid: UserId) -> bool {
        self.vols.contains_key(&sid)
    }

    /// The sessions online for their keyholder entry in group `id`, as the last turn left
    /// them (`touch`; the Load row's count is one turn behind it).
    pub fn online_for_test(&self, id: &str) -> usize {
        self.shared.map.get(id).map_or(0, |h| h.keyholders.len())
    }

    /// The answers the actor sends after `g` took a commit (`apply`'s list), from a group
    /// over `store` showing `g`.
    pub async fn answer_for_test(
        &self,
        g: &mut GroupState,
        store: Arc<Store>,
        to: Vec<(UserId, bool)>,
    ) {
        let h = self.handle_for_test(g, store);
        let answers = answers_after(g, to);
        answer_all(&self.shared, &h, answers).await;
    }

    /// A handle showing `g`, for answers in rounds on one connection's bookkeeping.
    pub fn handle_for_test(&self, g: &GroupState, store: Arc<Store>) -> Arc<Handle> {
        let (h, _inbox) = Handle::new(&g.id, g.kind, 0, store);
        publish_snap(&h, g);
        publish(&h, g, self.now());
        h
    }

    /// Answers on `h` as fetches would get them: `(sid, have, own_join)` each.
    pub async fn answers_for_test(&self, h: &Handle, to: Vec<(UserId, Option<FloorRef>, bool)>) {
        let answers = to
            .into_iter()
            .filter_map(|(sid, have, own)| Some((sid, *h.seated.get(&sid)?, have, own)))
            .collect();
        answer_all(&self.shared, h, answers).await;
    }

    /// Whether an answer built from `h`'s snapshot, and one from `then`'s published after
    /// it, go: the first must not (a push of the newer head may be queued already).
    pub fn answers_go_for_test(&self, h: &Handle, then: &GroupState, sid: UserId) -> (bool, bool) {
        let old = h.snap.read().unwrap().clone().expect("a snapshot");
        publish_snap(h, then);
        let new = h.snap.read().unwrap().clone().expect("a snapshot");
        (
            deliver_from(&self.shared, h, &old, Out(sid, vec![])).is_some(),
            deliver_from(&self.shared, h, &new, Out(sid, vec![])).is_some(),
        )
    }

    /// A rotation's group `id` seated `seat`.
    pub fn reseat_done_for_test(&self, id: &str, seat: &SeatRef) {
        self.shared.reseat_done(id, seat);
    }

    /// A live group of `channel` whose actor raised `text` (plan 2j), with no actor behind it.
    pub fn warn_for_test(&self, channel: ChannelId, text: &str) {
        let id = format!("r:{}:{channel}", hex(&self.run));
        let (h, _inbox) = Handle::new(&id, GroupKind::Text, channel, Arc::new(Store::memory()));
        h.warnings.lock().unwrap().push(text.into());
        self.shared.map.insert(id, h);
    }
}

/// The session's answer from the snapshot, outside the actor, queued whole (part 13);
/// `false` when the actor must answer (not seated at the snapshot's head).
/// Built again from a newer snapshot this often at most, then left to the actor.
const ANSWER_TRIES: usize = 3;

async fn answer_seated(shared: &Shared, h: &Handle, sid: UserId, have: Option<&FloorRef>) -> bool {
    for _ in 0..ANSWER_TRIES {
        let Some(seat) = h.seated.get(&sid).map(|s| *s) else {
            return false;
        };
        let snap = h.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(snap) = snap else {
            return false;
        };
        if have.is_some_and(|f| {
            f.gen == snap.gen()
                && (f.epoch, f.join) > (snap.head.header().epoch, snap.head.header().join)
        }) {
            return false;
        }
        let (frames, s) = answer(h, &snap, sid, &seat, have, false).await;
        match deliver_from(shared, h, &snap, Out(sid, frames)) {
            Some(whole) => {
                if whole {
                    took(shared, h, sid, &seat, s);
                }
                return true;
            }
            None => continue,
        }
    }
    false
}

/// `EpochStale` for a commit part the lane does not take: `NOT_DUE` from a session with no
/// due out, `TOO_LARGE` past its connection's cap.
fn lane_refused(groups: &Groups, sid: UserId, group: &str, due: u64, reason: u8) {
    groups.send_now(
        sid,
        ServerMessage::EpochStale {
            group: group.to_string(),
            due,
            reason,
            detail: String::new(),
            head: None,
        },
    );
}
