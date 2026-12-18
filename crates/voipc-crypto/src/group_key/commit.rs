//! The commit validator (docs/GROUP-KEY.md §9, plan 2c): what the relay
//! checks before it takes a commit, and what a keyholder runs on its own
//! commit before it sends it. Pure: a `GroupView` of what the relay holds
//! (its head, its seat lists, the due it asked for, each seat's seed as of
//! the ask) and a reassembled `Commit` in, the new state (`Applied`) or the
//! first rule broken (`Bad`) out.
//!
//! The relay cannot open anything a commit carries. What it checks is the
//! shape around the secrets: who signed, that the header follows its head,
//! that every seat list it holds rebuilds the signed bucket root, that every
//! seat it seated or let go is where the due said, and that each secret is
//! there exactly once at its exact size. What only a keyholder can check
//! (the keyring's contents, `made` ages, welcomes from the old pair) is
//! C3c's, through `take_keyring` and `check_carried`.
//!
//! Rules, by the numbers the relay reports (`EpochStale{CHECK}`):
//! 1 form, 2 signer, 3 kind, 4 chain, 5 time, 6 gated, 7 keyholders,
//! 8 versions, 9 root, 10 seats, 11 names, 12 seeds, 13 material,
//! 14 keyring, 15 caps, 16 version ids.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::ctx::{Group, GroupKind, MemberId, SeatRef, Version};
use super::header::{
    names_hash, Added, AddedSeat, HeaderV1, Keyholder, Kind, Removed, SignedHeader,
};
use super::keyring::{keyring_hash_next, keyring_hash_start};
use super::keys::{tag, Endorsement, Origin, SeatPublic};
use super::merkle::{list_digest, seat_dh, seat_record, Leaf, Pool, Via, BUCKET_SEATS};
use super::rules::{
    behind_ok, check_form, check_gated, check_keyholder_change, check_link, check_link_under,
    check_roll, check_signer, check_time, check_versions, check_voice_keyholders, regenesis_wait,
    replaced_entry, row_seed, Refusal, RowSeed, SeedRolls,
};
use super::timers::{COMMIT_MAX_BYTES, JOIN_BATCH_MAX, MAX_GUEST_KEYHOLDERS, REFRESH_SLICE};
use super::tree::BucketTree;
use super::welcome::{SEAT_WELCOME_BYTES, SMALL_WELCOME_BYTES};
use super::{CLOCK_SLACK, REGENESIS_WAIT, ROW_BYTES};

/// Rule 5's words for a Regenesis dated more than `CLOCK_SLACK` before the relay's clock.
pub const BACKDATED: &str = "a Regenesis dated further back than the clock slack";

/// The relay holds no pins: a signer is checked against the set alone.
const NO_PINS: &dyn Fn(&[u8; 16]) -> Option<[u8; 32]> = &|_| None;

// ── What the relay asked for ──────────────────────────────────────────────

/// The commit dues of §9 `EpochDue`. A seed-welcome page is no commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DueKind {
    Join,
    Exits,
    Refresh,
    Promote,
    Remove,
    Replace,
    Genesis,
    Regenesis,
    /// The opening that turns `gated` on, once every connection seat and
    /// guest keyholder is gone (plan 2d).
    Gate,
}

impl DueKind {
    /// The header kind a commit for this due carries (rule 3).
    pub fn header_kind(self) -> Kind {
        match self {
            DueKind::Join => Kind::Join,
            DueKind::Exits | DueKind::Refresh | DueKind::Gate => Kind::Fresh,
            DueKind::Promote => Kind::KeyholdersAdd,
            DueKind::Remove => Kind::KeyholdersRemove,
            DueKind::Replace => Kind::KeyholdersReplace,
            DueKind::Genesis => Kind::Genesis,
            DueKind::Regenesis => Kind::Regenesis,
        }
    }

    /// The wire code (plan 1a `DUE_*`); 8 is the seed-welcome page.
    pub fn code(self) -> u8 {
        match self {
            DueKind::Join => 0,
            DueKind::Exits => 1,
            DueKind::Refresh => 2,
            DueKind::Promote => 3,
            DueKind::Remove => 4,
            DueKind::Replace => 5,
            DueKind::Genesis => 6,
            DueKind::Regenesis => 7,
            DueKind::Gate => 9,
        }
    }

    pub fn from_code(c: u8) -> Option<DueKind> {
        [
            DueKind::Join,
            DueKind::Exits,
            DueKind::Refresh,
            DueKind::Promote,
            DueKind::Remove,
            DueKind::Replace,
            DueKind::Genesis,
            DueKind::Regenesis,
            DueKind::Gate,
        ]
        .into_iter()
        .find(|d| d.code() == c)
    }
}

/// A keyholder entry as the relay names it: its member id and raw `KX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HolderRef {
    pub m: MemberId,
    pub kx: [u8; 32],
}

impl HolderRef {
    pub fn of(k: &Keyholder) -> HolderRef {
        HolderRef { m: k.m, kx: k.kx }
    }
}

/// A pair with its endorsement (§11.8): a seat's, or a keyholder's.
#[derive(Clone)]
pub struct Pair {
    pub keys: SeatPublic,
    pub endorsement: Endorsement,
}

impl Pair {
    /// The raw 32 bytes of its X25519 key, as a header entry carries them.
    pub fn kx(&self) -> [u8; 32] {
        self.keys.dh_bytes()[1..].try_into().expect("33 bytes")
    }

    /// The keyholder entry this pair makes for `m` with identity `ik`, or
    /// `None` for a pair no keyholder of that kind of group may hold. The
    /// entry's `u` comes from the endorsement, never from a relay field: in
    /// voice every keyholder is a connection keyholder whose pair names
    /// `Conn(u)`; in text a desktop pair names the account itself.
    pub fn entry(&self, kind: GroupKind, m: MemberId, ik: [u8; 32]) -> Option<Keyholder> {
        let e = &self.endorsement;
        let u = match (kind, e.origin, e.m) {
            (GroupKind::Voice, Origin::Connection, MemberId::Conn(u)) => Some(u),
            (GroupKind::Text, Origin::Connection, MemberId::Conn(_)) => None,
            (GroupKind::Text, Origin::Desktop, a @ MemberId::Account(_)) if a == m => None,
            _ => return None,
        };
        Some(Keyholder {
            m,
            u,
            origin: e.origin as u8,
            n: e.n,
            ik,
            kx: self.kx(),
            tag_kk: self.keys.tag_kem(),
        })
    }
}

/// A seat the due asks to be seated: its keys, its endorsement and the `IK`
/// that made it. `returning`: the relay holds a self-row or row under the
/// current seed for it, so it gets a row, not a welcome.
#[derive(Clone)]
pub struct Joiner {
    pub seat: SeatRef,
    pub ik: [u8; 32],
    pub keys: SeatPublic,
    pub endorsement: Endorsement,
    pub returning: bool,
}

impl Joiner {
    /// Its entry in a gated header's `added`.
    pub fn added(&self) -> AddedSeat {
        AddedSeat {
            m: self.seat.m,
            ik: self.ik,
            tag_sk: self.seat.tag_sk,
            tag_sx: self.seat.tag_sx,
            n: self.endorsement.n,
            made: self.endorsement.made,
        }
    }
}

/// One exit of a closed batch (§5.4): its sequence number, its seat, the
/// bucket it sat in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Exit {
    pub seq: u64,
    pub seat: SeatRef,
    pub b: u64,
}

/// A keyholder the relay proposes (`Promote`), or the volunteer it asked
/// for a Genesis or Regenesis: member id, `IK` and keyholder pair.
#[derive(Clone)]
pub struct Candidate {
    pub m: MemberId,
    pub ik: [u8; 32],
    pub pair: Pair,
}

/// What `KeyholdReplace` asked: the old pair's `tag(KX)` and the new pair.
#[derive(Clone)]
pub struct ReplaceAsk {
    pub old: [u8; 8],
    pub pair: Pair,
}

/// One commit due, as the relay asked it (§9 `EpochDue`).
#[derive(Clone)]
pub struct Due {
    pub kind: DueKind,
    /// At most 256. A Genesis or Regenesis seats the volunteer's own seat
    /// this way: its one bucket (§5.1).
    pub joiners: Vec<Joiner>,
    /// The closed exit batch an opening due carries. A Join deals with
    /// none, and neither does a Genesis: a new generation seats nobody of
    /// the old one, so its header names no exit and the validator only
    /// reports the batch done (`Applied.exits_done`).
    pub exits: Vec<Exit>,
    /// The last `seq` of that batch: what the header's `exits_upto` becomes.
    pub exits_upto: u64,
    pub candidate: Option<Candidate>,
    pub remove: Option<HolderRef>,
    pub replace: Option<ReplaceAsk>,
    /// The `gated` the header must carry.
    pub gated: bool,
    pub volunteer: Option<Candidate>,
}

impl Due {
    /// A due of `kind` with nothing else in it.
    pub fn of(kind: DueKind, gated: bool) -> Due {
        Due {
            kind,
            joiners: vec![],
            exits: vec![],
            exits_upto: 0,
            candidate: None,
            remove: None,
            replace: None,
            gated,
            volunteer: None,
        }
    }
}

/// One current bucket version with its seat list, as the relay keeps it:
/// the seats sorted by their seat record (`list_order`), each once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub leaf: Leaf,
    pub seats: Vec<SeatRef>,
}

impl Listed {
    pub fn version(&self) -> Version {
        Version {
            b: self.leaf.b,
            v: self.leaf.v,
        }
    }
}

/// The order every seat list is kept, packed and masked in: by seat record
/// (§11.5), each seat once. Rows of a version go in this order, and bit `i`
/// of a `Keep` mask names its `i`-th seat.
pub fn list_order(seats: &mut Vec<SeatRef>) {
    seats.sort_by_key(seat_record);
    seats.dedup();
}

/// Whether `bits` sets a bit at `n` or above: past a list of `n` seats.
fn bits_beyond(bits: u64, n: usize) -> bool {
    u32::try_from(n)
        .ok()
        .and_then(|n| bits.checked_shr(n))
        .is_some_and(|rest| rest != 0)
}

fn in_list_order(seats: &[SeatRef]) -> bool {
    seats
        .windows(2)
        .all(|w| seat_record(&w[0]) < seat_record(&w[1]))
}

/// The relay's head, and the keyholder header its `kh` names (the head
/// itself when it sets keyholders).
#[derive(Clone, Copy)]
pub struct HeadView<'a> {
    pub head: &'a SignedHeader,
    pub kh: &'a SignedHeader,
}

/// What the relay holds of a group when a commit's last part comes.
pub struct GroupView<'a> {
    pub kind: GroupKind,
    pub id: &'a str,
    /// A `c:` group on a relay with accounts: kept in its database.
    pub stored: bool,
    /// `None` for a group that has no generation yet.
    pub head: Option<HeadView<'a>>,
    /// The head's versions with their lists, sorted by `b`.
    pub leaves: &'a [Listed],
    /// `ser(SX)` of each seat the relay holds, as it serves it in `EpochLists`: what the list
    /// digests of the versions a commit makes bind (§11.5). A due's joiners come with theirs.
    pub dh: &'a dyn Fn(&SeatRef) -> Option<[u8; 33]>,
    /// The newest seed each seated seat holds, as of when the due was
    /// asked (a seed welcome stored meanwhile does not fail the commit).
    pub held: &'a dyn Fn(&SeatRef) -> Option<u32>,
    pub due: &'a Due,
    /// The keyholder entry of the connection that sent the commit.
    pub by: HolderRef,
    /// The seed rolls as of the head.
    pub rolls: SeedRolls,
    /// Every generation this group had (a Genesis reuses none).
    pub known_gens: &'a [[u8; 16]],
    /// Whether a version id was used in the head's generation (§4.1).
    pub used_v: &'a dyn Fn(u64) -> bool,
    /// The relay's clock, unix seconds.
    pub now: u64,
    /// Voice: the user ids in the room.
    pub roster: &'a [u32],
    /// Since when no keyholder has been online: a Regenesis waits an hour, or nothing (only
    /// that none is online) after a set of connection entries alone
    /// (`rules::regenesis_wait`).
    pub no_keyholder_since: Option<u64>,
}

// ── What a keyholder sends ────────────────────────────────────────────────

/// How a commit makes a bucket version (plan 1a `VersionMake`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Make {
    /// A promotion's ratchet of the bucket's current version `from_v`, with
    /// its seats (§3.5).
    Ratchet { from_v: u64 },
    /// A re-version by rows: the seats of `(b, from_v)` whose bit is set, in
    /// list order.
    Keep { from_v: u64, mask: u64 },
    /// A new bucket: a Join's, or a merge or repack of other buckets' seats.
    /// In list order.
    Seats(Vec<SeatRef>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionOut {
    pub b: u64,
    pub v: u64,
    pub pool: Pool,
    pub make: Make,
}

/// A seat welcome to a new seat, seating it in `(b, v)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WelcomeOut {
    pub seat: SeatRef,
    pub b: u64,
    pub v: u64,
    pub s: u32,
    pub bytes: Vec<u8>,
}

/// Every row of one version, packed: 60 bytes per seat in list order; bit
/// `i` of `up` set puts row `i` under `s + 1` (a seed roll runs).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowsOut {
    pub b: u64,
    pub v: u64,
    pub s: u32,
    pub up: u64,
    pub rows: Vec<u8>,
}

impl RowsOut {
    /// Row `i`, and the seed it is under.
    pub fn row(&self, i: usize) -> Option<(&[u8], u64)> {
        let r = self.rows.get(i * ROW_BYTES..(i + 1) * ROW_BYTES)?;
        Some((r, u64::from(self.s) + ((self.up >> i) & 1)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealOut {
    pub b: u64,
    pub v: u64,
    pub bytes: Vec<u8>,
}

/// A seed welcome inside a commit: for a seat whose seed the new floor
/// drops, before any row to it (rule 13).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedWelcomeOut {
    pub seat: SeatRef,
    pub bytes: Vec<u8>,
}

/// A `KRK` welcome to one keyholder of the new set; `from_kx` names its
/// maker, the old pair on a Replace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KrkOut {
    pub to: HolderRef,
    pub from_kx: [u8; 32],
    pub bytes: Vec<u8>,
}

/// A joiner the keyholder left out, and why (plan 1a `JoinRefused` codes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub seat: SeatRef,
    pub why: u8,
}

/// A commit, reassembled from its parts. `keyring` is the one sealed part
/// it uploads: the base at an opening, the delta at a Join (the wire frames
/// it with its length; that framing is the wire's).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub body: Vec<u8>,
    pub sig: Vec<u8>,
    pub versions: Vec<VersionOut>,
    pub drops: Vec<u64>,
    pub welcomes: Vec<WelcomeOut>,
    pub rows: Vec<RowsOut>,
    pub seals: Vec<SealOut>,
    pub seed_welcomes: Vec<SeedWelcomeOut>,
    pub keyring: Vec<u8>,
    pub krk: Vec<KrkOut>,
    pub refused: Vec<Refused>,
}

/// Bytes of a `SeatRef` on the wire, at most.
const SEAT_BYTES: usize = 17 + 8 + 8;

impl Commit {
    /// What the commit weighs: every byte field, and the fixed fields around
    /// each, at their largest. What the 12 MB cap is counted on.
    pub fn bytes(&self) -> usize {
        let versions: usize = self
            .versions
            .iter()
            .map(|v| {
                26 + match &v.make {
                    Make::Seats(s) => s.len() * SEAT_BYTES,
                    _ => 0,
                }
            })
            .sum();
        self.body.len()
            + self.sig.len()
            + versions
            + self.drops.len() * 10
            + self
                .welcomes
                .iter()
                .map(|w| SEAT_BYTES + 25 + w.bytes.len())
                .sum::<usize>()
            + self.rows.iter().map(|r| 40 + r.rows.len()).sum::<usize>()
            + self.seals.iter().map(|s| 20 + s.bytes.len()).sum::<usize>()
            + self
                .seed_welcomes
                .iter()
                .map(|w| SEAT_BYTES + 3 + w.bytes.len())
                .sum::<usize>()
            + self.keyring.len()
            + self
                .krk
                .iter()
                .map(|k| 17 + 64 + 3 + k.bytes.len())
                .sum::<usize>()
            + self.refused.len() * (SEAT_BYTES + 1)
    }
}

// ── What the validator says ───────────────────────────────────────────────

/// The first rule a commit broke, with what the relay tells the keyholder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bad {
    /// 1 to 16, as the module doc lists them.
    pub rule: u8,
    pub detail: String,
}

impl std::fmt::Display for Bad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rule {}: {}", self.rule, self.detail)
    }
}

impl std::error::Error for Bad {}

fn bad<T>(rule: u8, detail: &str) -> Result<T, Bad> {
    Err(Bad {
        rule,
        detail: detail.to_string(),
    })
}

fn refused(rule: u8, r: Refusal) -> Bad {
    Bad {
        rule,
        detail: format!("{r:?}"),
    }
}

/// A commit the relay takes: the new state, for its store and its pushes.
pub struct Applied {
    pub header: SignedHeader,
    /// Every current leaf after the commit, sorted by `b`.
    pub leaves: Vec<Leaf>,
    /// The tree over them, built once: the snapshot cuts members' paths
    /// from it.
    pub tree: BucketTree,
    /// The versions this commit made, with their lists.
    pub made: Vec<Listed>,
    /// The versions no longer current: re-versioned, dropped, or every one
    /// at a Genesis or Regenesis.
    pub gone: Vec<Version>,
    /// The seats seated, and the version each sits in.
    pub seated: Vec<(SeatRef, Version)>,
    pub refused: Vec<Refused>,
    /// The exits dealt with, by `seq` (at a Genesis, the batch it closed).
    pub exits_done: Vec<u64>,
    /// Their seats.
    pub removed: Vec<SeatRef>,
    /// The new keyholder set, when the header sets one.
    pub keyholders: Option<Vec<Keyholder>>,
    pub rolls: SeedRolls,
    /// Seats whose held seed this commit moved: the new seats and those
    /// given a seed welcome in it.
    pub held: Vec<(SeatRef, u32)>,
}

// ── The validator ─────────────────────────────────────────────────────────

/// Rule 2's refusals; the keyholder change `check_signer` also runs is
/// rule 7's, but for the two clauses about the signer itself.
fn signer_refusal(r: Refusal) -> Bad {
    match r {
        Refusal::KeyholderChange(
            "a keyholder never signs its own removal"
            | "a KeyholdersReplace swaps its signer's own entry",
        ) => refused(2, r),
        Refusal::KeyholderChange(_) => refused(7, r),
        r => refused(2, r),
    }
}

/// What `check_link` refuses, by the rule it belongs to here.
fn link_refusal(r: Refusal) -> Bad {
    match r {
        Refusal::Names => refused(11, r),
        Refusal::GatedChanged => refused(6, r),
        Refusal::Chain("the seed does not follow") => refused(12, r),
        r => refused(4, r),
    }
}

/// Takes `commit` against what the relay holds, or names the first rule
/// it breaks. See the module doc for what each rule is.
pub fn validate(view: &GroupView, c: &Commit) -> Result<Applied, Bad> {
    let due = view.due;

    // 15: what costs nothing to count goes first.
    if due.joiners.len() > JOIN_BATCH_MAX
        || c.refused.len() > JOIN_BATCH_MAX
        || c.welcomes.len() > JOIN_BATCH_MAX
    {
        return bad(15, "more than 256 joiners");
    }
    if c.bytes() > COMMIT_MAX_BYTES {
        return bad(15, "over 12 MB");
    }

    // 1: form.
    let sh = check_form(&c.body, &c.sig, view.kind, view.id).map_err(|r| refused(1, r))?;
    if view.kind == GroupKind::Voice && !view.id.starts_with("r:") {
        return bad(1, "a voice group's id is an r: id");
    }
    let h = sh.header();
    let g = Group::new(view.kind, view.id, h.gen).map_err(|_| Bad {
        rule: 1,
        detail: "the group id has no valid shape".into(),
    })?;

    // 3: the kind asked for.
    if h.kind != due.kind.header_kind() {
        return bad(3, "not the kind of commit the relay asked for");
    }
    let anew = h.kind.starts_anew();
    let genesis = h.kind == Kind::Genesis;
    let join_like = h.kind == Kind::Join || anew;

    // 4: the chain.
    let head = if genesis {
        None
    } else {
        match view.head {
            Some(hv) => Some(hv),
            None => return bad(4, "no head to follow"),
        }
    };
    let ph = head.map(|hv| hv.head.header());
    if genesis {
        let same_gen = view.head.is_some_and(|hv| hv.head.header().gen == h.gen);
        if same_gen || view.known_gens.contains(&h.gen) {
            return bad(4, "a Genesis starts a generation this group never had");
        }
    } else if let Some(hv) = head {
        // A Regenesis waits what the head's set allows ("Fast new start",
        // `regenesis_wait`): after the parent's `time`, as members check it
        // (`check_link_under`), and with no keyholder online that long (under a set of
        // connection entries alone, no wait: only none online)
        if h.kind == Kind::Regenesis {
            check_link_under(hv.head, &sh, hv.kh).map_err(link_refusal)?;
            let wait = regenesis_wait(hv.kh.header(), h.time);
            let hour = wait >= REGENESIS_WAIT;
            if !view
                .no_keyholder_since
                .is_some_and(|t| view.now >= t.saturating_add(wait))
            {
                return bad(
                    4,
                    if hour {
                        "a Regenesis only after an hour with no keyholder online"
                    } else {
                        "a Regenesis only with no keyholder online"
                    },
                );
            }
        } else {
            check_link(hv.head, &sh).map_err(link_refusal)?;
        }
    }

    // 2: the signer.
    let old_set: &[Keyholder] = head.map_or(&[], |hv| &hv.kh.header().keyholders[..]);
    let by = view.by;
    if anew {
        let Some(vol) = &due.volunteer else {
            return bad(2, "no volunteer was asked");
        };
        let ik = check_signer(&sh, None, NO_PINS).map_err(signer_refusal)?;
        if h.signer != vol.m || ik != vol.ik {
            return bad(2, "not signed by the volunteer asked");
        }
        if by
            != (HolderRef {
                m: vol.m,
                kx: vol.pair.kx(),
            })
        {
            return bad(2, "not sent by the volunteer asked");
        }
    } else if let Some(hv) = head {
        check_signer(&sh, Some(hv.kh), NO_PINS).map_err(signer_refusal)?;
        let entry = old_set.iter().find(|k| HolderRef::of(k) == by);
        if !entry.is_some_and(|e| h.signer == by.m && sh.verify(&e.ik)) {
            return bad(2, "not signed by the keyholder that sent it");
        }
        let stays = h.keyholders.iter().any(|k| HolderRef::of(k) == by);
        if h.kind == Kind::KeyholdersRemove && !stays {
            return bad(2, "a KeyholdersRemove's signer stays in the set");
        }
        if h.kind == Kind::KeyholdersReplace && stays {
            return bad(2, "a KeyholdersReplace swaps its signer's own entry");
        }
    }

    // 5: time.
    check_time(h, view.now).map_err(|r| refused(5, r))?;
    if ph.is_some_and(|p| h.time < p.time) {
        return bad(5, "earlier than its parent");
    }
    // A Regenesis starts the set whose churn hour counts from its `time` (`regenesis_wait`):
    // dated further back than the slack, the next fast new start would come minutes on
    if h.kind == Kind::Regenesis && h.time.saturating_add(CLOCK_SLACK) < view.now {
        return bad(5, BACKDATED);
    }

    // 6: gated, as the header says it.
    check_gated(h, ph.map(|p| p.gated)).map_err(|r| match r {
        Refusal::GuestKeyholder => refused(7, r),
        r => refused(6, r),
    })?;
    if h.gated != due.gated {
        return bad(6, "not the gated the relay asked for");
    }

    // 7: keyholders.
    check_keyholders(view, h, old_set)?;

    // 8: versions.
    let before: &[Listed] = if anew { &[] } else { view.leaves };
    let by_b: HashMap<u64, &Listed> = before.iter().map(|l| (l.leaf.b, l)).collect();
    let in_use: HashSet<u64> = view.leaves.iter().map(|l| l.leaf.b).collect();
    let mut touched: HashSet<u64> = HashSet::new();
    for &b in &c.drops {
        if !by_b.contains_key(&b) || !touched.insert(b) {
            return bad(8, "a drop of a bucket not current, or twice");
        }
    }
    // Each seat's X25519 key, which every list digest binds (§11.5): a joiner's from its
    // endorsed keys, any other's as the relay keeps and serves it
    let joiner_dh: HashMap<SeatRef, [u8; 33]> = due
        .joiners
        .iter()
        .filter_map(|j| Some((j.seat, seat_dh(&j.keys.dh_bytes())?)))
        .collect();
    let dh_of = |s: &SeatRef| joiner_dh.get(s).copied().or_else(|| (view.dh)(s));
    let mut made: Vec<Listed> = Vec::with_capacity(c.versions.len());
    for vo in &c.versions {
        if !touched.insert(vo.b) {
            return bad(8, "one bucket twice");
        }
        made.push(make_version(&g, &by_b, &in_use, vo, &dh_of)?);
    }
    let mut after: Vec<(Leaf, &[SeatRef])> = before
        .iter()
        .filter(|l| !touched.contains(&l.leaf.b))
        .map(|l| (l.leaf, &l.seats[..]))
        .chain(made.iter().map(|l| (l.leaf, &l.seats[..])))
        .collect();
    after.sort_by_key(|(l, _)| l.b);
    let after_leaves: Vec<Leaf> = after.iter().map(|(l, _)| *l).collect();
    let checked_before: Vec<Leaf> = if genesis {
        vec![]
    } else {
        view.leaves.iter().map(|l| l.leaf).collect()
    };
    check_versions(h.kind, &checked_before, &after_leaves).map_err(|r| refused(8, r))?;
    // The exits the header deals with; a Genesis closes the batch without
    // naming it (`Due.exits`).
    let done: &[Exit] = if h.kind == Kind::Join {
        &[]
    } else {
        &due.exits
    };
    let exits: &[Exit] = if genesis { &[] } else { done };
    let exit_seats: HashSet<SeatRef> = exits.iter().map(|e| e.seat).collect();
    match h.kind {
        // New buckets only: `check_versions` refuses a Join's drop or
        // re-version, and a start has no current version to drop or keep.
        Kind::Join | Kind::Genesis | Kind::Regenesis => {}
        Kind::KeyholdersAdd => {
            let exit_bs: HashSet<u64> = before
                .iter()
                .filter(|l| l.seats.iter().any(|s| exit_seats.contains(s)))
                .map(|l| l.leaf.b)
                .collect();
            for vo in &c.versions {
                match vo.make {
                    Make::Ratchet { .. } => {}
                    Make::Keep { .. } if exit_bs.contains(&vo.b) => {}
                    _ => return bad(8, "a KeyholdersAdd re-versions by rows only for exits"),
                }
            }
            if c.drops.iter().any(|b| !exit_bs.contains(b)) {
                return bad(8, "a KeyholdersAdd drops only buckets its exits empty");
            }
        }
        Kind::KeyholdersRemove => {}
        Kind::Fresh | Kind::KeyholdersReplace => {
            let by_rows = made.iter().filter(|m| m.leaf.via == Via::Row).count();
            if due.kind == DueKind::Refresh && by_rows < after_leaves.len().div_ceil(REFRESH_SLICE)
            {
                return bad(
                    8,
                    "a refresh re-keys at least a twelfth of the buckets by rows",
                );
            }
        }
    }

    // 6, again: a gated group has no connections pool.
    if h.gated && after_leaves.iter().any(|l| l.pool == Pool::Conns) {
        return bad(6, "a gated group keeps a connections-pool bucket");
    }

    // 16: version ids.
    let mut new_v = HashSet::new();
    for m in &made {
        if (view.used_v)(m.leaf.v) || !new_v.insert(m.leaf.v) {
            return bad(16, "a version id used before in this generation");
        }
    }

    // 10: seats, as a whole.
    let touched_seats: HashSet<SeatRef> = before
        .iter()
        .filter(|l| touched.contains(&l.leaf.b))
        .flat_map(|l| l.seats.iter().copied())
        .collect();
    let joiners: HashMap<SeatRef, &Joiner> = due.joiners.iter().map(|j| (j.seat, j)).collect();
    let mut refused_seats = HashSet::new();
    for r in &c.refused {
        if !joiners.contains_key(&r.seat) || !refused_seats.insert(r.seat) {
            return bad(10, "a refusal of a seat the due did not ask, or twice");
        }
    }
    let mut placed: HashMap<SeatRef, Version> = HashMap::new();
    for m in &made {
        for s in &m.seats {
            if placed.insert(*s, m.version()).is_some() {
                return bad(10, "a seat in two leaves");
            }
        }
    }
    for s in placed.keys() {
        if touched_seats.contains(s) {
            if exit_seats.contains(s) {
                return bad(10, "an exited seat stays in a leaf");
            }
        } else if joiners.contains_key(s) {
            if refused_seats.contains(s) {
                return bad(10, "a refused joiner seated");
            }
            if !anew && (view.held)(s).is_some() {
                return bad(10, "a joiner already seated: a seat in two leaves");
            }
            if !join_like {
                return bad(10, "only a Join seats someone new");
            }
        } else if (view.held)(s).is_some() {
            return bad(10, "a seat in two leaves");
        } else {
            return bad(10, "a seat that was never seated nor asked for");
        }
    }
    for s in &touched_seats {
        if !exit_seats.contains(s) && !placed.contains_key(s) {
            return bad(10, "a seat dropped from every leaf without an exit");
        }
    }
    for e in exits {
        if !anew && !touched.contains(&e.b) {
            return bad(10, "an exited seat stays in a leaf");
        }
    }
    for j in &due.joiners {
        if !placed.contains_key(&j.seat) && !refused_seats.contains(&j.seat) {
            return bad(10, "a due joiner neither seated nor refused");
        }
    }
    let head_upto = ph.map_or(0, |p| p.exits_upto);
    let upto = if exits.is_empty() {
        head_upto
    } else {
        due.exits_upto.max(head_upto)
    };
    if h.exits_upto != upto || exits.iter().any(|e| e.seq > upto) {
        return bad(10, "exits_upto is not the last exit of the closed batch");
    }

    // 9: the root.
    let tree = BucketTree::new(&after_leaves).map_err(|_| Bad {
        rule: 9,
        detail: "leaves out of order".into(),
    })?;
    let seats: u64 = after_leaves.iter().map(|l| u64::from(l.seats)).sum();
    let conn_seats: u64 = after_leaves
        .iter()
        .filter(|l| l.pool == Pool::Conns)
        .map(|l| u64::from(l.seats))
        .sum();
    if tree.root() != h.bucket_root {
        return bad(9, "the relay's lists do not rebuild the bucket root");
    }
    if seats != u64::from(h.seats)
        || after_leaves.len() as u64 != u64::from(h.buckets)
        || conn_seats != u64::from(h.conn_seats)
    {
        return bad(9, "the counts are not the leaves'");
    }

    // 11: names.
    let seated: Vec<&Joiner> = due
        .joiners
        .iter()
        .filter(|j| placed.contains_key(&j.seat))
        .collect();
    let removed: Vec<SeatRef> = exits.iter().map(|e| e.seat).collect();
    match (&h.added, &h.removed) {
        (Added::List(a), Removed::List(r)) => {
            if a.len() != seated.len() {
                return bad(11, "added does not list exactly the new seats");
            }
            for entry in a {
                let Some(j) = joiners
                    .get(&entry.seat())
                    .filter(|j| placed.contains_key(&j.seat))
                else {
                    return bad(11, "added lists a seat this commit did not seat");
                };
                if entry.ik != j.ik {
                    return bad(11, "an added IK unlike its joiner's");
                }
                if *entry != j.added() {
                    return bad(11, "an added entry unlike its joiner's endorsement");
                }
            }
            let named: HashSet<&SeatRef> = r.iter().collect();
            if r.len() != removed.len() || !removed.iter().all(|s| named.contains(s)) {
                return bad(11, "removed does not list exactly the seats removed");
            }
            if genesis && h.names_hash != names_hash(None, h) {
                return bad(11, "names_hash does not start from the Genesis");
            }
        }
        (Added::Count(a), Removed::Count(r)) => {
            if *a as usize != seated.len() || *r as usize != removed.len() {
                return bad(11, "the counts are not the seats added and removed");
            }
        }
        _ => return bad(11, "lists in gated groups, counts in open ones"),
    }

    // 12: seeds.
    let seed_welcomed: HashSet<SeatRef> = c.seed_welcomes.iter().map(|w| w.seat).collect();
    let held_now = |s: &SeatRef| -> u32 {
        if (joiners.contains_key(s) && placed.contains_key(s)) || seed_welcomed.contains(s) {
            h.seed
        } else {
            (view.held)(s).unwrap_or(0)
        }
    };
    // A text roll ends at the first opening 24 h after its start (§5.6, RV q1-q2:1210)
    let ends = ph.is_some_and(|p| h.kind.opens_epoch() && !anew && view.rolls.ends(p, h.time));
    if let Some(p) = ph {
        check_roll(view.rolls, p, h).map_err(|r| refused(12, r))?;
        let started = h.seed > p.seed;
        let text_start = view.kind == GroupKind::Text && started && h.kind != Kind::Regenesis;
        if text_start && p.seed_floor != p.seed {
            return bad(12, "a text roll never starts over a running one");
        }
        if ends && h.seed_floor < h.seed {
            return bad(12, "a text seed roll runs past its 24 h");
        }
        if h.kind == Kind::KeyholdersReplace && h.seed_floor > p.seed_floor && !ends {
            return bad(12, "a KeyholdersReplace ends only a roll past its 24 h");
        }
        if !anew && h.seed_floor > p.seed_floor {
            for (_, list) in &after {
                if list.iter().any(|s| {
                    let n = held_now(s);
                    n < h.seed_floor && !behind_ok(p, n, ends)
                }) {
                    return if started {
                        bad(13, "a seat on a dropped seed has no seed welcome")
                    } else {
                        bad(12, "seed_floor rises before every seat holds the seed")
                    };
                }
            }
        }
    }

    // 13: material.
    let behind = |n: u32| ph.is_some_and(|p| behind_ok(p, n, ends));
    check_material(
        view,
        c,
        h,
        &made,
        &after_leaves,
        &placed,
        &joiners,
        &exit_seats,
        &behind,
    )?;

    // 14: the keyring.
    let chained = match (h.kind, ph) {
        (Kind::Join, Some(p)) => keyring_hash_next(&p.keyring_hash, &c.keyring),
        _ => keyring_hash_start(&c.keyring),
    };
    if chained != h.keyring_hash {
        return bad(14, "the keyring uploaded is not the one the header chains");
    }
    let new_krk = matches!(
        h.kind,
        Kind::Genesis
            | Kind::Regenesis
            | Kind::KeyholdersAdd
            | Kind::KeyholdersRemove
            | Kind::KeyholdersReplace
    );
    if new_krk {
        let mut to = HashSet::new();
        for k in &c.krk {
            if k.from_kx != by.kx {
                return bad(14, "a KRK welcome not from the signer's pair");
            }
            if k.bytes.len() != SMALL_WELCOME_BYTES {
                return bad(14, "a KRK welcome of another size");
            }
            if !h.keyholders.iter().any(|e| HolderRef::of(e) == k.to) || !to.insert(k.to) {
                return bad(14, "a KRK welcome to no entry of the new set, or twice");
            }
        }
        if to.len() != h.keyholders.len() {
            return bad(14, "an entry of the new set has no KRK welcome");
        }
    } else if !c.krk.is_empty() {
        return bad(14, "KRK welcomes where the KRK stays");
    }

    // A Genesis has no parent: `ph` is `None` there.
    let rolls = match ph {
        Some(p) => view.rolls.after(p, h),
        None => SeedRolls::at_start(h),
    };
    let mut held: Vec<(SeatRef, u32)> = seated.iter().map(|j| (j.seat, h.seed)).collect();
    held.extend(c.seed_welcomes.iter().map(|w| (w.seat, h.seed)));
    let gone: Vec<Version> = if anew {
        view.leaves.iter().map(Listed::version).collect()
    } else {
        before
            .iter()
            .filter(|l| touched.contains(&l.leaf.b))
            .map(Listed::version)
            .collect()
    };
    let seated = seated.iter().map(|j| (j.seat, placed[&j.seat])).collect();
    Ok(Applied {
        keyholders: h.kind.sets_keyholders().then(|| h.keyholders.clone()),
        leaves: after_leaves,
        tree,
        made,
        gone,
        seated,
        refused: c.refused.clone(),
        exits_done: done.iter().map(|e| e.seq).collect(),
        removed: done.iter().map(|e| e.seat).collect(),
        rolls,
        held,
        header: sh,
    })
}

/// The validator's fuzz entry (W1 wires it into `fuzz_group`): a commit
/// decoded from arbitrary bytes is checked against `view`. Whatever it
/// holds, the validator refuses it or takes it, and never panics. `None`
/// for bytes that are no commit, else the rule broken (0 for none).
#[cfg(any(test, fuzzing))]
pub fn fuzz_validate(view: &GroupView, data: &[u8]) -> Option<u8> {
    let c = postcard::from_bytes::<Commit>(data).ok()?;
    Some(validate(view, &c).map_or_else(|b| b.rule, |_| 0))
}

/// Rule 8 for one version: what it names exists, its seats come from where
/// its make says, it stays in its pool and holds at most 62.
fn make_version(
    g: &Group,
    by_b: &HashMap<u64, &Listed>,
    in_use: &HashSet<u64>,
    vo: &VersionOut,
    dh: &dyn Fn(&SeatRef) -> Option<[u8; 33]>,
) -> Result<Listed, Bad> {
    let current = |from_v: u64| -> Result<&Listed, Bad> {
        match by_b.get(&vo.b) {
            Some(o) if o.leaf.v == from_v && o.leaf.pool == vo.pool => Ok(o),
            _ => bad(8, "a version from one that is not current in its pool"),
        }
    };
    let (seats, via) = match &vo.make {
        Make::Ratchet { from_v } => (
            current(*from_v)?.seats.clone(),
            Via::Ratchet { from: *from_v },
        ),
        Make::Keep { from_v, mask } => {
            let o = current(*from_v)?;
            let n = o.seats.len();
            if *mask == 0 || bits_beyond(*mask, n) {
                return bad(8, "a Keep mask with no seat or past the list");
            }
            let seats = o
                .seats
                .iter()
                .enumerate()
                .filter(|(i, _)| (mask >> i) & 1 == 1)
                .map(|(_, s)| *s)
                .collect();
            (seats, Via::Row)
        }
        Make::Seats(list) => {
            if in_use.contains(&vo.b) {
                return bad(8, "a new bucket under a bucket id in use");
            }
            if list.is_empty() || !in_list_order(list) {
                return bad(8, "a new bucket's seats are empty or out of list order");
            }
            (list.clone(), Via::Row)
        }
    };
    if seats.len() > usize::from(BUCKET_SEATS) {
        return bad(8, "more than 62 seats in a version");
    }
    if seats.iter().any(|s| Pool::of(&s.m) != vo.pool) {
        return bad(8, "accounts and connections share a bucket");
    }
    let at = Version { b: vo.b, v: vo.v };
    // A seat the relay holds no key for hashes as 33 zero bytes: its leaf is not the
    // builder's, so rule 9's bucket root refuses the commit
    let list = list_digest(g, at, &seats, |s| Some(dh(s).unwrap_or([0; 33])))
        .expect("every seat has a key");
    Ok(Listed {
        leaf: Leaf {
            b: vo.b,
            v: vo.v,
            pool: vo.pool,
            seats: seats.len() as u16,
            list,
            via,
        },
        seats,
    })
}

/// Rule 7: the keyholder set changes as the due asked, and only so.
fn check_keyholders(view: &GroupView, h: &HeaderV1, old: &[Keyholder]) -> Result<(), Bad> {
    let due = view.due;
    let kind = view.kind;
    let set: &[Keyholder] = if h.kind.sets_keyholders() {
        &h.keyholders
    } else {
        old
    };
    match h.kind {
        Kind::Genesis | Kind::Regenesis => {
            let Some(vol) = &due.volunteer else {
                return bad(7, "no volunteer was asked");
            };
            match vol.pair.entry(kind, vol.m, vol.ik) {
                Some(e) if h.keyholders == [e] => {}
                _ => return bad(7, "the set is not exactly the volunteer's pair"),
            }
        }
        Kind::KeyholdersAdd => {
            check_keyholder_change(old, h).map_err(|r| refused(7, r))?;
            let added: Vec<&Keyholder> = h.keyholders.iter().filter(|k| !old.contains(k)).collect();
            let Some(cand) = &due.candidate else {
                return bad(7, "no candidate was proposed");
            };
            match cand.pair.entry(kind, cand.m, cand.ik) {
                Some(e) if added == [&e] => {}
                _ => return bad(7, "the entry added is not the candidate's pair"),
            }
        }
        Kind::KeyholdersRemove => {
            check_keyholder_change(old, h).map_err(|r| refused(7, r))?;
            let gone: Vec<HolderRef> = old
                .iter()
                .filter(|k| !h.keyholders.contains(k))
                .map(HolderRef::of)
                .collect();
            if due.remove.is_none_or(|t| gone != [t]) {
                return bad(7, "the entry removed is not the one the relay named");
            }
        }
        Kind::KeyholdersReplace => {
            let swap = replaced_entry(old, h).map_err(|r| refused(7, r))?;
            let Some(ask) = &due.replace else {
                return bad(7, "no replacement was asked");
            };
            if ask.pair.entry(kind, swap.old.m, swap.old.ik) != Some(swap.new) {
                return bad(7, "the new entry is not the pair KeyholdReplace endorsed");
            }
            let old_ser = [&[0x05u8][..], &swap.old.kx].concat();
            if tag(&old_ser) != ask.old || swap.old.kx != view.by.kx {
                return bad(7, "the entry swapped is not the one KeyholdReplace named");
            }
        }
        Kind::Fresh | Kind::Join => {}
    }
    check_voice_keyholders(h, old, view.roster).map_err(|r| refused(7, r))?;
    if kind == GroupKind::Text
        && set.iter().filter(|k| k.m.is_conn()).count() > MAX_GUEST_KEYHOLDERS
    {
        return bad(7, "more than 2 guest keyholders");
    }
    if h.gated && set.iter().any(|k| k.m.is_conn()) {
        return bad(7, "a guest keyholder in a gated group");
    }
    Ok(())
}

/// Rule 13: every secret the commit owes is there once, at its size, and
/// nothing else is.
#[allow(clippy::too_many_arguments)]
fn check_material(
    view: &GroupView,
    c: &Commit,
    h: &HeaderV1,
    made: &[Listed],
    after: &[Leaf],
    placed: &HashMap<SeatRef, Version>,
    joiners: &HashMap<SeatRef, &Joiner>,
    exit_seats: &HashSet<SeatRef>,
    behind: &dyn Fn(u32) -> bool,
) -> Result<(), Bad> {
    let is_new = |s: &SeatRef| joiners.contains_key(s) && placed.contains_key(s);
    let join_like = h.kind == Kind::Join || h.kind.starts_anew();

    // Seed welcomes: exactly the seats the new floor drops. A Join drops
    // none, and a Genesis or Regenesis seats nobody it did not welcome.
    if join_like && !c.seed_welcomes.is_empty() {
        return bad(13, "a Join, Genesis or Regenesis carries no seed welcome");
    }
    let mut seed_welcomed = HashSet::new();
    for w in &c.seed_welcomes {
        if w.bytes.len() != SMALL_WELCOME_BYTES {
            return bad(13, "a seed welcome of another size");
        }
        if !seed_welcomed.insert(w.seat) {
            return bad(13, "two seed welcomes to one seat");
        }
        let needed = !is_new(&w.seat)
            && !exit_seats.contains(&w.seat)
            && (view.held)(&w.seat).is_some_and(|s| s < h.seed_floor);
        if !needed {
            return bad(13, "a seed welcome the new floor does not need");
        }
    }

    // Welcomes: one to each new seat that is not returning.
    let mut welcomed = HashSet::new();
    for w in &c.welcomes {
        let Some(j) = joiners.get(&w.seat).filter(|_| is_new(&w.seat)) else {
            return bad(13, "a welcome to a seat this commit does not seat");
        };
        if j.returning {
            return bad(13, "a returning seat gets a row, not a welcome");
        }
        if !welcomed.insert(w.seat) {
            return bad(13, "two welcomes to one seat");
        }
        if w.s != h.seed || w.bytes.len() != SEAT_WELCOME_BYTES {
            return bad(13, "a welcome under another seed or of another size");
        }
        if placed.get(&w.seat) != Some(&Version { b: w.b, v: w.v }) {
            return bad(13, "a welcome to another version than its seat's");
        }
    }
    for (s, j) in joiners {
        if is_new(s) && !j.returning && !welcomed.contains(s) {
            return bad(13, "a new seat has no welcome");
        }
    }

    // Rows: one packed set per version re-keyed by rows, each row under the
    // seed its seat holds (or the new one, for a seat welcomed here, and for a
    // text seat left behind a roll that ended at its 24 h, `behind_ok`).
    let needs_rows = |m: &Listed| match m.leaf.via {
        Via::Ratchet { .. } => false,
        Via::Row if join_like => {
            (view.stored && m.leaf.pool == Pool::Accounts)
                || m.seats
                    .iter()
                    .any(|s| joiners.get(s).is_some_and(|j| j.returning))
        }
        Via::Row => true,
    };
    let by_version: HashMap<Version, &Listed> = made.iter().map(|m| (m.version(), m)).collect();
    let mut rowed = HashSet::new();
    for r in &c.rows {
        let at = Version { b: r.b, v: r.v };
        let Some(m) = by_version.get(&at).filter(|m| needs_rows(m)) else {
            return bad(13, "rows to a version that takes none from this commit");
        };
        if !rowed.insert(at) {
            return bad(13, "two sets of rows to one version");
        }
        let n = m.seats.len();
        if r.rows.len() != n * ROW_BYTES || bits_beyond(r.up, n) {
            return bad(13, "rows that do not cover the version's seats exactly");
        }
        for (i, s) in m.seats.iter().enumerate() {
            let want = if is_new(s) || seed_welcomed.contains(s) {
                h.seed
            } else {
                match (view.held)(s).map(|held| (held, row_seed(held, h))) {
                    Some((_, RowSeed::Row(x))) => x,
                    Some((held, RowSeed::WelcomeFirst(x))) if behind(held) => x,
                    _ => return bad(13, "a row before the seat's seed welcome"),
                }
            };
            if u64::from(r.s) + ((r.up >> i) & 1) != u64::from(want) {
                return bad(13, "a row under another seed than its seat holds");
            }
        }
    }
    if made
        .iter()
        .any(|m| needs_rows(m) && !rowed.contains(&m.version()))
    {
        return bad(
            13,
            "a version re-keyed by rows has none, or a stored Join lacks its rows",
        );
    }

    // Seals: one per version made (a Join), or per current version.
    let sealed_to: HashSet<Version> = if h.kind == Kind::Join {
        by_version.keys().copied().collect()
    } else {
        after.iter().map(|l| Version { b: l.b, v: l.v }).collect()
    };
    let mut sealed = HashSet::new();
    for s in &c.seals {
        let at = Version { b: s.b, v: s.v };
        if s.bytes.len() != ROW_BYTES || !sealed_to.contains(&at) || !sealed.insert(at) {
            return bad(13, "a seal of another size, to another version, or twice");
        }
    }
    if sealed.len() != sealed_to.len() {
        return bad(13, "a version has no seal");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
