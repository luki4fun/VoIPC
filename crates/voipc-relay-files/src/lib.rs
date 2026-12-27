//! The relay's file store: chunks one member puts and the conversation's other party
//! fetches, within per-session and per-address budgets. It knows no sockets and no
//! sessions: the relay hands it requests and sends what it returns (`Out`).

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::{info, warn};
use voipc_protocol::conv::{hex, unhex};
use voipc_protocol::messages::{
    ServerMessage, FILE_BUDGET, FILE_BUSY, FILE_EXPIRED, FILE_FAILED, FILE_MISMATCH, FILE_NOT_HERE,
    FILE_OFF, FILE_PLACES, FILE_RATE, FILE_STALLED, FILE_TOO_LARGE,
};
use voipc_protocol::types::{
    ChannelId, FileLimits, SessionId, UserId, ANIMATION_MB_DEFAULT, ANIMATION_SIDE_DEFAULT,
};
use voipc_relay_rate::Bucket;

/// `[files]`: blobs of files posted in chat, which members' clients seal
/// before they upload them, so the relay holds ciphertext it has no key for.
/// A blob is kept while it is fetched, and never longer than `max_age_hours`
/// after it arrived; a member who has the file uploads it again when someone
/// asks after that. Everything here is wiped when the relay starts.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
pub struct FilesConfig {
    pub enabled: bool,
    /// Largest blob (MiB). A blob is the file, deflated where that helps,
    /// plus 32 bytes and 16 more per 64 KiB. Files go up to 64 MiB, so this
    /// goes up to 65, which carries every one of them.
    pub max_size_mb: u32,
    /// A blob nobody fetched for this long is deleted.
    pub cache_mins: u32,
    /// A blob is deleted this long after it arrived, however often it is
    /// fetched: otherwise anyone holding its id could keep it here for ever.
    pub max_age_hours: u32,
    /// All blobs together (MiB). When full, the least recently used goes.
    pub max_total_mb: u32,
    /// Per connection and per address (an IPv6 /64): a guest can reconnect
    /// for a fresh connection budget, not a fresh address.
    pub upload_mb_per_hour: u32,
    pub download_mb_per_hour: u32,
    /// Relative to the working directory (`/data` in the container). Only
    /// blob files are wiped from it at start, never anything else there.
    pub dir: String,
    /// How members' apps keep a moving picture posted here: fitted into this
    /// many pixels a side, and at most this many MiB of its frames (more:
    /// choppier). Sent to the apps, which hold them to the same ranges.
    pub animation_side: u32,
    pub animation_mb: u32,
}

impl Default for FilesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_size_mb: 10,
            cache_mins: 30,
            max_age_hours: 24,
            max_total_mb: 1024,
            upload_mb_per_hour: 200,
            download_mb_per_hour: 2000,
            dir: "files".into(),
            animation_side: ANIMATION_SIDE_DEFAULT,
            animation_mb: ANIMATION_MB_DEFAULT,
        }
    }
}

/// One side of a direct conversation: an account, else a guest's connection,
/// by its user id (never handed out twice). Not the guest's name: a later
/// guest who takes it would inherit the conversation's registrations and its
/// `FileWanted` (R1-11, D-6). A guest's E2E identity is per connection anyway.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Party {
    Account([u8; 16]),
    Guest(UserId),
}

/// A conversation as a blob is filed under it: the same for both ends of a
/// direct one, whichever of them names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Channel(ChannelId),
    /// The lower party first.
    Direct(Party, Party),
}

pub fn direct(a: Party, b: Party) -> Place {
    if a <= b {
        Place::Direct(a, b)
    } else {
        Place::Direct(b, a)
    }
}

pub const MIB: u64 = 1024 * 1024;

/// Largest body of one request, either way.
pub const MAX_CHUNK: usize = 1024 * 1024;

/// How long a ticket lasts, if its session does not end first.
pub const TICKET_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// Most download bytes read and not yet sent, across every ticket: a reader
/// that never takes them (an h2 window of zero) holds them until its
/// connection ends.
pub const GET_BYTES_IN_FLIGHT: usize = 64 * 1024 * 1024;

/// Most of those for the tickets of one address (IPv4) or /64 (IPv6): readers that take
/// nothing hold up only who shares their address.
pub const GET_BYTES_PER_ADDRESS: usize = 8 * 1024 * 1024;

/// The unit `GET_BYTES_IN_FLIGHT` is counted in.
pub const KIB: usize = 1024;

/// How long a fetch of a blob that has gone waits for a member to upload it.
pub const SEEK_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a blob that was stored here stays registered, so a fetch after it
/// has gone can still ask its conversations: the longest message *timer*. A
/// message without one outlives it; a fetch then asks the asker's own
/// conversation, as for a hash never registered (R1-02, R1-17).
pub const REGISTRATION_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Blobs the index knows at once, stored or not.
pub const MAX_ENTRIES: usize = 50_000;

/// Conversations one blob may be registered under (a forward adds one).
pub const MAX_PLACES: usize = 64;

/// How often expiry, tickets and waiters are looked at.
pub const SWEEP_EVERY: Duration = Duration::from_secs(5);

/// Address budgets kept at once before the full ones are dropped.
pub const MAX_ADDRESS_BUDGETS: usize = 4096;

/// The least an upload is charged, so tiny blobs are not free to send in bulk.
pub const MIN_CHARGE: u64 = 64 * 1024;

/// An upload with no chunk started or finished for this long ends, and
/// passes to the next member with the file: about 50 kbit/s for a 1 MiB
/// chunk. A client on a slower link sends smaller ones.
pub const UPLOAD_IDLE: Duration = Duration::from_secs(3 * 60);

/// An upload that has not sent its first byte this long after it began (or
/// its last chunk started) ends: whoever claims a blob they do not hold need
/// not even trickle to keep its holders out for minutes (R1-07).
pub const FIRST_BYTE: Duration = Duration::from_secs(30);

/// And with a member queued behind it, who has the blob as much as it does,
/// an upload quiet this long passes on.
pub const QUEUED_IDLE: Duration = Duration::from_secs(30);

/// A chunk at least this long (or the last) moves its upload's ticket to
/// `TICKET_LIFETIME` from now: a slow link that keeps sending gets the time it
/// needs, a trickle of tiny chunks does not.
pub const SLIDE_CHUNK: u64 = 64 * 1024;

/// However it slides, an upload ends this long after it began.
pub const UPLOAD_MAX_LIFE: Duration = Duration::from_secs(60 * 60);

/// Tickets kept per blob, each way.
pub const MAX_TICKETS: usize = 256;

/// The answer to every fetch the asker may not make, and to a hash that is
/// not here: the two must not be told apart.
/// A refusal: its `FileRefused.code`, and the words for people.
pub type Why = (u16, &'static str);

pub const NOT_HERE: Why = (FILE_NOT_HERE, "this file is not in a conversation of yours");

pub const NO_FILES: Why = (FILE_OFF, "this relay keeps no files");

/// What one connection, or one address, may still do.
pub struct Budget {
    up: Bucket,
    down: Bucket,
    ops: Bucket,
    /// Tickets that matched nothing (an address's only).
    guesses: Bucket,
}

#[derive(Clone, Copy)]
pub enum Way {
    Up,
    Down,
}

impl Budget {
    pub fn new(limits: &Limits, ops: (f64, f64), now: Instant) -> Budget {
        Budget {
            up: Bucket::new(limits.up_per_hour, limits.up_per_hour / 3600.0, now),
            down: Bucket::new(limits.down_per_hour, limits.down_per_hour / 3600.0, now),
            ops: Bucket::new(ops.0, ops.1, now),
            guesses: Bucket::new(GUESSES.0, GUESSES.1, now),
        }
    }

    pub fn bytes(&mut self, way: Way) -> &mut Bucket {
        match way {
            Way::Up => &mut self.up,
            Way::Down => &mut self.down,
        }
    }

    pub fn full(&mut self, now: Instant) -> bool {
        self.up.full(now) && self.down.full(now) && self.ops.full(now) && self.guesses.full(now)
    }
}

/// File messages a connection may send: 30 at once, one a second after that.
pub const SESSION_OPS: (f64, f64) = (30.0, 1.0);

/// And an address, however many connections it opens.
pub const ADDRESS_OPS: (f64, f64) = (60.0, 3.0);

/// Tickets an address may present that match nothing: 30, then one every 10 s.
/// Its own budget, not the admin token's (`token_guess_allowed`): a whole NAT
/// shares an address, and a stale ticket is not a guess, but neither may
/// lock the other out. A ticket that was good a moment ago is never counted.
pub const GUESSES: (f64, f64) = (30.0, 0.1);

#[derive(Clone)]
pub struct Ticket {
    secret: String,
    session: SessionId,
    /// The address a download ticket was handed out to: its reads share that one's part
    /// (`GET_BYTES_PER_ADDRESS`).
    ip: Option<IpAddr>,
    /// The conversation a download ticket was handed out for: it ends when
    /// its holder leaves that channel (S-021). An upload's names none.
    place: Option<Place>,
    expires: Instant,
    /// Download bytes the ticket may still read: the blob once, plus a
    /// retry's worth. Its budget was charged once, for one read.
    left: u64,
    /// One download request at a time per ticket: the next waits until the
    /// bytes of the one before have been sent or dropped.
    gate: Arc<Semaphore>,
}

impl Ticket {
    pub fn new(session: SessionId, now: Instant) -> Ticket {
        Ticket {
            secret: hex(&rand::random::<[u8; 16]>()),
            session,
            ip: None,
            place: None,
            expires: now + TICKET_LIFETIME,
            left: 0,
            gate: Arc::new(Semaphore::new(1)),
        }
    }

    pub fn matches(&self, presented: &str, now: Instant) -> bool {
        let same: bool = presented.as_bytes().ct_eq(self.secret.as_bytes()).into();
        same && self.expires > now
    }
}

/// Push `ticket`, keeping at most `MAX_TICKETS`: the oldest goes first, and
/// is handed back.
pub fn keep(list: &mut Vec<Ticket>, ticket: Ticket) -> Option<Ticket> {
    let oldest = (list.len() >= MAX_TICKETS).then(|| list.remove(0));
    list.push(ticket);
    oldest
}

#[derive(Clone, Copy)]
pub struct Limits {
    max_bytes: u64,
    cache: Duration,
    max_age: Duration,
    max_total: u64,
    up_per_hour: f64,
    down_per_hour: f64,
    animation: (u32, u32),
}

pub struct Blob {
    size: u64,
    stored: Instant,
    used: Instant,
}

impl Blob {
    pub fn alive(&self, now: Instant, limits: &Limits) -> bool {
        now.saturating_duration_since(self.used) < limits.cache
            && now.saturating_duration_since(self.stored) < limits.max_age
    }
}

pub struct Upload {
    id: u64,
    ticket: Ticket,
    size: u64,
    /// Bytes written so far, as the index counts them (`Inner::writing`).
    on_disk: u64,
    /// When a chunk last started or ended: an upload quiet for `UPLOAD_IDLE`
    /// ends, so a reservation cannot be held without sending.
    progress: Instant,
    started: Instant,
    /// A chunk is on its way: one at a time, so an upload never has more
    /// than one body held in memory.
    busy: bool,
    io: Arc<tokio::sync::Mutex<UploadIo>>,
}

/// An upload's file, and the hash of what it holds.
pub struct UploadIo {
    path: PathBuf,
    file: Option<tokio::fs::File>,
    hasher: Sha256,
}

/// A member waiting behind the upload in progress, with the size they asked
/// to upload: the hash decides which size is the truth.
pub struct Queued {
    session: SessionId,
    ip: IpAddr,
    size: u64,
}

/// A fetch waiting for an upload, and the conversation it asked in: when the
/// blob lands, a ticket goes only to a waiter still in it.
pub struct Waiter {
    session: SessionId,
    ip: IpAddr,
    place: Place,
    /// When it began to wait: each waiter gets its own `SEEK_TIMEOUT`, so one
    /// who asks late is not told "unavailable" with the first (R1-09).
    since: Instant,
}

#[derive(Default)]
pub struct Entry {
    /// Where it was posted, and when it was last registered there.
    places: Vec<(Place, Instant)>,
    blob: Option<Blob>,
    /// Whether a blob was ever stored: only then does the registration
    /// outlive the uploads, so uploads that never finish leave nothing behind.
    ever_stored: bool,
    upload: Option<Upload>,
    queued: Vec<Queued>,
    /// Which conversation was last asked for it, and when: each at most once
    /// per `SEEK_TIMEOUT`, however often its members fetch or cancel.
    asked: Vec<(Place, Instant)>,
    waiters: Vec<Waiter>,
    /// Download tickets. They outlive the blob, so a download cut short by
    /// an eviction hears "gone, fetch again" instead of "bad ticket".
    readers: Vec<Ticket>,
    /// Upload tickets of uploads that ended, for the same reason.
    spent: Vec<Ticket>,
}

impl Entry {
    /// Register `place`; false when the blob is in too many already.
    pub fn register(&mut self, place: Place, now: Instant) -> bool {
        if let Some(at) = self.places.iter_mut().find(|(p, _)| *p == place) {
            at.1 = now;
            return true;
        }
        if self.places.len() >= MAX_PLACES {
            return false;
        }
        self.places.push((place, now));
        true
    }

    pub fn idle(&self) -> bool {
        self.blob.is_none()
            && self.upload.is_none()
            && self.queued.is_empty()
            && self.waiters.is_empty()
    }

    pub fn involves(&self, session: SessionId) -> bool {
        self.readers.iter().any(|t| t.session == session)
            || self.waiters.iter().any(|w| w.session == session)
            || self.queued.iter().any(|q| q.session == session)
            || self
                .upload
                .as_ref()
                .is_some_and(|u| u.ticket.session == session)
    }
}

#[derive(Default)]
pub struct Inner {
    entries: HashMap<[u8; 32], Entry>,
    /// Bytes of stored blobs.
    stored: u64,
    /// Bytes on disk of the uploads in progress. `stored + writing` stays
    /// within `max_total`: blobs are evicted for bytes as they arrive.
    writing: u64,
    /// The sizes the uploads in progress were started for. Within
    /// `max_total` too, but nothing is evicted for a reservation alone, so an
    /// upload that never sends a byte costs no one their cached file.
    reserved: u64,
    next_id: u64,
    sessions: HashMap<SessionId, Budget>,
    addresses: HashMap<IpAddr, Budget>,
}

/// What a store operation has to say, delivered once its lock is released.
pub enum Out {
    To(SessionId, ServerMessage),
    /// A ticket for a fetch that waited: sent only if the session is still in
    /// `place`, else the ticket is withdrawn (`deliver`).
    Waited {
        session: SessionId,
        place: Place,
        hash: [u8; 32],
        msg: ServerMessage,
    },
    /// Ask `place`'s members online, except the asker, for the blob.
    Want {
        place: Place,
        hash: [u8; 32],
        except: SessionId,
    },
}

/// Ask `places`' members online, except `except`, for the blob: each place
/// at most once per `SEEK_TIMEOUT`, however often its members fetch or cancel.
pub fn ask(
    entry: &mut Entry,
    places: Vec<Place>,
    hash: [u8; 32],
    except: SessionId,
    now: Instant,
    out: &mut Vec<Out>,
) {
    entry
        .asked
        .retain(|(_, at)| now.saturating_duration_since(*at) < SEEK_TIMEOUT);
    for place in places {
        if entry.asked.iter().any(|(p, _)| *p == place) {
            continue;
        }
        entry.asked.push((place.clone(), now));
        out.push(Out::Want {
            place,
            hash,
            except,
        });
    }
}

pub fn refuse(out: &mut Vec<Out>, session: SessionId, hash: [u8; 32], (code, reason): Why) {
    out.push(Out::To(
        session,
        ServerMessage::FileRefused {
            hash,
            code,
            reason: reason.into(),
        },
    ));
}

/// Files to delete once the store's lock is released, so no unlink ever
/// holds up another session's file request.
#[derive(Default)]
pub struct Trash(Vec<PathBuf>);

impl Trash {
    pub fn empty(self) {
        for path in self.0 {
            if let Err(e) = std::fs::remove_file(&path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!("files: deleting {}: {e}", path.display());
                }
            }
        }
    }
}

/// The cache: an index in memory, the blobs in `dir`.
pub struct FileStore {
    dir: PathBuf,
    limits: Limits,
    inner: Mutex<Inner>,
    /// `GET_BYTES_IN_FLIGHT`, in KiB.
    in_flight: Arc<Semaphore>,
    /// `GET_BYTES_PER_ADDRESS`, in KiB, by `limit_key`: while one is held or waited for.
    in_flight_of: Mutex<HashMap<IpAddr, Arc<Semaphore>>>,
}

/// A blob's file name: its hash in hex. An upload in progress, or a blob on
/// its way out, adds `.<id>.part`. Nothing else in the directory is ours to
/// delete.
pub fn is_ours(name: &str) -> bool {
    match name.split_once('.') {
        None => unhex::<32>(name).is_some(),
        Some((hash, rest)) => {
            unhex::<32>(hash).is_some()
                && rest
                    .strip_suffix(".part")
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        }
    }
}

/// Delete every blob file in `dir`, and nothing else: what a run before this
/// one left. Done at every start, with the cache on or off, so turning it
/// off leaves no blob behind.
///
/// One file that cannot be deleted is reported and the rest still go, rather
/// than every old blob staying because of it (R1-12).
pub fn wipe(dir: &Path) -> std::io::Result<usize> {
    let mut wiped = 0;
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                warn!("files: listing {}: {e}", dir.display());
                continue;
            }
        };
        let ours = entry.file_type().is_ok_and(|t| t.is_file())
            && is_ours(&entry.file_name().to_string_lossy());
        if !ours {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => wiped += 1,
            Err(e) => warn!("files: deleting {}: {e}", entry.path().display()),
        }
    }
    Ok(wiped)
}

impl FileStore {
    /// The store in `config.dir`, made if missing, with every blob file left
    /// there by an earlier run wiped, and nothing else touched.
    pub fn open(config: &FilesConfig) -> std::io::Result<FileStore> {
        let dir = PathBuf::from(&config.dir);
        // This user's only, like the database and its key: the names are the
        // hashes, and the sizes show (R1-12)
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let narrowed = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            if let Err(e) = narrowed {
                warn!("files: making {} this user's only: {e}", dir.display());
            }
        }
        let wiped = wipe(&dir)?;
        if wiped > 0 {
            info!(wiped, "files: wiped the blobs of the last run");
        }
        Ok(FileStore::new(dir, config))
    }

    pub fn new(dir: PathBuf, config: &FilesConfig) -> FileStore {
        FileStore {
            dir,
            limits: Limits {
                max_bytes: config.max_size_mb as u64 * MIB,
                cache: Duration::from_secs(config.cache_mins as u64 * 60),
                max_age: Duration::from_secs(config.max_age_hours as u64 * 3600),
                max_total: config.max_total_mb as u64 * MIB,
                up_per_hour: (config.upload_mb_per_hour as u64 * MIB) as f64,
                down_per_hour: (config.download_mb_per_hour as u64 * MIB) as f64,
                animation: (config.animation_side, config.animation_mb),
            },
            inner: Mutex::new(Inner::default()),
            in_flight: Arc::new(Semaphore::new(GET_BYTES_IN_FLIGHT / KIB)),
            in_flight_of: Mutex::default(),
        }
    }

    /// What `Authenticated` tells clients.
    pub fn limits(&self) -> FileLimits {
        FileLimits {
            max_bytes: self.limits.max_bytes,
            animation_side: self.limits.animation.0,
            animation_mb: self.limits.animation.1,
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn blob_path(&self, hash: &[u8; 32]) -> PathBuf {
        self.dir.join(hex(hash))
    }

    pub fn part_path(&self, hash: &[u8; 32], id: u64) -> PathBuf {
        self.dir.join(format!("{}.{id}.part", hex(hash)))
    }

    pub fn address<'a>(&self, inner: &'a mut Inner, ip: IpAddr, now: Instant) -> &'a mut Budget {
        let limits = self.limits;
        inner
            .addresses
            .entry(voipc_relay_rate::limit_key(ip))
            .or_insert_with(|| Budget::new(&limits, ADDRESS_OPS, now))
    }

    /// A ticket from `ip` that matched nothing: one of the address's wrong
    /// tickets spent, and `true`; `false` once it has none left. Asked only after
    /// the ticket, so a NAT's good tickets never wait on its wrong ones (S-022);
    /// at 128 bits, testing a ticket past the budget gains a guesser nothing.
    pub fn guess_failed(&self, ip: IpAddr, now: Instant) -> bool {
        let mut inner = self.lock();
        let guesses = &mut self.address(&mut inner, ip, now).guesses;
        if !guesses.has(1.0, now) {
            return false;
        }
        guesses.spend(1.0);
        true
    }

    /// Whether the session and its address may send one more file message.
    pub fn op_allowed(
        &self,
        inner: &mut Inner,
        session: SessionId,
        ip: IpAddr,
        now: Instant,
    ) -> bool {
        let limits = self.limits;
        let mine = inner
            .sessions
            .entry(session)
            .or_insert_with(|| Budget::new(&limits, SESSION_OPS, now));
        if !mine.ops.has(1.0, now) {
            return false;
        }
        let ours = inner
            .addresses
            .entry(voipc_relay_rate::limit_key(ip))
            .or_insert_with(|| Budget::new(&limits, ADDRESS_OPS, now));
        if !ours.ops.has(1.0, now) {
            return false;
        }
        mine.ops.spend(1.0);
        ours.ops.spend(1.0);
        true
    }

    /// Take `bytes` from the session's budget and its address's, if both
    /// have them.
    pub fn charge(
        &self,
        inner: &mut Inner,
        session: SessionId,
        ip: IpAddr,
        bytes: u64,
        way: Way,
        now: Instant,
    ) -> bool {
        let limits = self.limits;
        let n = bytes as f64;
        let mine = inner
            .sessions
            .entry(session)
            .or_insert_with(|| Budget::new(&limits, SESSION_OPS, now));
        let ours = inner
            .addresses
            .entry(voipc_relay_rate::limit_key(ip))
            .or_insert_with(|| Budget::new(&limits, ADDRESS_OPS, now));
        if !(mine.bytes(way).has(n, now) && ours.bytes(way).has(n, now)) {
            return false;
        }
        mine.bytes(way).spend(n);
        ours.bytes(way).spend(n);
        true
    }

    /// Delete a blob that has outlived its time, before anything asks for it.
    pub fn expire_if_dead(
        &self,
        inner: &mut Inner,
        hash: &[u8; 32],
        now: Instant,
        trash: &mut Trash,
    ) {
        let dead = inner
            .entries
            .get(hash)
            .and_then(|e| e.blob.as_ref())
            .is_some_and(|b| !b.alive(now, &self.limits));
        if dead {
            self.drop_blob(inner, hash, trash);
        }
    }

    /// Take a blob out of the index. Its file is renamed under the lock to a
    /// name of its own (`is_ours` wipes those too) and deleted from there
    /// after it: a later copy of the same blob, renamed into place meanwhile,
    /// is then never the one deleted (R1-04).
    pub fn drop_blob(&self, inner: &mut Inner, hash: &[u8; 32], trash: &mut Trash) {
        let Some(blob) = inner.entries.get_mut(hash).and_then(|e| e.blob.take()) else {
            return;
        };
        inner.stored = inner.stored.saturating_sub(blob.size);
        let doomed = self.part_path(hash, inner.next_id);
        inner.next_id += 1;
        match std::fs::rename(self.blob_path(hash), &doomed) {
            Ok(()) => trash.0.push(doomed),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                // Deleted where it is, then, and still under the lock
                warn!("files: moving a blob out: {e}");
                if let Err(e) = std::fs::remove_file(self.blob_path(hash)) {
                    warn!("files: deleting a blob: {e}");
                }
            }
        }
    }

    /// A blob the index lists whose file is missing (removed by hand, a disk
    /// fault): the index lets go of it, so the next fetch seeks it instead of
    /// answering `FileReady` and then 404 until its age runs out (R1-04).
    /// Checked under the lock, where a new copy is renamed into place.
    pub fn forget_lost(&self, hash: &[u8; 32]) {
        let mut inner = self.lock();
        let listed = inner.entries.get(hash).is_some_and(|e| e.blob.is_some());
        let lost = matches!(
            std::fs::metadata(self.blob_path(hash)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        );
        if listed && lost {
            if let Some(blob) = inner.entries.get_mut(hash).and_then(|e| e.blob.take()) {
                inner.stored = inner.stored.saturating_sub(blob.size);
            }
        }
    }

    /// Room on disk for `n` more bytes of an upload: the least recently used
    /// blobs go, in one sorted pass. Always enough, since every upload's
    /// bytes are within the reservations, and those within `max_total`.
    pub fn make_room(&self, inner: &mut Inner, n: u64, trash: &mut Trash) {
        if inner.stored + inner.writing + n <= self.limits.max_total {
            return;
        }
        let mut blobs: Vec<(Instant, [u8; 32])> = inner
            .entries
            .iter()
            .filter_map(|(h, e)| e.blob.as_ref().map(|b| (b.used, *h)))
            .collect();
        blobs.sort_unstable();
        for (_, hash) in blobs {
            if inner.stored + inner.writing + n <= self.limits.max_total {
                break;
            }
            self.drop_blob(inner, &hash, trash);
        }
    }

    /// Room in the index for one more blob: when it is full, the idle entry
    /// registered longest ago makes way, else the stored blob used longest ago
    /// that nobody is uploading, waiting for or holding a ticket to. Small
    /// blobs fill the index long before they fill `max_total`, and would
    /// otherwise refuse every new one until they aged out (S-004).
    pub fn room_for_entry(&self, inner: &mut Inner, now: Instant, trash: &mut Trash) -> bool {
        if inner.entries.len() < MAX_ENTRIES {
            return true;
        }
        let oldest = inner
            .entries
            .iter()
            .filter(|(_, e)| e.idle())
            .map(|(h, e)| (e.places.iter().map(|(_, at)| *at).max(), *h))
            .min();
        if let Some((_, h)) = oldest {
            inner.entries.remove(&h);
            return true;
        }
        let unused = inner
            .entries
            .iter()
            .filter(|(_, e)| {
                e.upload.is_none()
                    && e.queued.is_empty()
                    && e.waiters.is_empty()
                    && e.readers.iter().all(|t| t.expires <= now)
            })
            .filter_map(|(h, e)| e.blob.as_ref().map(|b| (b.used, *h)))
            .min();
        match unused {
            Some((_, h)) => {
                self.drop_blob(inner, &h, trash);
                inner.entries.remove(&h);
                true
            }
            None => false,
        }
    }

    /// Hand `session` the upload of `hash`, if its budget and the
    /// reservations allow.
    pub fn start_upload(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        Queued { session, ip, size }: Queued,
        now: Instant,
        out: &mut Vec<Out>,
    ) -> bool {
        let charge = size.max(MIN_CHARGE);
        let room = {
            let limits = self.limits;
            let mine = inner
                .sessions
                .entry(session)
                .or_insert_with(|| Budget::new(&limits, SESSION_OPS, now));
            let ours = inner
                .addresses
                .entry(voipc_relay_rate::limit_key(ip))
                .or_insert_with(|| Budget::new(&limits, ADDRESS_OPS, now));
            mine.up.has(charge as f64, now) && ours.up.has(charge as f64, now)
        };
        if !room {
            refuse(
                out,
                session,
                hash,
                (FILE_BUDGET, "you have sent a lot of files: try again later"),
            );
            return false;
        }
        if inner.reserved + size > self.limits.max_total {
            refuse(
                out,
                session,
                hash,
                (
                    FILE_BUSY,
                    "the relay is busy with other uploads: try again later",
                ),
            );
            return false;
        }
        self.charge(inner, session, ip, charge, Way::Up, now);
        inner.reserved += size;
        let id = inner.next_id;
        inner.next_id += 1;
        let ticket = Ticket::new(session, now);
        let io = UploadIo {
            path: self.part_path(&hash, id),
            file: None,
            hasher: Sha256::new(),
        };
        let entry = inner.entries.entry(hash).or_default();
        entry.upload = Some(Upload {
            id,
            ticket: ticket.clone(),
            size,
            on_disk: 0,
            progress: now,
            started: now,
            busy: false,
            io: Arc::new(tokio::sync::Mutex::new(io)),
        });
        out.push(Out::To(
            session,
            ServerMessage::FileUploadReady {
                hash,
                ticket: ticket.secret,
            },
        ));
        true
    }

    /// Take the upload of `hash` out of the accounts. Its ticket is kept as
    /// spent, so a chunk still on its way hears "gone".
    pub fn end_upload(&self, inner: &mut Inner, hash: &[u8; 32]) -> Option<Upload> {
        let upload = inner.entries.get_mut(hash)?.upload.take()?;
        inner.reserved = inner.reserved.saturating_sub(upload.size);
        inner.writing = inner.writing.saturating_sub(upload.on_disk);
        if let Some(entry) = inner.entries.get_mut(hash) {
            keep(&mut entry.spent, upload.ticket.clone());
        }
        Some(upload)
    }

    /// End the upload of `hash` without a blob, and hand it to the next
    /// member waiting with the same file.
    pub fn abort_upload(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        now: Instant,
        out: &mut Vec<Out>,
        trash: &mut Trash,
    ) {
        if let Some(upload) = self.end_upload(inner, &hash) {
            trash.0.push(self.part_path(&hash, upload.id));
            self.next_uploader(inner, hash, now, out);
            // Nobody took over, and members still wait: their conversations
            // are asked again (as far as `asked` allows), and the seek starts
            // over, so a holder gets as long to answer as at the first ask.
            // Ended at its deadline, it would otherwise end the waits at once
            // with no holder asked since (S-005).
            let Some(entry) = inner.entries.get_mut(&hash) else {
                return;
            };
            if entry.upload.is_none() && !entry.waiters.is_empty() {
                let mut places: Vec<Place> = Vec::new();
                for w in &mut entry.waiters {
                    w.since = now;
                    if !places.contains(&w.place) {
                        places.push(w.place.clone());
                    }
                }
                ask(entry, places, hash, upload.ticket.session, now, out);
            }
        }
    }

    pub fn next_uploader(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        now: Instant,
        out: &mut Vec<Out>,
    ) {
        while let Some(next) = inner
            .entries
            .get_mut(&hash)
            .filter(|e| !e.queued.is_empty())
            .map(|e| e.queued.remove(0))
        {
            if self.start_upload(inner, hash, next, now, out) {
                return;
            }
        }
        // Nobody left to upload it: an entry that never held a blob goes
        if inner
            .entries
            .get(&hash)
            .is_some_and(|e| !e.ever_stored && e.idle())
        {
            inner.entries.remove(&hash);
        }
    }

    /// A download ticket for `session`, asking in `place`, if its budget
    /// allows.
    pub fn ready(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        (session, ip, place): (SessionId, IpAddr, &Place),
        size: u64,
        now: Instant,
        out: &mut Vec<Out>,
    ) -> Option<ServerMessage> {
        if !self.charge(inner, session, ip, size, Way::Down, now) {
            refuse(
                out,
                session,
                hash,
                (
                    FILE_BUDGET,
                    "you have fetched a lot of files: try again later",
                ),
            );
            return None;
        }
        let ticket = Ticket {
            left: size.saturating_mul(2),
            place: Some(place.clone()),
            ip: Some(ip),
            ..Ticket::new(session, now)
        };
        if let Some(entry) = inner.entries.get_mut(&hash) {
            entry.readers.retain(|t| t.expires > now);
            // One pushed out is spent, not unknown: a request still on its
            // way hears "gone", and its address is not charged a guess (S-026)
            if let Some(oldest) = keep(&mut entry.readers, ticket.clone()) {
                keep(&mut entry.spent, oldest);
            }
        }
        Some(ServerMessage::FileReady {
            hash,
            ticket: ticket.secret,
            size,
        })
    }

    /// `FileUpload`.
    pub fn upload(
        &self,
        hash: [u8; 32],
        place: Place,
        size: u64,
        (session, ip): (SessionId, IpAddr),
        now: Instant,
    ) -> Vec<Out> {
        let mut out = Vec::new();
        let mut trash = Trash::default();
        {
            let mut inner = self.lock();
            self.upload_locked(
                &mut inner,
                hash,
                place,
                size,
                (session, ip),
                now,
                &mut out,
                &mut trash,
            );
        }
        trash.empty();
        out
    }

    #[allow(clippy::too_many_arguments)] // one call site, the lock's
    pub fn upload_locked(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        place: Place,
        size: u64,
        (session, ip): (SessionId, IpAddr),
        now: Instant,
        out: &mut Vec<Out>,
        trash: &mut Trash,
    ) {
        if !self.op_allowed(inner, session, ip, now) {
            return refuse(
                out,
                session,
                hash,
                (FILE_RATE, "too many files at once: slow down"),
            );
        }
        if size == 0 || size > self.limits.max_bytes {
            return refuse(
                out,
                session,
                hash,
                (FILE_TOO_LARGE, "the file is larger than this relay takes"),
            );
        }
        self.expire_if_dead(inner, &hash, now, trash);
        if !inner.entries.contains_key(&hash) && !self.room_for_entry(inner, now, trash) {
            return refuse(
                out,
                session,
                hash,
                (FILE_BUSY, "the relay is busy: try again later"),
            );
        }
        let entry = inner.entries.entry(hash).or_default();
        if !entry.register(place, now) {
            return refuse(
                out,
                session,
                hash,
                (FILE_PLACES, "this file has been posted in too many places"),
            );
        }
        if let Some(blob) = &mut entry.blob {
            // Posted again (a forward, or a member answering a seek in a
            // conversation it was not registered in): it is in use, within its
            // age, and that conversation's waiters may have it now
            blob.used = now;
            let size = blob.size;
            out.push(Out::To(session, ServerMessage::FileStored { hash }));
            return self.serve_waiters(inner, hash, size, now, out);
        }
        if let Some(upload) = &entry.upload {
            if upload.ticket.session == session {
                // Asked again: the same ticket
                out.push(Out::To(
                    session,
                    ServerMessage::FileUploadReady {
                        hash,
                        ticket: upload.ticket.secret.clone(),
                    },
                ));
            } else if !entry.queued.iter().any(|q| q.session == session) {
                entry.queued.push(Queued { session, ip, size });
            }
            return;
        }
        if !self.start_upload(inner, hash, Queued { session, ip, size }, now, out) {
            self.next_uploader(inner, hash, now, out);
        }
    }

    /// `FileFetch`.
    pub fn fetch(
        &self,
        hash: [u8; 32],
        place: Place,
        (session, ip): (SessionId, IpAddr),
        now: Instant,
    ) -> Vec<Out> {
        let mut out = Vec::new();
        let mut trash = Trash::default();
        {
            let mut inner = self.lock();
            self.fetch_locked(
                &mut inner,
                hash,
                place,
                (session, ip),
                now,
                &mut out,
                &mut trash,
            );
        }
        trash.empty();
        out
    }

    #[allow(clippy::too_many_arguments)] // one call site, the lock's
    pub fn fetch_locked(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        place: Place,
        (session, ip): (SessionId, IpAddr),
        now: Instant,
        out: &mut Vec<Out>,
        trash: &mut Trash,
    ) {
        if !self.op_allowed(inner, session, ip, now) {
            return refuse(
                out,
                session,
                hash,
                (FILE_RATE, "too many files at once: slow down"),
            );
        }
        // The asker is a member of `place` (`resolve`). A hash is sought in
        // `place` alone, registered there or not (posted before a restart, or
        // long ago, or never): only a member holding it and a message there
        // that names it answers. A blob stored for other conversations is
        // never served without that.
        let registered = inner
            .entries
            .get(&hash)
            .is_some_and(|e| e.places.iter().any(|(p, _)| *p == place));
        if !inner.entries.contains_key(&hash) && !self.room_for_entry(inner, now, trash) {
            return refuse(
                out,
                session,
                hash,
                (FILE_BUSY, "the relay is busy: try again later"),
            );
        }
        self.expire_if_dead(inner, &hash, now, trash);
        let entry = inner.entries.entry(hash).or_default();
        if let Some(blob) = entry.blob.as_mut().filter(|_| registered) {
            // A fetch keeps it for another `cache_mins`, within its age
            blob.used = now;
            let size = blob.size;
            if let Some(msg) = self.ready(inner, hash, (session, ip, &place), size, now, out) {
                out.push(Out::To(session, msg));
            }
            return;
        }
        if !entry.waiters.iter().any(|w| w.session == session) {
            entry.waiters.push(Waiter {
                session,
                ip,
                place: place.clone(),
                since: now,
            });
        }
        out.push(Out::To(session, ServerMessage::FileSeeking { hash }));
        // The asker's conversation only, registered or not: the others'
        // members would learn when somebody elsewhere opens the file, and in
        // a direct conversation that is who opens it (R1-10, D-5). Asked with
        // an upload under way too: it may be somebody's who never had the
        // blob, and a holder who answers queues behind it and takes over when
        // it stalls (R1-07).
        ask(entry, vec![place], hash, session, now, out);
    }

    /// `FileCancel`.
    pub fn cancel(&self, hash: [u8; 32], session: SessionId, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        let mut trash = Trash::default();
        {
            let mut inner = self.lock();
            self.cancel_locked(&mut inner, hash, session, now, &mut out, &mut trash);
        }
        trash.empty();
        out
    }

    pub fn cancel_locked(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        session: SessionId,
        now: Instant,
        out: &mut Vec<Out>,
        trash: &mut Trash,
    ) {
        let Some(entry) = inner.entries.get_mut(&hash) else {
            return;
        };
        // Its download tickets are spent, not unknown: a request still on its
        // way hears "gone"
        let (gone, kept): (Vec<Ticket>, Vec<Ticket>) = std::mem::take(&mut entry.readers)
            .into_iter()
            .partition(|t| t.session == session);
        entry.readers = kept;
        for ticket in gone {
            keep(&mut entry.spent, ticket);
        }
        entry.waiters.retain(|w| w.session != session);
        entry.queued.retain(|q| q.session != session);
        if entry
            .upload
            .as_ref()
            .is_some_and(|u| u.ticket.session == session)
        {
            self.abort_upload(inner, hash, now, out, trash);
        }
    }

    /// A member has left a channel (moved on, was kicked, or unsubscribed):
    /// the download tickets it was handed there end, as spent, so a request
    /// on its way hears "gone" (S-021). Its other tickets stay.
    pub fn left(&self, session: SessionId, place: &Place) {
        let mut inner = self.lock();
        for entry in inner.entries.values_mut() {
            if !entry.readers.iter().any(|t| t.session == session) {
                continue;
            }
            let (gone, kept): (Vec<Ticket>, Vec<Ticket>) = std::mem::take(&mut entry.readers)
                .into_iter()
                .partition(|t| t.session == session && t.place.as_ref() == Some(place));
            entry.readers = kept;
            for ticket in gone {
                keep(&mut entry.spent, ticket);
            }
        }
    }

    /// `left`, for everyone in a place, in one pass.
    pub fn place_gone(&self, place: &Place) {
        let mut inner = self.lock();
        for entry in inner.entries.values_mut() {
            let (gone, kept): (Vec<Ticket>, Vec<Ticket>) = std::mem::take(&mut entry.readers)
                .into_iter()
                .partition(|t| t.place.as_ref() == Some(place));
            entry.readers = kept;
            for ticket in gone {
                keep(&mut entry.spent, ticket);
            }
        }
    }

    /// A ticket handed to a waiter who has left the conversation since.
    pub fn withdraw(&self, hash: [u8; 32], session: SessionId) {
        if let Some(entry) = self.lock().entries.get_mut(&hash) {
            entry.readers.retain(|t| t.session != session);
        }
    }

    /// A session has ended: its tickets, uploads and waits end with it.
    pub fn forget_session(&self, session: SessionId, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        let mut trash = Trash::default();
        {
            let mut inner = self.lock();
            let hashes: Vec<[u8; 32]> = inner
                .entries
                .iter()
                .filter(|(_, e)| e.involves(session))
                .map(|(h, _)| *h)
                .collect();
            for hash in hashes {
                self.cancel_locked(&mut inner, hash, session, now, &mut out, &mut trash);
            }
            inner.sessions.remove(&session);
        }
        trash.empty();
        out
    }

    /// Expiry, tickets and waiters, every `SWEEP_EVERY`.
    pub fn sweep(&self, now: Instant) -> Vec<Out> {
        let mut out = Vec::new();
        let mut trash = Trash::default();
        {
            let mut inner = self.lock();
            let hashes: Vec<[u8; 32]> = inner.entries.keys().copied().collect();
            for hash in hashes {
                self.sweep_one(&mut inner, hash, now, &mut out, &mut trash);
            }
            if inner.addresses.len() > MAX_ADDRESS_BUDGETS {
                inner.addresses.retain(|_, b| !b.full(now));
            }
        }
        trash.empty();
        out
    }

    pub fn sweep_one(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        now: Instant,
        out: &mut Vec<Out>,
        trash: &mut Trash,
    ) {
        self.expire_if_dead(inner, &hash, now, trash);
        let entry = inner.entries.get_mut(&hash).expect("listed");
        entry.readers.retain(|t| t.expires > now);
        entry.spent.retain(|t| t.expires > now);
        let idle_for = if entry.queued.is_empty() {
            UPLOAD_IDLE
        } else {
            QUEUED_IDLE
        };
        let ended = entry.upload.as_ref().and_then(|u| {
            let quiet = now.saturating_duration_since(u.progress);
            if u.ticket.expires <= now {
                Some((u.ticket.session, (FILE_EXPIRED, "the upload took too long")))
            } else if !u.busy && (quiet >= idle_for || (u.on_disk == 0 && quiet >= FIRST_BYTE)) {
                Some((u.ticket.session, (FILE_STALLED, "the upload stalled")))
            } else {
                None
            }
        });
        if let Some((session, why)) = ended {
            refuse(out, session, hash, why);
            self.abort_upload(inner, hash, now, out, trash);
        }
        let Some(entry) = inner.entries.get_mut(&hash) else {
            return;
        };
        if entry.upload.is_none() {
            let (timed_out, waiting): (Vec<Waiter>, Vec<Waiter>) =
                std::mem::take(&mut entry.waiters)
                    .into_iter()
                    .partition(|w| now.saturating_duration_since(w.since) >= SEEK_TIMEOUT);
            entry.waiters = waiting;
            for waiter in timed_out {
                out.push(Out::To(
                    waiter.session,
                    ServerMessage::FileUnavailable { hash },
                ));
            }
        }
        entry
            .places
            .retain(|(_, at)| now.saturating_duration_since(*at) < REGISTRATION_LIFETIME);
        let forgotten = entry.places.is_empty() || !entry.ever_stored;
        if entry.idle() && entry.spent.is_empty() && forgotten {
            inner.entries.remove(&hash);
        }
    }

    /// The first half of a `PUT`, before its body is read: the ticket, the
    /// offset, and room for one more chunk on this upload. What comes back
    /// holds the upload's one slot for a chunk until it is dropped.
    pub fn claim(
        self: &Arc<Self>,
        hash: [u8; 32],
        presented: &str,
        offset: u64,
        now: Instant,
    ) -> Result<Claim, Put> {
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get_mut(&hash) else {
            return Err(Put::Unauthorized);
        };
        let Some(upload) = entry
            .upload
            .as_mut()
            .filter(|u| u.ticket.matches(presented, now))
        else {
            let spent = entry.spent.iter().any(|t| t.matches(presented, now));
            return Err(if spent { Put::Gone } else { Put::Unauthorized });
        };
        if upload.busy {
            return Err(Put::Conflict(upload.on_disk));
        }
        if offset != upload.on_disk || upload.on_disk == upload.size {
            return Err(Put::Conflict(upload.on_disk));
        }
        upload.busy = true;
        upload.progress = now;
        Ok(Claim {
            store: self.clone(),
            hash,
            id: upload.id,
            size: upload.size,
            max_body: (upload.size - upload.on_disk).min(MAX_CHUNK as u64) as usize,
            io: upload.io.clone(),
        })
    }

    pub fn upload_is(inner: &Inner, hash: &[u8; 32], id: u64) -> bool {
        inner
            .entries
            .get(hash)
            .and_then(|e| e.upload.as_ref())
            .is_some_and(|u| u.id == id)
    }

    /// The second half of a `PUT`: write the chunk, and on the last one,
    /// store the blob if it is the blob.
    pub async fn put(&self, claim: Claim, body: &[u8], now: Instant) -> (Put, Vec<Out>) {
        let (hash, id, size) = (claim.hash, claim.id, claim.size);
        if body.is_empty() {
            return (Put::Empty, Vec::new());
        }
        if body.len() > claim.max_body {
            return (Put::TooLong, Vec::new());
        }
        let io = claim.io.clone();
        let mut io = io.lock().await;
        let n = body.len() as u64;

        // Room first, and counted before the write: a cancel or an expiry
        // meanwhile takes it out of the accounts again (`end_upload`)
        let mut trash = Trash::default();
        let ours = {
            let mut inner = self.lock();
            let ours = Self::upload_is(&inner, &hash, id);
            if ours {
                self.make_room(&mut inner, n, &mut trash);
                inner.writing += n;
                let upload = inner.entries.get_mut(&hash).and_then(|e| e.upload.as_mut());
                if let Some(upload) = upload {
                    upload.on_disk += n;
                }
            }
            ours
        };
        trash.empty();
        if !ours {
            return (Put::Gone, Vec::new());
        }
        let written = async {
            if io.file.is_none() {
                let mut o = tokio::fs::OpenOptions::new();
                o.write(true).create(true).truncate(true);
                // Mode 0600 from the start, as `fsutil` writes secrets
                #[cfg(unix)]
                o.mode(0o600);
                io.file = Some(o.open(&io.path).await?);
            }
            let file = io.file.as_mut().expect("opened");
            file.write_all(body).await?;
            // tokio's file reports a failed write only at the next operation:
            // flush, so the chunk counts only once it is on disk
            file.flush().await
        }
        .await;
        let mut out = Vec::new();
        let mut trash = Trash::default();
        let mut inner = self.lock();
        if !Self::upload_is(&inner, &hash, id) {
            // Ended while this chunk was written: what it wrote goes too
            io.file = None;
            trash.0.push(io.path.clone());
            drop(inner);
            trash.empty();
            return (Put::Gone, out);
        }
        let upload = inner
            .entries
            .get_mut(&hash)
            .and_then(|e| e.upload.as_mut())
            .expect("ours");
        let uploader = upload.ticket.session;
        let on_disk = upload.on_disk;
        upload.progress = now;
        if let Err(e) = written {
            warn!("files: writing an upload: {e}");
            io.file = None;
            refuse(
                &mut out,
                uploader,
                hash,
                (FILE_FAILED, "the relay could not store the file"),
            );
            self.abort_upload(&mut inner, hash, now, &mut out, &mut trash);
            drop(inner);
            trash.empty();
            return (Put::Failed, out);
        }
        io.hasher.update(body);
        if n >= SLIDE_CHUNK || on_disk == size {
            let upload = inner
                .entries
                .get_mut(&hash)
                .and_then(|e| e.upload.as_mut())
                .expect("ours");
            upload.ticket.expires = (now + TICKET_LIFETIME).min(upload.started + UPLOAD_MAX_LIFE);
        }
        if on_disk < size {
            return (Put::Accepted(on_disk), out);
        }

        // Complete: it becomes the blob only if it is the blob
        io.file = None;
        let digest: [u8; 32] = std::mem::take(&mut io.hasher).finalize().into();
        if digest != hash {
            refuse(
                &mut out,
                uploader,
                hash,
                (
                    FILE_MISMATCH,
                    "the uploaded bytes are not the file it names",
                ),
            );
            self.abort_upload(&mut inner, hash, now, &mut out, &mut trash);
            drop(inner);
            trash.empty();
            return (Put::Mismatch, out);
        }
        // Under the lock: a rename is one metadata write, and outside it a
        // later upload of the same blob could be overwritten or deleted
        if let Err(e) = std::fs::rename(&io.path, self.blob_path(&hash)) {
            warn!("files: storing a blob: {e}");
            refuse(
                &mut out,
                uploader,
                hash,
                (FILE_FAILED, "the relay could not store the file"),
            );
            self.abort_upload(&mut inner, hash, now, &mut out, &mut trash);
            drop(inner);
            trash.empty();
            return (Put::Failed, out);
        }
        self.end_upload(&mut inner, &hash);
        inner.stored += size;
        let entry = inner.entries.get_mut(&hash).expect("ours");
        entry.blob = Some(Blob {
            size,
            stored: now,
            used: now,
        });
        entry.ever_stored = true;
        out.push(Out::To(uploader, ServerMessage::FileStored { hash }));
        for queued in entry.queued.drain(..) {
            out.push(Out::To(queued.session, ServerMessage::FileStored { hash }));
        }
        self.serve_waiters(&mut inner, hash, size, now, &mut out);
        (Put::Stored, out)
    }

    /// Hand the stored blob to its waiters whose conversation it is
    /// registered in. The others wait on for a member of theirs, and the
    /// seek's clock runs on for them.
    pub fn serve_waiters(
        &self,
        inner: &mut Inner,
        hash: [u8; 32],
        size: u64,
        now: Instant,
        out: &mut Vec<Out>,
    ) {
        let Some(entry) = inner.entries.get_mut(&hash) else {
            return;
        };
        let (served, waiting): (Vec<Waiter>, Vec<Waiter>) = std::mem::take(&mut entry.waiters)
            .into_iter()
            .partition(|w| entry.places.iter().any(|(p, _)| *p == w.place));
        entry.waiters = waiting;
        for waiter in served {
            let who = (waiter.session, waiter.ip, &waiter.place);
            if let Some(msg) = self.ready(inner, hash, who, size, now, out) {
                out.push(Out::Waited {
                    session: waiter.session,
                    place: waiter.place,
                    hash,
                    msg,
                });
            }
        }
    }

    /// `GET /f/v1/<hash>` with `Range`.
    ///
    /// The bytes it answers with hold their ticket's turn and their share of
    /// `GET_BYTES_IN_FLIGHT` until they have been sent or dropped, so a reader
    /// that never takes them holds one chunk per ticket, and a ticket reads
    /// its blob at most twice.
    pub async fn get(
        &self,
        hash: [u8; 32],
        presented: &str,
        range: Option<&str>,
        now: Instant,
    ) -> Get {
        let (total, gate) = match self.reader(hash, presented, now) {
            Ok(Some(found)) => found,
            Ok(None) => return Get::Gone,
            Err(get) => return get,
        };
        let Some((start, end)) = byte_range(range, total) else {
            return Get::Unsatisfiable(total);
        };
        let len = end - start + 1;
        let Ok(turn) = gate.acquire_owned().await else {
            return Get::Gone;
        };
        let ip = {
            // Checked again after the wait: the ticket may have ended, or
            // the blob gone, while an earlier request held the turn
            let mut inner = self.lock();
            let Some(entry) = inner.entries.get_mut(&hash) else {
                return Get::Gone;
            };
            if entry.blob.is_none() {
                return Get::Gone;
            }
            let Some(ticket) = entry.readers.iter_mut().find(|t| t.matches(presented, now)) else {
                return Get::Gone;
            };
            if ticket.left < len {
                return Get::Gone;
            }
            ticket.left -= len;
            ticket.ip
        };
        let kib = (len as usize).div_ceil(KIB) as u32;
        // The address's part first: who waits for it holds nothing of the whole
        let part = match ip {
            Some(ip) => match self.part_of(ip).acquire_many_owned(kib).await {
                Ok(part) => Some(part),
                Err(_) => return Get::Gone,
            },
            None => None,
        };
        let Ok(share) = self.in_flight.clone().acquire_many_owned(kib).await else {
            return Get::Gone;
        };
        let read = async {
            let mut file = tokio::fs::File::open(self.blob_path(&hash)).await?;
            file.seek(std::io::SeekFrom::Start(start)).await?;
            let mut data = vec![0u8; len as usize];
            file.read_exact(&mut data).await?;
            std::io::Result::Ok(data)
        };
        match read.await {
            Ok(data) => Get::Bytes {
                start,
                end,
                total,
                data: Bytes::from_owner(Held {
                    data,
                    _permits: (turn, part, share),
                }),
            },
            // Deleted since the ticket was checked: fetch again
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    self.forget_lost(&hash);
                }
                Get::Gone
            }
        }
    }

    /// The part of `GET_BYTES_IN_FLIGHT` that `ip`'s reads share.
    fn part_of(&self, ip: IpAddr) -> Arc<Semaphore> {
        let mut parts = self
            .in_flight_of
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // One nobody holds or waits for is whole: a new one says the same
        if parts.len() > 1024 {
            parts.retain(|_, part| {
                Arc::strong_count(part) > 1
                    || part.available_permits() < GET_BYTES_PER_ADDRESS / KIB
            });
        }
        parts
            .entry(voipc_relay_rate::limit_key(ip))
            .or_insert_with(|| Arc::new(Semaphore::new(GET_BYTES_PER_ADDRESS / KIB)))
            .clone()
    }

    /// The blob's size and the ticket's turn, for a download ticket that
    /// matches; `None` when its blob has gone.
    #[allow(clippy::type_complexity)]
    pub fn reader(
        &self,
        hash: [u8; 32],
        presented: &str,
        now: Instant,
    ) -> Result<Option<(u64, Arc<Semaphore>)>, Get> {
        let inner = self.lock();
        let Some(entry) = inner.entries.get(&hash) else {
            return Err(Get::Unauthorized);
        };
        let Some(ticket) = entry.readers.iter().find(|t| t.matches(presented, now)) else {
            let spent = entry.spent.iter().any(|t| t.matches(presented, now));
            return Err(if spent { Get::Gone } else { Get::Unauthorized });
        };
        Ok(entry.blob.as_ref().map(|b| (b.size, ticket.gate.clone())))
    }
}

#[cfg(any(test, feature = "test-support"))]
impl FileStore {
    /// Claim and write one chunk, as a carrier does.
    pub async fn put_chunk(
        self: &Arc<Self>,
        hash: [u8; 32],
        ticket: &str,
        offset: u64,
        body: &[u8],
        now: Instant,
    ) -> (Put, Vec<Out>) {
        match self.claim(hash, ticket, offset, now) {
            Ok(claim) => self.put(claim, body, now).await,
            Err(refused) => (refused, Vec::new()),
        }
    }
}

/// An upload's one slot for a chunk, taken by `FileStore::claim` and given
/// back when dropped.
pub struct Claim {
    store: Arc<FileStore>,
    hash: [u8; 32],
    id: u64,
    size: u64,
    /// The most this chunk may carry: what is left of the upload, at most
    /// `MAX_CHUNK`. A carrier reads no more than this.
    pub max_body: usize,
    io: Arc<tokio::sync::Mutex<UploadIo>>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut inner = self.store.lock();
        let upload = inner
            .entries
            .get_mut(&self.hash)
            .and_then(|e| e.upload.as_mut())
            .filter(|u| u.id == self.id);
        if let Some(upload) = upload {
            upload.busy = false;
        }
    }
}

pub enum Put {
    Accepted(u64),
    Stored,
    Conflict(u64),
    Empty,
    TooLong,
    Mismatch,
    Unauthorized,
    Gone,
    Failed,
}

pub enum Get {
    Bytes {
        start: u64,
        end: u64,
        total: u64,
        data: Bytes,
    },
    Unsatisfiable(u64),
    Unauthorized,
    Gone,
}

/// A download chunk, with the ticket's turn and its share of the bytes in
/// flight: both are given back when the last copy of the chunk is dropped.
pub struct Held {
    data: Vec<u8>,
    _permits: (
        OwnedSemaphorePermit,
        Option<OwnedSemaphorePermit>,
        OwnedSemaphorePermit,
    ),
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

/// The bytes a `Range` header asks for (inclusive), at most `MAX_CHUNK` of
/// them; none asks from the start. One range of `bytes=a-b` or `bytes=a-`
/// only: nothing here needs more.
pub fn byte_range(header: Option<&str>, total: u64) -> Option<(u64, u64)> {
    let last = total.checked_sub(1)?;
    let (start, end) = match header {
        None => (0, last),
        Some(h) => {
            let (a, b) = h.trim().strip_prefix("bytes=")?.split_once('-')?;
            let start: u64 = a.trim().parse().ok()?;
            let end: u64 = match b.trim() {
                "" => last,
                b => b.parse().ok()?,
            };
            if start > end || start > last {
                return None;
            }
            (start, end.min(last))
        }
    };
    Some((start, end.min(start + MAX_CHUNK as u64 - 1)))
}

/// Helpers for the tests of this crate and of the relay's.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;

    /// A directory removed with everything in it when dropped.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        // Not `Default`: it makes a directory on disk
        #[allow(clippy::new_without_default)]
        pub fn new() -> TempDir {
            let dir = std::env::temp_dir()
                .join(format!("voipc-files-{}", hex(&rand::random::<[u8; 8]>())));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub fn config_in(dir: &TempDir) -> FilesConfig {
        FilesConfig {
            dir: dir.0.to_string_lossy().into_owned(),
            ..FilesConfig::default()
        }
    }

    /// Bytes that do not repeat, and their blob id.
    pub fn blob(len: usize, seed: u8) -> (Vec<u8>, [u8; 32]) {
        let bytes: Vec<u8> = (0..len)
            .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3] ^ seed)
            .collect();
        let hash = Sha256::digest(&bytes).into();
        (bytes, hash)
    }
}

#[cfg(test)]
mod tests;
