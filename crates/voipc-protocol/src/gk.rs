//! The group epoch key's wire (protocol 26, docs/GROUP-KEY.md): the types the `Epoch*`,
//! `Keyring*` and `Keyhold*` messages carry, their codes, their byte caps, and what every
//! receiver runs before a value reaches `voipc_crypto::group_key`: the length checks, the
//! in-order part reassembler, the keyring stream, the `Keep` mask and the packed rows.
//!
//! The messages that carry them are in messages.rs; `types::GroupLoad` is the Load view's.
//!
//! Byte fields are `Vec<u8>` (serde has no `[u8; 64]`), `[u8; N]` for N ≤ 32. Postcard
//! gives each `Vec` the length its sender chose, so a receiver calls `check` before it
//! takes a value and refuses a wrong length. Codes are bare `u8` with frozen values; a
//! later build may add codes, so an unknown one is "other", never a decode error.

use std::fmt;
use std::mem;

use serde::{Deserialize, Serialize};

use crate::types::UserId;

// ── Sizes (§3, §11) ───────────────────────────────────────────────────────

/// `ser(Kyber1024 public)`: the type byte and 1568.
pub const KEM_PUBLIC_BYTES: usize = 1569;
/// `ser(ct_q)`, the Kyber1024 ciphertext a welcome starts with.
pub const KEM_CT_BYTES: usize = 1569;
/// `ser(X25519 public)`: `0x05` and 32.
pub const DH_PUBLIC_BYTES: usize = 33;
/// An XEdDSA signature.
pub const SIG_BYTES: usize = 64;
/// AES-256-GCM's nonce and tag around every sealed value.
pub const AEAD_OVERHEAD: usize = 12 + 16;
/// A seat welcome (§3.2), carrying `s_m ‖ BK(b,v)`.
pub const SEAT_WELCOME_BYTES: usize = KEM_CT_BYTES + DH_PUBLIC_BYTES + AEAD_OVERHEAD + 64;
/// A seed welcome (§3.2), carrying `s_m`.
pub const SEED_WELCOME_BYTES: usize = KEM_CT_BYTES + DH_PUBLIC_BYTES + AEAD_OVERHEAD + 32;
/// A keyring welcome (§3.2), carrying `KRK`.
pub const KRK_WELCOME_BYTES: usize = SEED_WELCOME_BYTES;
/// A row (§3.3): one sealed `BK`.
pub const ROW_BYTES: usize = AEAD_OVERHEAD + 32;
/// A seal (§3.4): one sealed `CK_e`.
pub const SEAL_BYTES: usize = ROW_BYTES;
/// A self-row (§3.11): one sealed `s_m`.
pub const SELF_ROW_BYTES: usize = ROW_BYTES;
/// A chain seal (§3.9): one sealed chain state.
pub const CHAIN_SEAL_BYTES: usize = ROW_BYTES;
/// A history row at most (§3.11): the row bases of the keyholders that made rows to a seat.
pub const HISTORY_ROW_MAX_BYTES: usize = 16 * 1024;
/// A header body at most (§11.3).
pub const HEADER_MAX_BYTES: usize = 32 * 1024;
/// A writer blob at most (`EpochPost.blob`).
pub const BLOB_MAX_BYTES: usize = 1024;
/// The longest group id (§11.1).
pub const MAX_GROUP_BYTES: usize = 128;
/// The longest `detail` of a decline, wait, stale answer or refusal.
pub const DETAIL_MAX_BYTES: usize = 200;

const _: () = assert!(SEAT_WELCOME_BYTES == 1694);
const _: () = assert!(SEED_WELCOME_BYTES == 1662);
const _: () = assert!(ROW_BYTES == 60);

// ── Caps (plan 1e) ────────────────────────────────────────────────────────

/// Senders cut each part of a multi-part message at this many encoded bytes (the whole
/// message, variant index and all); receivers refuse a part over it.
pub const PIECE_MAX_BYTES: usize = 56 * 1024;
const _: () = assert!(PIECE_MAX_BYTES < crate::codec::MAX_MSG_SIZE as usize);
/// Joiners a Join commit seats at most (§11.3), and so welcomes and refusals in one commit.
pub const MAX_JOINERS: usize = 256;
/// Seats in one bucket version at most (§5.3).
pub const BUCKET_SEATS: usize = 62;
/// Keyholder entries in one set (§4.2), and so `KRK` welcomes in one commit.
pub const MAX_KEYHOLDERS: usize = 8;
/// `InPiece.kh_before` at most: the keyholder headers before the floor's `kh` a member
/// keeps and the relay sends (RV).
pub const KH_BEFORE_MOST: usize = 8;
/// `removed` entries in a gated header (§5.4).
pub const MAX_REMOVED: usize = 768;
/// `added` entries in a gated header, and so in one `NamesListIn` (§11.3).
pub const MAX_ADDED: usize = 256;
/// One `AddedSeat` encoded at most: member id 17, `ik` 32, two tags 16, `n` 5, `made` 10.
pub const ADDED_SEAT_MAX_BYTES: usize = 17 + 32 + 8 + 8 + 5 + 10;
/// `NamesListIn.added` at most: the count (2 bytes up to 256) and the entries.
pub const NAMES_ADDED_MAX_BYTES: usize = 2 + MAX_ADDED * ADDED_SEAT_MAX_BYTES;
/// One `SeatRef` encoded at most: member id 17, two tags 16.
pub const SEAT_REF_MAX_BYTES: usize = 17 + 8 + 8;
/// `NamesListIn.removed` at most: the count (2 bytes up to 768) and the entries.
pub const NAMES_REMOVED_MAX_BYTES: usize = 2 + MAX_REMOVED * SEAT_REF_MAX_BYTES;
/// Siblings in an inclusion path at most: a tree of 2^32 leaves (`buckets` is a u32).
pub const PATH_MAX_SIBLINGS: usize = 32;
/// One commit, all its parts' encoded bytes together, at most (a full re-key at 100k
/// seats is about 6.4 MB).
pub const COMMIT_MAX_BYTES: usize = 12_000_000;
/// Open commits of one connection, all groups together, at most.
pub const CONN_OPEN_MAX_BYTES: usize = 12_000_000;
/// Open commits of all connections of one relay at most.
pub const RELAY_OPEN_MAX_BYTES: usize = 64_000_000;
/// The keyring stream of one `KeyringIn` sequence at most (a base at 100k is 147 KB).
pub const KEYRING_MAX_BYTES: usize = 4 * 1024 * 1024;
/// One `KeyringIn.stream` slice at most.
pub const KEYRING_SLICE_MAX_BYTES: usize = 48 * 1024;

/// The sequences of each multi-part kind at most, all parts together, each part charged
/// as `Parts` charges it (the larger of its encoded and its decoded bytes). The plan fixes
/// only the commit's; these hold the plan's worst cases with room.
/// `EpochIn`: a walk of `MAX_WALK` (4096) kh links of the usual 1.2 KB is 5 MB.
pub const IN_MAX_BYTES: usize = 12_000_000;
/// `EpochDue`: an opening due carries its whole closed exit batch, and only a gated batch
/// closes at a count (2d), so every seat of a non-gated 100k group leaving in one batch
/// (an admin revoking access) is one due: 4.6 MB encoded, 5.6 MB decoded. 256 joiners
/// and a page of 256 seed seats are 0.9 MB with their pairs.
pub const DUE_MAX_BYTES: usize = 12_000_000;
/// `KeyringIn`: the whole stream, a `KRK` welcome and each part's own fields.
pub const KEYRING_IN_MAX_BYTES: usize = KEYRING_MAX_BYTES + 64 * 1024;
/// `EpochNamesIn`: the names fold after a 100k re-seat is 7.1 MB.
pub const NAMES_IN_MAX_BYTES: usize = 12_000_000;
/// `VoiceSeats`: a room of 100k seats is 3.4 MB at 34 B a seat.
pub const VOICE_SEATS_MAX_BYTES: usize = 4 * 1024 * 1024;

// Per-frame counts of plan 1b–1d.

/// `EpochFetch.at` entries a frame.
pub const FETCH_AT_MAX: usize = 16;
/// `EpochWelcomes.welcomes` a frame.
pub const WELCOMES_PER_FRAME: usize = 33;
/// `EpochListsWanted.versions` a frame.
pub const LISTS_WANTED_MAX: usize = 64;
/// `EpochLists.lists` a frame.
pub const LISTS_PER_FRAME: usize = 13;
/// Writer blobs per writer per epoch, and so in one `EpochBlob`.
pub const BLOBS_MAX: usize = 2;
/// `VoiceSeats.seats` a frame.
pub const VOICE_SEATS_PER_FRAME: usize = 1000;
/// `SelfRowPut.rows`, and `SelfRowsList.limit` at most.
pub const SELF_ROWS_MAX: usize = 256;
/// `EpochChainKeys.chains` a request.
pub const CHAIN_KEYS_MAX: usize = 64;

// ── Codes (plan 1a; values frozen) ────────────────────────────────────────

macro_rules! codes {
    ($(#[$doc:meta])* $module:ident { $($name:ident = $value:expr),* $(,)? }) => {
        $(#[$doc])*
        pub mod $module {
            $(pub const $name: u8 = $value;)*

            /// The code's name for logs; `"unknown"` for one a later build added.
            pub fn name(code: u8) -> &'static str {
                match code {
                    $($name => stringify!($name),)*
                    _ => "unknown",
                }
            }
        }
    };
}

codes! {
    /// `EpochDue.kind`: what the relay asks a keyholder for.
    due {
        JOIN = 0,
        EXITS = 1,
        REFRESH = 2,
        PROMOTE = 3,
        REMOVE = 4,
        REPLACE = 5,
        GENESIS = 6,
        REGENESIS = 7,
        SEED_WELCOMES = 8,
        GATE = 9,
    }
}

codes! {
    /// `EpochStale.reason`. `STORE`: the relay failed to store a valid commit, never a miss.
    stale {
        NOT_HEAD = 0,
        NOT_KEYHOLDER = 1,
        NOT_DUE = 2,
        CHECK = 3,
        TIMED_OUT = 4,
        HEAD_MOVED = 5,
        TOO_LARGE = 6,
        STORE = 7,
    }
}

codes! {
    /// `EpochWait.why`.
    wait {
        QUEUED = 0,
        NO_KEYHOLDER = 1,
        REFUSED = 2,
        NO_SEAT_KEYS = 3,
        GUEST_IN_GATED = 4,
        NEW_GENERATION = 5,
    }
}

codes! {
    /// `EpochDecline.why`: a keyholder refusing a whole due (§5.4, §5.6).
    decline {
        PLATFORM = 0,
        GUEST_LIMIT = 1,
        CLOCK = 2,
        CONN_BUCKET = 3,
        CANDIDATE = 4,
        NOT_READY = 5,
    }
}

codes! {
    /// `EpochRefused.what`: the request refused.
    refused_what {
        FETCH = 0,
        POST = 1,
        BLOB = 2,
        NAMES = 3,
        COMMIT = 4,
        VOLUNTEER = 5,
        LEGACY = 6,
        ROWS = 7,
    }
}

codes! {
    /// `EpochRefused.why`.
    refused_why {
        OFF = 0,
        NOT_MEMBER = 1,
        OLD_EPOCH = 2,
        THIRD_BLOB = 3,
        RATE = 4,
        NOT_GATED = 5,
        LEGACY_PATH = 6,
        TOO_LARGE = 7,
        NOT_STORED = 8,
    }
}

codes! {
    /// `KeyholdVolunteer.platform`. `BROWSER_BUSY`: a browser whose page is hidden or in a
    /// call (choice 31). It holds text keys only as the fallback, ranked below every other
    /// text volunteer of its kind, and offers again with `BROWSER` or `BROWSER_BUSY` at each
    /// change; the relay takes that as its new rank. An app without it sends `{on: false}`.
    platform {
        DESKTOP = 1,
        PHONE = 2,
        BROWSER = 3,
        BROWSER_BUSY = 4,
    }
}

codes! {
    /// `JoinRefused.why`: why a keyholder seated a due joiner not.
    join_refused {
        ENDORSEMENT = 0,
        PIN = 1,
        OLD_COUNTER = 2,
        GUEST_IN_GATED = 3,
        ALREADY_SEATED = 4,
    }
}

codes! {
    /// `EndorsedPair.origin` (§11.8). Unlike the others, a receiver refuses any other value.
    origin {
        VAULT_SEAT = 0x01,
        CONNECTION = 0x02,
        DESKTOP = 0x03,
    }
}

codes! {
    /// `LeafIn.pool` and `VersionOut.pool`: C1's `Pool` (Accounts 0, Conns 1). A receiver
    /// refuses any other value.
    pool {
        ACCOUNTS = 0,
        CONNS = 1,
    }
}

codes! {
    /// `SelfRowIn.kind`. A receiver refuses any other value.
    self_row {
        SELF_ROW = 0,
        HISTORY_ROW = 1,
    }
}

codes! {
    /// `types::GroupLoad.kind`: C1's `GroupKind` (Text 0, Voice 1).
    group_kind {
        TEXT = 0,
        VOICE = 1,
    }
}

// ── Errors ────────────────────────────────────────────────────────────────

/// Why a received value is refused. Each names the field or the cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// A byte field of the wrong length.
    Length(&'static str),
    /// Too many entries, or not the number required.
    Count(&'static str),
    /// A value out of its range, or not where it may be.
    Value(&'static str),
    /// Over a byte cap.
    TooLarge(&'static str),
    /// Ends inside an entry.
    Truncated(&'static str),
}

impl fmt::Display for Bad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Bad::Length(w) => write!(f, "{w}: wrong length"),
            Bad::Count(w) => write!(f, "{w}: wrong count"),
            Bad::Value(w) => write!(f, "{w}: value out of range"),
            Bad::TooLarge(w) => write!(f, "{w}: too large"),
            Bad::Truncated(w) => write!(f, "{w}: truncated"),
        }
    }
}

impl std::error::Error for Bad {}

fn exact(what: &'static str, got: usize, want: usize) -> Result<(), Bad> {
    if got == want {
        Ok(())
    } else {
        Err(Bad::Length(what))
    }
}

fn at_most(what: &'static str, got: usize, cap: usize) -> Result<(), Bad> {
    if got <= cap {
        Ok(())
    } else {
        Err(Bad::Count(what))
    }
}

/// A group id's length: 1 to `MAX_GROUP_BYTES` bytes. Its shape (§11.1) is C1's to check.
pub fn check_group(group: &str) -> Result<(), Bad> {
    if group.is_empty() || group.len() > MAX_GROUP_BYTES {
        return Err(Bad::Length("group"));
    }
    Ok(())
}

/// A `detail` string: at most `DETAIL_MAX_BYTES`.
pub fn check_detail(detail: &str) -> Result<(), Bad> {
    if detail.len() > DETAIL_MAX_BYTES {
        return Err(Bad::TooLarge("detail"));
    }
    Ok(())
}

// ── Types (plan 1a) ───────────────────────────────────────────────────────

/// A member id (§2 `m`): an account, or a connection's own seat by its user id. The same
/// postcard as C1's `MemberId`: Account 0 (16 raw bytes), Conn 1 (varint).
///
/// The derived order is the seat records' order (§11.5): accounts first, by id bytes,
/// then connections by user id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GkMember {
    Account([u8; 16]),
    Conn(u32),
}

impl GkMember {
    /// The seat id of §11.5: `0x01 ‖ account id`, or `0x02 ‖ 12 zero bytes ‖ u (BE)`.
    pub fn seat_id(&self) -> [u8; 17] {
        let mut out = [0u8; 17];
        match self {
            GkMember::Account(a) => {
                out[0] = 0x01;
                out[1..].copy_from_slice(a);
            }
            GkMember::Conn(u) => {
                out[0] = 0x02;
                out[13..].copy_from_slice(&u.to_be_bytes());
            }
        }
        out
    }

    pub fn account(&self) -> Option<[u8; 16]> {
        match self {
            GkMember::Account(a) => Some(*a),
            GkMember::Conn(_) => None,
        }
    }

    /// The pool its buckets are in (§5.2).
    pub fn pool(&self) -> u8 {
        match self {
            GkMember::Account(_) => pool::ACCOUNTS,
            GkMember::Conn(_) => pool::CONNS,
        }
    }
}

/// A seat: a member id with the tags of its two seat keys. C1's `SeatRef`, same postcard.
/// The derived order is list order (§11.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GkSeat {
    pub m: GkMember,
    /// `tag(SK_m)`.
    pub sk: [u8; 8],
    /// `tag(SX_m)`.
    pub sx: [u8; 8],
}

impl GkSeat {
    /// The 33-byte seat record of §11.5: seat id, `tag_sk`, `tag_sx`.
    pub fn record(&self) -> [u8; 33] {
        let mut r = [0u8; 33];
        r[..17].copy_from_slice(&self.m.seat_id());
        r[17..25].copy_from_slice(&self.sk);
        r[25..].copy_from_slice(&self.sx);
        r
    }
}

/// Whether `seats` are in list order (§11.5: ascending seat records), each once.
pub fn in_list_order(seats: &[GkSeat]) -> bool {
    seats.windows(2).all(|w| w[0] < w[1])
}

/// A seat with its X25519 public key, as a keyholder needs it to make a row (`EpochLists`).
/// The keyholder checks `tag(dh) == seat.sx`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSeat {
    pub seat: GkSeat,
    /// `ser(SX_m.pub)`, 33 bytes.
    pub dh: Vec<u8>,
}

impl ListSeat {
    pub fn check(&self) -> Result<(), Bad> {
        exact("list seat dh", self.dh.len(), DH_PUBLIC_BYTES)
    }
}

/// A writer (§2 `w`): its seat's member id and its connection's user id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GkWriter {
    pub m: GkMember,
    pub u: u32,
}

/// A keyholder entry by its member id and raw `KX` (32 bytes, §11.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HolderRef {
    pub m: GkMember,
    pub kx: [u8; 32],
}

/// A KEM and DH pair with `IK`'s endorsement (§11.8). `u` is the connection's user id for
/// origin 0x02 (the seat id it signs), else 0. The relay refuses a 0x02 pair whose `u` is
/// not the session's own user id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndorsedPair {
    pub origin: u8,
    pub u: u32,
    /// `ser(KEM.pub)`, 1569 bytes.
    pub kem: Vec<u8>,
    /// `ser(DH.pub)`, 33 bytes.
    pub dh: Vec<u8>,
    /// The account's seat-key counter; 0 for a guest.
    pub n: u32,
    /// Unix seconds.
    pub made: u64,
    /// 64 bytes.
    pub sig: Vec<u8>,
}

impl EndorsedPair {
    /// Lengths and origin, and `u` set only for a connection pair.
    pub fn check(&self) -> Result<(), Bad> {
        if !(origin::VAULT_SEAT..=origin::DESKTOP).contains(&self.origin) {
            return Err(Bad::Value("pair origin"));
        }
        if self.origin != origin::CONNECTION && self.u != 0 {
            return Err(Bad::Value("pair u"));
        }
        exact("pair kem", self.kem.len(), KEM_PUBLIC_BYTES)?;
        exact("pair dh", self.dh.len(), DH_PUBLIC_BYTES)?;
        exact("pair sig", self.sig.len(), SIG_BYTES)
    }

    /// `check`, and whether this origin may stand for a seat or entry of `m` (§11.8): the
    /// vault and a desktop pair name an account; a connection pair names its connection,
    /// which is `m` itself for a connection seat, and any connection of the account for an
    /// account's voice seat or browser keyholder.
    pub fn check_for(&self, m: &GkMember) -> Result<(), Bad> {
        self.check()?;
        let fits = match m {
            GkMember::Account(_) => true,
            GkMember::Conn(u) => self.origin == origin::CONNECTION && *u == self.u,
        };
        if fits {
            Ok(())
        } else {
            Err(Bad::Value("pair origin for this member"))
        }
    }
}

/// A signed header: the postcard body (§11.3) and its XEdDSA signature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderIn {
    /// 1 to `HEADER_MAX_BYTES` bytes.
    pub body: Vec<u8>,
    /// 64 bytes.
    pub sig: Vec<u8>,
}

impl HeaderIn {
    pub fn check(&self) -> Result<(), Bad> {
        if self.body.is_empty() {
            return Err(Bad::Length("header body"));
        }
        if self.body.len() > HEADER_MAX_BYTES {
            return Err(Bad::TooLarge("header body"));
        }
        exact("header sig", self.sig.len(), SIG_BYTES)
    }
}

/// One kh link of a walk (§4.4 rule 3); `parent` only for a Regenesis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkLinkIn {
    pub header: HeaderIn,
    pub parent: Option<HeaderIn>,
}

impl WalkLinkIn {
    pub fn check(&self) -> Result<(), Bad> {
        self.header.check()?;
        self.parent.as_ref().map_or(Ok(()), HeaderIn::check)
    }
}

/// The floor a member holds: its generation, place, header digest and the digest of the
/// header whose keyholder set it checks against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FloorRef {
    pub gen: [u8; 16],
    pub epoch: u32,
    pub join: u32,
    pub d: [u8; 32],
    pub kh: [u8; 32],
}

/// An epoch of a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EpochRef {
    pub gen: [u8; 16],
    pub epoch: u32,
}

/// A header's place, for `EpochNames`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NamesRef {
    pub gen: [u8; 16],
    pub epoch: u32,
    pub join: u32,
}

/// One current bucket version as the root commits to it: C1's `Leaf`, same postcard.
/// `pool` is C1's `Pool` as its variant index, and `via` C1's `Via` (`None` is `Row`,
/// `Some(from)` is `Ratchet { from }`): postcard writes both the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LeafIn {
    pub b: u64,
    pub v: u64,
    pub pool: u8,
    pub seats: u16,
    pub list: [u8; 32],
    pub via: Option<u64>,
}

impl LeafIn {
    pub fn check(&self) -> Result<(), Bad> {
        if self.pool > pool::CONNS {
            return Err(Bad::Value("leaf pool"));
        }
        at_most("leaf seats", usize::from(self.seats), BUCKET_SEATS)
    }
}

/// An inclusion path (§11.4): siblings from the bottom up. C1's `Path` holds `index` and
/// `n` as u64; a header's `buckets` is a u32, so these are too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathIn {
    pub index: u32,
    pub n: u32,
    pub siblings: Vec<[u8; 32]>,
}

impl PathIn {
    pub fn check(&self) -> Result<(), Bad> {
        if self.index >= self.n {
            return Err(Bad::Value("path index"));
        }
        at_most("path siblings", self.siblings.len(), PATH_MAX_SIBLINGS)
    }
}

/// One promotion's ratchet of a version (§3.5): `from` to `to` in epoch `e`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RatchetStep {
    pub e: u32,
    pub from: u64,
    pub to: u64,
}

/// How a member reaches `BK` of its current version: a seat welcome (1694) or a row (60)
/// to `(b, base_v)` under seed `s` from keyholder `from`, then the ratchet steps since.
///
/// Neither a welcome nor a row, only steps, when the member already holds `BK` of
/// `(b, base_v)`: a memory group keeps a welcome only until its `EpochIn` has gone out
/// (plan 2b), so after a lost push the ratchets since are all the relay can send. The
/// member takes such keying only for the version it holds; `s` and `from` are then unused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatKeying {
    pub b: u64,
    pub base_v: u64,
    pub s: u32,
    pub from: HolderRef,
    pub welcome: Option<Vec<u8>>,
    pub row: Option<Vec<u8>>,
    pub ratchets: Vec<RatchetStep>,
}

impl SeatKeying {
    /// At most one of `welcome` and `row`, each of its length, and ratchet steps that
    /// chain on from `base_v`: at least one step when there is neither.
    pub fn check(&self) -> Result<(), Bad> {
        match (&self.welcome, &self.row) {
            (Some(w), None) => exact("seat welcome", w.len(), SEAT_WELCOME_BYTES)?,
            (None, Some(r)) => exact("seat row", r.len(), ROW_BYTES)?,
            (None, None) if !self.ratchets.is_empty() => {}
            (None, None) => return Err(Bad::Value("seat keying: nothing to reach a key")),
            (Some(_), Some(_)) => return Err(Bad::Value("seat keying: a welcome and a row")),
        }
        let mut at = self.base_v;
        for step in &self.ratchets {
            if step.from != at {
                return Err(Bad::Value("ratchet steps"));
            }
            at = step.to;
        }
        Ok(())
    }

    /// The version the steps end at: the member's current one.
    pub fn current_v(&self) -> u64 {
        self.ratchets.last().map_or(self.base_v, |r| r.to)
    }
}

/// A seed welcome for the member (§3.2), under seed `s`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedWelcomeIn {
    pub s: u32,
    pub from: HolderRef,
    pub bytes: Vec<u8>,
}

impl SeedWelcomeIn {
    pub fn check(&self) -> Result<(), Bad> {
        exact("seed welcome", self.bytes.len(), SEED_WELCOME_BYTES)
    }
}

/// A self-row (kind 0, 60 B) or history row (kind 1, at most 16 KiB) an account keeps
/// (§3.11); stored `c:` groups only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfRowIn {
    pub group: String,
    pub gen: [u8; 16],
    pub seed: u32,
    pub sk: [u8; 8],
    pub sx: [u8; 8],
    pub kind: u8,
    pub sealed: Vec<u8>,
}

impl SelfRowIn {
    pub fn check(&self) -> Result<(), Bad> {
        check_group(&self.group)?;
        match self.kind {
            self_row::SELF_ROW => exact("self-row", self.sealed.len(), SELF_ROW_BYTES),
            self_row::HISTORY_ROW => {
                if self.sealed.len() <= AEAD_OVERHEAD {
                    Err(Bad::Length("history row"))
                } else if self.sealed.len() > HISTORY_ROW_MAX_BYTES {
                    Err(Bad::TooLarge("history row"))
                } else {
                    Ok(())
                }
            }
            _ => Err(Bad::Value("self-row kind")),
        }
    }
}

/// How a commit makes a version's seat list. Postcard: Ratchet 0, Keep 1, Seats 2.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionMake {
    /// The same seats as `(b, from_v)`, `BK` ratcheted from it (§3.5).
    Ratchet { from_v: u64 },
    /// The seats of `(b, from_v)` whose bit is set: bit i is its i-th seat in list order.
    Keep { from_v: u64, mask: u64 },
    /// These seats, in list order: only for a merge or a new Join bucket.
    Seats(Vec<GkSeat>),
}

/// A version a commit makes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionOut {
    pub b: u64,
    pub v: u64,
    pub pool: u8,
    pub make: VersionMake,
}

impl VersionOut {
    /// Pool, at most 62 seats, a `Keep` mask with a bit set and none past seat 62, and
    /// `Seats` in list order of the version's pool. The mask against the source's list is
    /// `kept`'s to check, where that list is known.
    pub fn check(&self) -> Result<(), Bad> {
        if self.pool > pool::CONNS {
            return Err(Bad::Value("version pool"));
        }
        match &self.make {
            VersionMake::Ratchet { .. } => Ok(()),
            VersionMake::Keep { mask, .. } => check_mask(*mask, BUCKET_SEATS),
            VersionMake::Seats(seats) => {
                if seats.is_empty() {
                    return Err(Bad::Count("version seats"));
                }
                at_most("version seats", seats.len(), BUCKET_SEATS)?;
                if !in_list_order(seats) {
                    return Err(Bad::Value("version seats order"));
                }
                if seats.iter().any(|s| s.m.pool() != self.pool) {
                    return Err(Bad::Value("version seats pool"));
                }
                Ok(())
            }
        }
    }
}

/// A seat welcome a Join commit makes: `seat` into `(b, v)` under seed `s`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomeOut {
    pub seat: GkSeat,
    pub b: u64,
    pub v: u64,
    pub s: u32,
    pub bytes: Vec<u8>,
}

impl WelcomeOut {
    pub fn check(&self) -> Result<(), Bad> {
        exact("welcome", self.bytes.len(), SEAT_WELCOME_BYTES)
    }
}

/// Rows to every seat of `(b, v)`, packed: 60 B per seat in the version's list order.
/// Bit i of `up` set: row i is under seed `s + 1` (a seed roll runs), else under `s`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowsOut {
    pub b: u64,
    pub v: u64,
    pub s: u32,
    pub up: u64,
    pub rows: Vec<u8>,
}

/// A seal of `CK_e` for `(b, v)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealOut {
    pub b: u64,
    pub v: u64,
    pub bytes: Vec<u8>,
}

impl SealOut {
    pub fn check(&self) -> Result<(), Bad> {
        exact("seal", self.bytes.len(), SEAL_BYTES)
    }
}

/// A keyring welcome to keyholder `to`; `from_kx` is its maker's `KX` (the old pair on a
/// KeyholdersReplace).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KrkOut {
    pub to: HolderRef,
    pub from_kx: [u8; 32],
    pub bytes: Vec<u8>,
}

impl KrkOut {
    pub fn check(&self) -> Result<(), Bad> {
        exact("keyring welcome", self.bytes.len(), KRK_WELCOME_BYTES)
    }
}

/// A due joiner the keyholder did not seat; `why` is a `join_refused` code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JoinRefused {
    pub seat: GkSeat,
    pub why: u8,
}

/// One part of an `EpochCommit`. The header is in part 0 only; `keyring` is a slice of
/// the keyring stream (`put_keyring_entry`: an opening commit's base or a Join's delta);
/// `seed_welcomes` are for the seats whose seed the new floor drops (validator rule 13).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitPiece {
    pub header: Option<HeaderIn>,
    pub versions: Vec<VersionOut>,
    pub drops: Vec<u64>,
    pub welcomes: Vec<WelcomeOut>,
    pub rows: Vec<RowsOut>,
    pub seals: Vec<SealOut>,
    pub seed_welcomes: Vec<SeedWelcomeOut>,
    pub keyring: Vec<u8>,
    pub krk: Vec<KrkOut>,
    pub refused: Vec<JoinRefused>,
}

/// A seed welcome a commit or a seed-roll page makes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedWelcomeOut {
    pub seat: GkSeat,
    pub bytes: Vec<u8>,
}

impl SeedWelcomeOut {
    pub fn check(&self) -> Result<(), Bad> {
        exact("seed welcome", self.bytes.len(), SEED_WELCOME_BYTES)
    }
}

/// A joiner in an `EpochDue`. `returning`: the relay holds a self-row or row under the
/// current seed, so it gets a row, not a welcome. A voice seat's user id is `keys.u`
/// (signed), never a relay field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Joiner {
    pub seat: GkSeat,
    pub ik: [u8; 32],
    pub keys: EndorsedPair,
    pub returning: bool,
}

impl Joiner {
    pub fn check(&self) -> Result<(), Bad> {
        self.keys.check_for(&self.seat.m)
    }
}

/// An exit in an `EpochDue`: its sequence number, seat and bucket.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExitIn {
    pub seq: u64,
    pub seat: GkSeat,
    pub b: u64,
}

/// A keyholder candidate to promote; the entry's `u` is `pair.u`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub m: GkMember,
    pub ik: [u8; 32],
    pub pair: EndorsedPair,
}

impl Candidate {
    pub fn check(&self) -> Result<(), Bad> {
        self.pair.check_for(&self.m)
    }
}

/// A seat owed a seed welcome, with its KEM key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedSeat {
    pub seat: GkSeat,
    pub ik: [u8; 32],
    pub keys: EndorsedPair,
}

impl SeedSeat {
    pub fn check(&self) -> Result<(), Bad> {
        self.keys.check_for(&self.seat.m)
    }
}

/// A version's seat list with each seat's DH key (`EpochLists`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListIn {
    pub b: u64,
    pub v: u64,
    pub seats: Vec<ListSeat>,
}

impl ListIn {
    /// 1 to 62 seats, in list order, each with a 33-byte key.
    pub fn check(&self) -> Result<(), Bad> {
        if self.seats.is_empty() {
            return Err(Bad::Count("list seats"));
        }
        at_most("list seats", self.seats.len(), BUCKET_SEATS)?;
        if !self.seats.windows(2).all(|w| w[0].seat < w[1].seat) {
            return Err(Bad::Value("list order"));
        }
        self.seats.iter().try_for_each(ListSeat::check)
    }
}

/// A keyring welcome to this keyholder, with its maker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KrkIn {
    pub from: HolderRef,
    pub bytes: Vec<u8>,
}

impl KrkIn {
    pub fn check(&self) -> Result<(), Bad> {
        exact("keyring welcome", self.bytes.len(), KRK_WELCOME_BYTES)
    }
}

/// One gated header's lists at its place (C1's `NamesList`). `added` is the postcard of
/// C1's `Vec<AddedSeat>`, at most 256 entries; `removed` is empty for a header that removes
/// nobody, else the postcard of C1's `Vec<SeatRef>`, at most 768 entries, each 33 B. Both
/// step `names_hash` (§11.3), so an opening that removes seats goes as its bare list too.
/// Decoded by voipc-crypto.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamesListIn {
    pub time: u64,
    pub epoch: u32,
    pub join: u32,
    pub added: Vec<u8>,
    pub removed: Vec<u8>,
}

impl NamesListIn {
    pub fn check(&self) -> Result<(), Bad> {
        names_added_count(&self.added)?;
        names_removed_count(&self.removed).map(|_| ())
    }
}

/// The entry count of `NamesListIn.removed`: 0 when empty, else the count a postcard
/// `Vec<SeatRef>` starts with, refused past `MAX_REMOVED`, or when the bytes are longer than
/// that many entries can be.
pub fn names_removed_count(removed: &[u8]) -> Result<usize, Bad> {
    if removed.is_empty() {
        return Ok(0);
    }
    if removed.len() > NAMES_REMOVED_MAX_BYTES {
        return Err(Bad::TooLarge("names removed"));
    }
    let (n, _) = varint_prefix(removed, "names removed count")?;
    if n > MAX_REMOVED as u64 {
        return Err(Bad::Count("names removed"));
    }
    Ok(n as usize)
}

/// The entry count a postcard `Vec<AddedSeat>` starts with, refused past `MAX_ADDED`, or
/// when the bytes are longer than that many entries can be.
pub fn names_added_count(added: &[u8]) -> Result<usize, Bad> {
    if added.len() > NAMES_ADDED_MAX_BYTES {
        return Err(Bad::TooLarge("names list"));
    }
    let (n, _) = varint_prefix(added, "names list count")?;
    if n > MAX_ADDED as u64 {
        return Err(Bad::Count("names list"));
    }
    Ok(n as usize)
}

/// A postcard varint (LEB128, at most 10 bytes for a u64) and the bytes it took.
fn varint_prefix(bytes: &[u8], what: &'static str) -> Result<(u64, usize), Bad> {
    let mut v: u64 = 0;
    for (i, &b) in bytes.iter().take(10).enumerate() {
        if i == 9 && b > 1 {
            return Err(Bad::Value(what));
        }
        v |= u64::from(b & 0x7f) << (7 * i);
        if b & 0x80 == 0 {
            return Ok((v, i + 1));
        }
    }
    if bytes.len() >= 10 {
        Err(Bad::Value(what))
    } else {
        Err(Bad::Truncated(what))
    }
}

/// One step of `names_hash` with its list digested: C1's `NamesStep`, same postcard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NamesStepIn {
    pub before: [u8; 32],
    pub time: u64,
    pub epoch: u32,
    pub join: u32,
    pub list: [u8; 32],
}

/// A kept chain's key under an epoch (C4): the chain seal of `owner`'s chain `chain` with
/// `index` 0, or 1 for a chain with a sharer's back-link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GkChainKey {
    pub owner: [u8; 16],
    pub chain: u32,
    pub index: u8,
    pub group: String,
    pub gen: [u8; 16],
    pub epoch: u32,
    pub sealed: Vec<u8>,
}

impl GkChainKey {
    pub fn check(&self) -> Result<(), Bad> {
        if self.index > 1 {
            return Err(Bad::Value("chain index"));
        }
        check_group(&self.group)?;
        exact("chain seal", self.sealed.len(), CHAIN_SEAL_BYTES)
    }
}

/// Who made a row to a seat (C4): history rows need that keyholder's `RB`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RowMaker {
    pub from: HolderRef,
    pub s: u32,
    pub b: u64,
    pub v: u64,
}

// ── The parts of the relay's multi-part messages (plan 1c) ────────────────
//
// Each message carries its sequence's group, part and last around one of these, as
// `EpochCommit` carries a `CommitPiece`; postcard writes a struct's fields inline, so a
// piece adds no byte. `Parts` takes them.

/// One part of `EpochIn`. Each `Option` sits in any one part, at most once a sequence;
/// `chain`, `walk`, `kh_before` and `self_rows` spread over parts (plan 13). `chain`:
/// contiguous headers after the floor, oldest first; `walk`: kh links newest first; `kh`:
/// the header `have.kh` names, on the first answer per connection to a fetch with `have`;
/// `kh_before`: with `kh`, the keyholder headers before it, newest first, each the parent
/// of the one before, back to the parent of the oldest KeyholdersReplace since the
/// generation's start or its last KeyholdersRemove, and at least `kh`'s parent when `kh`
/// is a KeyholdersAdd or a KeyholdersReplace; at most `KH_BEFORE_MOST`. They hold the pair
/// a Replace swapped out, which still keys the versions it kept, and the entries an Add's
/// or a Replace's `KRK` welcome may come from (RV); `opening`: the head epoch's opening
/// header when `head` is a Join; `past`: set when this answers one `at` entry, never taken
/// as a head.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InPiece {
    pub chain: Vec<HeaderIn>,
    pub walk: Vec<WalkLinkIn>,
    pub kh: Option<HeaderIn>,
    pub kh_before: Vec<HeaderIn>,
    pub head: Option<WalkLinkIn>,
    pub opening: Option<HeaderIn>,
    pub own_join: Option<HeaderIn>,
    pub leaf: Option<LeafIn>,
    pub path: Option<PathIn>,
    pub seal: Option<Vec<u8>>,
    pub seat: Option<SeatKeying>,
    pub seed_welcome: Option<SeedWelcomeIn>,
    pub self_rows: Vec<SelfRowIn>,
    pub past: Option<EpochRef>,
    pub pushed: bool,
}

/// One part of `EpochDue`. `kind` is a `due` code; `gated`: what the header must carry;
/// `seed_seats`: the seats of a seed-welcome page, and in a commit due every seat whose
/// seed the new floor would drop. The last three are what an opening's builder takes
/// beyond plan 1c (`build::OpeningAsk`, `build::Holding`): `finish`, every seat holds
/// the head's seed, so a running roll may finish; `pairs`, the pair of each keyholder of
/// the set, for its `KRK` welcome; `held`, the seats holding an older seed than the
/// head's, with that seed, as of this ask (every other seat holds the head's).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuePiece {
    pub kind: u8,
    pub parent: [u8; 32],
    pub deadline_ms: u32,
    pub keyring_at: (u32, u32),
    pub joins: Vec<Joiner>,
    pub exits: Vec<ExitIn>,
    pub exits_upto: u64,
    pub promote: Option<Candidate>,
    pub remove: Option<HolderRef>,
    pub gated: bool,
    pub roll_due: bool,
    pub seed_seats: Vec<SeedSeat>,
    pub finish: bool,
    pub pairs: Vec<EndorsedPair>,
    pub held: Vec<(GkSeat, u32)>,
}

/// One part of `KeyringIn`: a slice of the keyring stream, at most
/// `KEYRING_SLICE_MAX_BYTES`, and this keyholder's `KRK` welcome in one part.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyringPiece {
    pub krk: Option<KrkIn>,
    pub stream: Vec<u8>,
}

/// One part of `EpochNamesIn`: the lists asked or pushed (the openings that remove seats
/// among them, `removed` and all), the signed headers of pushed gated Joins (`joins`), and
/// `gone`, the step before the oldest list kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamesPiece {
    pub lists: Vec<NamesListIn>,
    pub joins: Vec<HeaderIn>,
    pub gone: Option<NamesStepIn>,
}

/// One part of `VoiceSeats`, at most `VOICE_SEATS_PER_FRAME` entries: each user's voice
/// seat, and who left. `whole`: the room's every seat, on the sequence to a joiner.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceSeatsPiece {
    pub seats: Vec<(UserId, GkSeat)>,
    pub gone: Vec<UserId>,
    pub whole: bool,
}

// ── VersionMake::Keep ─────────────────────────────────────────────────────

fn check_mask(mask: u64, seats: usize) -> Result<(), Bad> {
    if mask == 0 {
        return Err(Bad::Value("keep mask empty"));
    }
    if seats < 64 && (mask >> seats) != 0 {
        return Err(Bad::Value("keep mask past the list"));
    }
    Ok(())
}

/// The `Keep` mask of the seats of `list` (a version's list, in list order) that `keep`
/// says stay: bit i is `list[i]`. At most 62 seats, and at least one kept: a bucket left
/// with no seat is dropped (`CommitPiece.drops`), never kept empty.
pub fn keep_mask<T>(list: &[T], mut keep: impl FnMut(&T) -> bool) -> Result<u64, Bad> {
    at_most("keep list", list.len(), BUCKET_SEATS)?;
    let mask = list
        .iter()
        .enumerate()
        .filter(|(_, x)| keep(x))
        .fold(0u64, |m, (i, _)| m | (1 << i));
    check_mask(mask, list.len())?;
    Ok(mask)
}

/// The seats a `Keep { mask }` takes from `list`, the source version's list in list
/// order, in that order. Refused for a list over 62 seats, an empty mask, or a bit past
/// the list's end.
pub fn kept<T>(list: &[T], mask: u64) -> Result<impl Iterator<Item = &T> + '_, Bad> {
    at_most("keep list", list.len(), BUCKET_SEATS)?;
    check_mask(mask, list.len())?;
    Ok(list
        .iter()
        .enumerate()
        .filter(move |(i, _)| (mask >> *i) & 1 == 1)
        .map(|(_, x)| x))
}

// ── RowsOut packing ───────────────────────────────────────────────────────

impl RowsOut {
    /// Packs one row per seat of `(b, v)`, in its list order, each with whether it is
    /// under `s + 1`.
    pub fn pack<'a>(
        b: u64,
        v: u64,
        s: u32,
        rows: impl IntoIterator<Item = (&'a [u8], bool)>,
    ) -> Result<RowsOut, Bad> {
        let mut out = RowsOut {
            b,
            v,
            s,
            up: 0,
            rows: Vec::new(),
        };
        for (i, (row, up)) in rows.into_iter().enumerate() {
            if i >= BUCKET_SEATS {
                return Err(Bad::Count("rows"));
            }
            exact("row", row.len(), ROW_BYTES)?;
            out.rows.extend_from_slice(row);
            if up {
                out.up |= 1 << i;
            }
        }
        out.check()?;
        Ok(out)
    }

    /// The rows it holds, once `check` passed.
    pub fn count(&self) -> usize {
        self.rows.len() / ROW_BYTES
    }

    /// 1 to 62 whole rows, no `up` bit past the last, and `s + 1` a seed.
    pub fn check(&self) -> Result<(), Bad> {
        if self.rows.is_empty() || !self.rows.len().is_multiple_of(ROW_BYTES) {
            return Err(Bad::Length("rows"));
        }
        let n = self.count();
        at_most("rows", n, BUCKET_SEATS)?;
        if (self.up >> n) != 0 {
            return Err(Bad::Value("rows up past the last row"));
        }
        if self.up != 0 && self.s == u32::MAX {
            return Err(Bad::Value("rows seed"));
        }
        Ok(())
    }

    /// `check`, and one row for each of the version's `seats`.
    pub fn check_for(&self, seats: usize) -> Result<(), Bad> {
        self.check()?;
        if self.count() != seats {
            return Err(Bad::Count("rows for the version's seats"));
        }
        Ok(())
    }

    /// Each row, in list order, with the seed it is under.
    pub fn each(&self) -> Result<impl Iterator<Item = (&[u8; ROW_BYTES], u32)> + '_, Bad> {
        self.check()?;
        Ok(self
            .rows
            .as_chunks::<ROW_BYTES>()
            .0
            .iter()
            .enumerate()
            .map(move |(i, row)| (row, self.s + ((self.up >> i) & 1) as u32)))
    }
}

// ── Keyring stream (plan 1e) ──────────────────────────────────────────────

const KEYRING_LEN_BYTES: usize = 4;

fn keyring_entry_len(n: usize) -> Result<(), Bad> {
    if n < AEAD_OVERHEAD {
        Err(Bad::Length("keyring entry"))
    } else if n > KEYRING_MAX_BYTES - KEYRING_LEN_BYTES {
        Err(Bad::TooLarge("keyring entry"))
    } else {
        Ok(())
    }
}

/// Appends one entry to a keyring stream: `u32 BE len ‖ sealed`, the base first, then each
/// Join's delta in order. Refused past `KEYRING_MAX_BYTES` in all.
pub fn put_keyring_entry(stream: &mut Vec<u8>, sealed: &[u8]) -> Result<(), Bad> {
    keyring_entry_len(sealed.len())?;
    if stream.len() + KEYRING_LEN_BYTES + sealed.len() > KEYRING_MAX_BYTES {
        return Err(Bad::TooLarge("keyring stream"));
    }
    stream.extend_from_slice(&(sealed.len() as u32).to_be_bytes());
    stream.extend_from_slice(sealed);
    Ok(())
}

/// The entries of a keyring stream, borrowed from it, in order. It stops at the first bad
/// entry (short, over the cap, or cut off), after yielding that error once.
pub struct KeyringEntries<'a> {
    rest: &'a [u8],
    failed: bool,
}

impl<'a> KeyringEntries<'a> {
    fn step(&mut self) -> Result<&'a [u8], Bad> {
        let (len, after) = self
            .rest
            .split_first_chunk::<KEYRING_LEN_BYTES>()
            .ok_or(Bad::Truncated("keyring entry length"))?;
        let n = u32::from_be_bytes(*len) as usize;
        keyring_entry_len(n)?;
        if after.len() < n {
            return Err(Bad::Truncated("keyring entry"));
        }
        let (entry, rest) = after.split_at(n);
        self.rest = rest;
        Ok(entry)
    }
}

impl<'a> Iterator for KeyringEntries<'a> {
    type Item = Result<&'a [u8], Bad>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed || self.rest.is_empty() {
            return None;
        }
        let entry = self.step();
        self.failed = entry.is_err();
        Some(entry)
    }
}

/// Reads a keyring stream entry by entry, refused whole past `KEYRING_MAX_BYTES`.
pub fn keyring_entries(stream: &[u8]) -> Result<KeyringEntries<'_>, Bad> {
    if stream.len() > KEYRING_MAX_BYTES {
        return Err(Bad::TooLarge("keyring stream"));
    }
    Ok(KeyringEntries {
        rest: stream,
        failed: false,
    })
}

/// A `KeyringIn` sequence's stream, which runs from the receiver's `have` on: the entries
/// for joins `from..=to` of one epoch, join 0 being the base and join j > 0 that Join's
/// delta. Exactly that many entries, each with its join; none when `from > to`.
pub fn read_keyring(stream: &[u8], from: u32, to: u32) -> Result<Vec<(u32, &[u8])>, Bad> {
    let want = if from > to {
        0
    } else {
        u64::from(to - from) + 1
    };
    let mut out = Vec::new();
    for entry in keyring_entries(stream)? {
        let entry = entry?;
        if out.len() as u64 >= want {
            return Err(Bad::Count("keyring entries"));
        }
        out.push((from + out.len() as u32, entry));
    }
    if out.len() as u64 != want {
        return Err(Bad::Count("keyring entries"));
    }
    Ok(out)
}

/// A whole commit's `keyring`: exactly one entry, the base of an opening commit or the
/// delta of a Join.
pub fn commit_keyring(stream: &[u8]) -> Result<&[u8], Bad> {
    let mut entries = keyring_entries(stream)?;
    let one = entries.next().ok_or(Bad::Count("commit keyring"))??;
    if entries.next().is_some() {
        return Err(Bad::Count("commit keyring"));
    }
    Ok(one)
}

// ── Memory held (plan 1e caps) ────────────────────────────────────────────

/// The heap a decoded value holds beyond its own `size_of`. `Parts` charges each part
/// the larger of its frame's encoded bytes and this, so the caps of 1e bound memory as
/// well as the wire: a `Ratchet` version is 5 B encoded and 48 B decoded, a drop 1 B and
/// 8 B, and a part of 11,456 of them would otherwise hold ten times what it is charged.
///
/// Every type of this module has it; a part type sums its fields' `heap()`.
pub trait Footprint {
    /// No value of the type holds heap: a `Vec` of it is its capacity alone.
    const FLAT: bool = false;
    fn heap(&self) -> usize;
}

impl<T: Footprint> Footprint for Vec<T> {
    fn heap(&self) -> usize {
        let own = self.capacity().saturating_mul(mem::size_of::<T>());
        if T::FLAT {
            own
        } else {
            self.iter().fold(own, |n, x| n.saturating_add(x.heap()))
        }
    }
}

impl<T: Footprint> Footprint for Option<T> {
    const FLAT: bool = T::FLAT;
    fn heap(&self) -> usize {
        self.as_ref().map_or(0, Footprint::heap)
    }
}

impl<A: Footprint, B: Footprint> Footprint for (A, B) {
    const FLAT: bool = A::FLAT && B::FLAT;
    fn heap(&self) -> usize {
        self.0.heap().saturating_add(self.1.heap())
    }
}

impl Footprint for String {
    fn heap(&self) -> usize {
        self.capacity()
    }
}

impl<const N: usize> Footprint for [u8; N] {
    const FLAT: bool = true;
    fn heap(&self) -> usize {
        0
    }
}

/// Types that hold no heap. Each is `Copy`, which no type holding heap can be.
macro_rules! flat {
    ($($t:ty),* $(,)?) => {
        $(
            const _: () = {
                const fn copy<T: Copy>() {}
                copy::<$t>()
            };
            impl Footprint for $t {
                const FLAT: bool = true;
                fn heap(&self) -> usize {
                    0
                }
            }
        )*
    };
}

/// Types whose heap is their fields'. Every field is named (the pattern has no `..`), so
/// a field added later fails the build until it is listed here.
macro_rules! footprint {
    ($($t:ident { $($field:ident),* }),* $(,)?) => {
        $(impl Footprint for $t {
            fn heap(&self) -> usize {
                let $t { $($field),* } = self;
                0usize $(.saturating_add($field.heap()))*
            }
        })*
    };
}

flat!(
    (),
    bool,
    u8,
    u16,
    u32,
    u64,
    GkMember,
    GkSeat,
    GkWriter,
    HolderRef,
    FloorRef,
    EpochRef,
    NamesRef,
    LeafIn,
    RatchetStep,
    JoinRefused,
    ExitIn,
    NamesStepIn,
    RowMaker,
);

footprint!(
    ListSeat { seat, dh },
    EndorsedPair {
        origin,
        u,
        kem,
        dh,
        n,
        made,
        sig
    },
    HeaderIn { body, sig },
    WalkLinkIn { header, parent },
    PathIn { index, n, siblings },
    SeatKeying {
        b,
        base_v,
        s,
        from,
        welcome,
        row,
        ratchets
    },
    SeedWelcomeIn { s, from, bytes },
    SelfRowIn {
        group,
        gen,
        seed,
        sk,
        sx,
        kind,
        sealed
    },
    VersionOut { b, v, pool, make },
    WelcomeOut {
        seat,
        b,
        v,
        s,
        bytes
    },
    RowsOut { b, v, s, up, rows },
    SealOut { b, v, bytes },
    KrkOut { to, from_kx, bytes },
    SeedWelcomeOut { seat, bytes },
    Joiner {
        seat,
        ik,
        keys,
        returning
    },
    Candidate { m, ik, pair },
    SeedSeat { seat, ik, keys },
    ListIn { b, v, seats },
    KrkIn { from, bytes },
    NamesListIn {
        time,
        epoch,
        join,
        added,
        removed
    },
    GkChainKey {
        owner,
        chain,
        index,
        group,
        gen,
        epoch,
        sealed
    },
    CommitPiece {
        header,
        versions,
        drops,
        welcomes,
        rows,
        seals,
        seed_welcomes,
        keyring,
        krk,
        refused
    },
    InPiece {
        chain,
        walk,
        kh,
        kh_before,
        head,
        opening,
        own_join,
        leaf,
        path,
        seal,
        seat,
        seed_welcome,
        self_rows,
        past,
        pushed
    },
    DuePiece {
        kind,
        parent,
        deadline_ms,
        keyring_at,
        joins,
        exits,
        exits_upto,
        promote,
        remove,
        gated,
        roll_due,
        seed_seats,
        finish,
        pairs,
        held
    },
    KeyringPiece { krk, stream },
    NamesPiece { lists, joins, gone },
    VoiceSeatsPiece { seats, gone, whole },
);

impl Footprint for VersionMake {
    fn heap(&self) -> usize {
        match self {
            VersionMake::Seats(seats) => seats.heap(),
            VersionMake::Ratchet { .. } | VersionMake::Keep { .. } => 0,
        }
    }
}

// ── In-order parts (plan 1e) ──────────────────────────────────────────────

/// The multi-part kinds, each with its byte cap for a whole sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Seq {
    /// `EpochCommit`, at the relay.
    Commit,
    /// `EpochIn`.
    In,
    /// `EpochDue`.
    Due,
    /// `KeyringIn`.
    Keyring,
    /// `EpochNamesIn`.
    Names,
    /// `VoiceSeats`.
    VoiceSeats,
}

impl Seq {
    pub const fn cap(self) -> usize {
        match self {
            Seq::Commit => COMMIT_MAX_BYTES,
            Seq::In => IN_MAX_BYTES,
            Seq::Due => DUE_MAX_BYTES,
            Seq::Keyring => KEYRING_IN_MAX_BYTES,
            Seq::Names => NAMES_IN_MAX_BYTES,
            Seq::VoiceSeats => VOICE_SEATS_MAX_BYTES,
        }
    }
}

/// Why a partial sequence was thrown away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lost {
    /// A new part 0 came.
    Restart,
    /// A part did not follow it: a part is missing, or another sequence began without
    /// its part 0.
    Gap,
    /// It would pass its cap, or a part was over `PIECE_MAX_BYTES`.
    TooLarge,
}

/// Why a part was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotTaken {
    /// No sequence is open for it: the rest of a dropped one, or one whose part 0 never
    /// came. Ignore it; the drop was reported once.
    NotStarted,
    /// It did not follow the open sequence, which is dropped with it.
    Gap,
    /// Over `PIECE_MAX_BYTES`, or the sequence would pass its cap; dropped with it.
    TooLarge,
}

/// What became of this part.
#[derive(Debug, PartialEq, Eq)]
pub enum Part<K, T> {
    /// Held; the next part of its sequence may come.
    Held,
    /// The last part: every part of the sequence, in order.
    Whole(K, Vec<T>),
    NotTaken(NotTaken),
}

/// What one part did: the partial sequence it ended without finishing (if any), and what
/// became of the part itself. A receiver fetches again on a `dropped` sequence (the relay
/// sends none of a failed sequence's later parts), and answers a relay's own refusal.
#[must_use]
#[derive(Debug, PartialEq, Eq)]
pub struct Took<K, T> {
    pub dropped: Option<(K, Lost)>,
    pub part: Part<K, T>,
}

struct Open<K, T> {
    key: K,
    next: u16,
    charged: usize,
    parts: Vec<T>,
}

/// The parts of one (sender, group) and kind, taken in order (plan 1e): part k only right
/// after part k − 1 of the same sequence; a new part 0 drops a partial sequence; a part
/// that does not follow drops it; a sequence past its cap is dropped.
///
/// `K` tells two sequences of one group apart (a commit's `due`, a keyring's
/// `(gen, epoch, join)`; `()` where the group alone does). Each part is charged the larger
/// of its frame's encoded bytes and the heap its decoded value holds (`Footprint`), plus
/// `size_of::<T>()`: so neither the wire bytes nor the memory of a sequence passes its
/// cap, however small the parts or the items in them are.
pub struct Parts<K, T> {
    cap: usize,
    open: Option<Open<K, T>>,
}

impl<K: PartialEq, T: Footprint> Parts<K, T> {
    pub fn new(kind: Seq) -> Parts<K, T> {
        Parts::with_cap(kind.cap())
    }

    pub fn with_cap(cap: usize) -> Parts<K, T> {
        Parts { cap, open: None }
    }

    /// Bytes charged to the open sequence; 0 with none. For the per-connection and
    /// per-relay caps on open commits: it counts decoded memory, not only the wire.
    pub fn held(&self) -> usize {
        self.open.as_ref().map_or(0, |o| o.charged)
    }

    /// Drops the open sequence (a timeout, the head moved), returning its key.
    pub fn clear(&mut self) -> Option<K> {
        self.open.take().map(|o| o.key)
    }

    /// Takes part `part` of sequence `key`. `bytes` is the frame's encoded size; the part
    /// is charged the larger of that and `piece.heap()`, plus `size_of::<T>()`.
    pub fn take(&mut self, key: K, part: u16, last: bool, piece: T, bytes: usize) -> Took<K, T> {
        let charge = bytes.max(piece.heap()).saturating_add(mem::size_of::<T>());
        if part == 0 {
            let dropped = self.open.take().map(|o| (o.key, Lost::Restart));
            let part = if bytes > PIECE_MAX_BYTES || charge > self.cap {
                Part::NotTaken(NotTaken::TooLarge)
            } else if last {
                Part::Whole(key, vec![piece])
            } else {
                self.open = Some(Open {
                    key,
                    next: 1,
                    charged: charge,
                    parts: vec![piece],
                });
                Part::Held
            };
            return Took { dropped, part };
        }
        let Some(mut open) = self.open.take() else {
            return Took {
                dropped: None,
                part: Part::NotTaken(NotTaken::NotStarted),
            };
        };
        if open.key != key || open.next != part {
            return Took {
                dropped: Some((open.key, Lost::Gap)),
                part: Part::NotTaken(NotTaken::Gap),
            };
        }
        let charged = open.charged.saturating_add(charge);
        let next = part.checked_add(1);
        if bytes > PIECE_MAX_BYTES || charged > self.cap || (!last && next.is_none()) {
            return Took {
                dropped: Some((open.key, Lost::TooLarge)),
                part: Part::NotTaken(NotTaken::TooLarge),
            };
        }
        open.parts.push(piece);
        if last {
            return Took {
                dropped: None,
                part: Part::Whole(open.key, open.parts),
            };
        }
        open.charged = charged;
        open.next = next.unwrap_or(u16::MAX);
        self.open = Some(open);
        Took {
            dropped: None,
            part: Part::Held,
        }
    }
}

// ── Commits: cutting and joining ──────────────────────────────────────────

/// An `EpochCommit` frame around its piece at most: the variant index (2), the group's
/// length (2) and bytes, `due` (10), `part` (3), `last` (1).
pub fn commit_frame_overhead(group: &str) -> usize {
    2 + 2 + group.len() + 10 + 3 + 1
}

/// A piece with no items at most: the header's `Option` tag and nine `Vec` lengths, each
/// below 2^21 in one piece (3 bytes).
const PIECE_FIXED_BYTES: usize = 1 + 9 * 3;

fn encoded_len<T: Serialize + ?Sized>(x: &T) -> usize {
    postcard::serialize_with_flavor(x, postcard::ser_flavors::Size::default()).unwrap_or(usize::MAX)
}

struct Cutter {
    max: usize,
    done: Vec<CommitPiece>,
    cur: CommitPiece,
    used: usize,
}

impl Cutter {
    fn flush(&mut self) {
        self.done.push(mem::take(&mut self.cur));
        self.used = PIECE_FIXED_BYTES;
    }

    fn room(&mut self, n: usize) -> Result<(), Bad> {
        if n > self.max - PIECE_FIXED_BYTES {
            return Err(Bad::TooLarge("commit item"));
        }
        if self.used + n > self.max {
            self.flush();
        }
        self.used += n;
        Ok(())
    }
}

/// Cuts a whole commit into pieces of at most `max` encoded bytes each, in field order,
/// the header in the first: `max` is `PIECE_MAX_BYTES - commit_frame_overhead(group)`.
/// `join_commit` of the pieces gives the commit back.
pub fn cut_commit(whole: CommitPiece, max: usize) -> Result<Vec<CommitPiece>, Bad> {
    let header = whole.header.ok_or(Bad::Value("commit header"))?;
    let header_len = encoded_len(&header);
    if max <= PIECE_FIXED_BYTES + header_len {
        return Err(Bad::TooLarge("commit header"));
    }
    let mut cut = Cutter {
        max,
        done: Vec::new(),
        cur: CommitPiece {
            header: Some(header),
            ..CommitPiece::default()
        },
        used: PIECE_FIXED_BYTES + header_len,
    };
    macro_rules! fill {
        ($field:ident) => {
            for item in whole.$field {
                cut.room(encoded_len(&item))?;
                cut.cur.$field.push(item);
            }
        };
    }
    fill!(versions);
    fill!(drops);
    fill!(welcomes);
    fill!(rows);
    fill!(seals);
    fill!(seed_welcomes);
    let mut rest = &whole.keyring[..];
    while !rest.is_empty() {
        if cut.used >= cut.max {
            cut.flush();
        }
        let n = (cut.max - cut.used).min(rest.len());
        cut.cur.keyring.extend_from_slice(&rest[..n]);
        cut.used += n;
        rest = &rest[n..];
    }
    fill!(krk);
    fill!(refused);
    cut.done.push(cut.cur);
    Ok(cut.done)
}

impl CommitPiece {
    /// Every item's length and range; a receiver runs it on each part as it comes.
    pub fn check_items(&self) -> Result<(), Bad> {
        if let Some(h) = &self.header {
            h.check()?;
        }
        self.versions.iter().try_for_each(VersionOut::check)?;
        self.welcomes.iter().try_for_each(WelcomeOut::check)?;
        self.rows.iter().try_for_each(RowsOut::check)?;
        self.seals.iter().try_for_each(SealOut::check)?;
        self.seed_welcomes
            .iter()
            .try_for_each(SeedWelcomeOut::check)?;
        self.krk.iter().try_for_each(KrkOut::check)
    }

    /// A whole commit: a header, at most 256 welcomes and 256 refused joiners, at most one
    /// `KRK` welcome per keyholder, exactly one keyring entry, and every item's length.
    pub fn check_whole(&self) -> Result<(), Bad> {
        if self.header.is_none() {
            return Err(Bad::Value("commit header"));
        }
        at_most("commit welcomes", self.welcomes.len(), MAX_JOINERS)?;
        at_most("commit refused", self.refused.len(), MAX_JOINERS)?;
        at_most("commit keyring welcomes", self.krk.len(), MAX_KEYHOLDERS)?;
        commit_keyring(&self.keyring)?;
        self.check_items()
    }
}

/// The whole commit from its parts in order (`Part::Whole`): the header from part 0 and
/// no other, every list in part order, then `check_whole`. Each list grows once, to its
/// whole length, so the commit holds no more heap than its parts did (`Footprint`): at
/// most the sequence's charge again while the parts drain into it.
pub fn join_commit(parts: Vec<CommitPiece>) -> Result<CommitPiece, Bad> {
    let mut parts = parts.into_iter();
    let mut whole = parts.next().ok_or(Bad::Count("commit parts"))?;
    let rest = parts.as_slice();
    macro_rules! reserve {
        ($($field:ident),*) => {
            $(whole.$field.reserve_exact(rest.iter().map(|p| p.$field.len()).sum());)*
        };
    }
    reserve!(
        versions,
        drops,
        welcomes,
        rows,
        seals,
        seed_welcomes,
        keyring,
        krk,
        refused
    );
    for p in parts {
        if p.header.is_some() {
            return Err(Bad::Value("header after part 0"));
        }
        whole.versions.extend(p.versions);
        whole.drops.extend(p.drops);
        whole.welcomes.extend(p.welcomes);
        whole.rows.extend(p.rows);
        whole.seals.extend(p.seals);
        whole.seed_welcomes.extend(p.seed_welcomes);
        whole.keyring.extend(p.keyring);
        whole.krk.extend(p.krk);
        whole.refused.extend(p.refused);
    }
    whole.check_whole()?;
    Ok(whole)
}

#[cfg(test)]
mod tests;
