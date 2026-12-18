//! Kept history under the group key (part 4): past epochs taken for reading (C1's
//! `take_past`), and the account's kept rows sealed again at a seat-key rotation (`Reseal`,
//! which `AccountSync` runs, since the relay answers it there; §5.11 step 2).
//!
//! What the relay sends for one `at` entry of an `EpochFetch`, each in the order asked (R1b),
//! inline with its budget's `RATE` refusal of a whole frame (R2 `gk_budget`): one `EpochIn`
//! sequence with `past` set, or one `EpochRefused{FETCH, NOT_STORED}` (`Kept::not_stored`).
//! In the `EpochIn` (`kh` and `chain` are not read):
//! - `head`: the header whose bucket root holds our seat's leaf then (§5.10 "from its seat
//!   at epoch `e`"): the past epoch's opening header, or for a seat a Join added after it,
//!   the epoch's last Join header, with `opening` then the epoch's opening header (C1
//!   `take_past_at`). An answer with no `head` has its opening header in `opening`;
//! - `walk`: the keyholder headers from the one `have.kh` names back to the one the past
//!   epoch's opening names, newest first, without the first (C1 `PastIn::khs`); with no
//!   `have`, or for another generation, the header is taken on the binding alone, and
//!   `walk` is empty, or for a Join under an opening that sets no keyholders, holds the
//!   header the opening names (the Join's signer is checked against it);
//! - `leaf` and `path`: our seat's leaf then, in the `head`'s bucket root;
//! - `seal`: that epoch's `CK` sealed to the leaf's version;
//! - `seat`: how our seat reaches `BK` of the leaf's version, a welcome or a row to its base
//!   under seed `s`, then the ratchets (only steps for a base this connection holds);
//! - `seed_welcome`: `s_m` of seed `s` for a row, from a seed roll;
//! - `self_rows`: the account's self-row of that seat and seed, and its history rows there.
//!
//! On the binding alone only our own `BK` counts (C1 `PastBk`, §5.10): by a row under the
//! self-row's `s_m` or a history row's `RB`, or by a welcome whose `s_m` is the self-row's.
//! A welcome or seed welcome alone binds only a sender the relay names (`bk_of`).
//!
//! Whatever does not come is given up by the reader (`AccountSync`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use voipc_protocol::gk::{self, InPiece, SelfRowIn};
use voipc_protocol::messages::{AccountRequest, ClientMessage};
use zeroize::Zeroizing;

use super::member::Member;
use super::{seat_keys, GkCtx, GkEpoch, GkOut, Who};
use crate::group_key::past::{anchors, take_past_at, PastBk, PastIn};
use crate::group_key::{
    check_form, history_row, open_history_row, open_seat_welcome, open_seed_welcome, open_self_row,
    ratchet, self_row, Group, GroupKind, HistoryEntry, Holder, Leaf, Me, MemberId, Path, Refusal,
    RowBase, SeatKeys, SeatRef, SignedHeader, Version,
};

/// Past epochs taken and not yet handed over, at most.
const TAKEN_MOST: usize = 1024;
/// Past epochs asked of the relay at once per group (four frames); the next frame goes once
/// as many are answered.
const OUT_MOST: usize = 4 * gk::FETCH_AT_MAX;
/// An ask out this long goes again when it is asked for again.
const AGAIN_MS: u64 = 10_000;
/// Kept frames a second across groups, and at once: under the relay's fetch budget (10/s,
/// burst 50, plan 1b), which the live fetches share.
const PACE_PER_SEC: u64 = 8;
const PACE_BURST: u64 = 16;
/// After a kept frame was refused `RATE`, none goes for this long.
const RATE_PAUSE_MS: u64 = 1_000;
/// Row bases one history row keeps at most (57 B each in 16 KiB).
const HISTORY_MOST: usize = 256;

/// A past epoch's key as a reader of kept history asks for it.
pub enum PastEpoch {
    Ready(GkEpoch),
    /// Asked: `GkOut::past_ready` says when it is answered (`past_epoch` then says how).
    Asked,
    /// Not to be had here: not a stored text group, or the relay had nothing that opens.
    Unknown,
}

/// A reply the relay owes for an `at` entry that went.
struct Owed {
    k: ([u8; 16], u32),
    /// The first entry of its frame.
    first: bool,
    /// The keyholder header the frame's `have.kh` named, where this device held it: the
    /// answer's walk leads back from it (C1's anchor). `None`: taken on the binding alone.
    anchor: Option<SignedHeader>,
}

/// A group's past epochs asked, `(gen, epoch)`.
#[derive(Default)]
struct Asks {
    /// Each not answered yet: when it went (ms), `None` while it waits to go (again).
    sent: BTreeMap<([u8; 16], u32), Option<u64>>,
    /// One per reply the relay owes, in the order the entries went: an entry asked again
    /// is owed twice. The relay answers in that order.
    order: VecDeque<Owed>,
}

impl Asks {
    /// The reply owed for `k`, taken from `order` with those before it (their replies were
    /// lost: a dropped sequence). `None` when none is owed for it.
    fn answered(&mut self, k: ([u8; 16], u32)) -> Option<Owed> {
        let at = self.order.iter().position(|o| o.k == k)?;
        self.order.drain(..at);
        self.order.pop_front()
    }
}

/// Kept frames that may go (`PACE_*`), in thousandths of a frame.
#[derive(Default)]
struct Pace {
    milli: u64,
    /// When `milli` was counted (ms), 0 before the first frame.
    at: u64,
    paused_until: u64,
}

impl Pace {
    /// Whether a frame may go at `now` (ms), counting it.
    fn take(&mut self, now: u64) -> bool {
        if now < self.paused_until {
            return false;
        }
        let full = PACE_BURST * 1000;
        self.milli = match self.at {
            0 => full,
            at => full.min(
                self.milli
                    .saturating_add(now.saturating_sub(at).saturating_mul(PACE_PER_SEC)),
            ),
        };
        self.at = now;
        if self.milli < 1000 {
            return false;
        }
        self.milli -= 1000;
        true
    }
}

/// What this connection holds of kept history.
#[derive(Default)]
pub(super) struct Kept {
    asks: HashMap<String, Asks>,
    /// Taken for reading, oldest first, for `past_epoch` to hand over.
    taken: VecDeque<GkEpoch>,
    /// Answered with nothing to take.
    none: HashSet<(String, [u8; 16], u32)>,
    /// Self-rows a kept read wrote this run (`take`).
    wrote: HashSet<Wrote>,
    /// Epochs answered on the binding alone (no anchor of the ask reached them) that wait for
    /// a try with one that does: when the first such answer came (ms).
    anchor_wait: HashMap<(String, [u8; 16], u32), u64>,
    pace: Pace,
}

/// A self-row by group, generation, seed and seat tags.
type Wrote = (String, [u8; 16], u32, [u8; 8], [u8; 8]);

fn bad(why: &'static str) -> Refusal {
    Refusal::Form(why)
}

/// `take`'s refusal on the binding alone where no key of our own opened: one an anchor may.
const NOT_OURS: &str = "no key of the leaf's version of our own";
/// How long an epoch answered on the binding alone waits for a try with an anchor that
/// reaches it, from its first such answer: the live answer brings the anchor within a few
/// round trips, and the account's sync tries again every few ticks (`GK_PAST_TICKS`). Past it,
/// or with a relay that withholds the live answer, the epoch is given up as before.
const ANCHOR_WAIT_MS: u64 = 20_000;

impl Kept {
    /// An `EpochIn` with `past`: never a head, the floor never moves for it. Taken only as
    /// the epoch asked for (C1 leaves that check to its caller), walked back from the anchor
    /// its frame went with; either way the host hears it answered.
    pub(super) fn past_in(
        &mut self,
        who: &mut Who,
        m: &mut Member,
        p: &InPiece,
        _c: &mut GkCtx,
        out: &mut GkOut,
    ) {
        let Some(past) = p.past else {
            return;
        };
        let Some(asks) = self.asks.get_mut(&m.t.group) else {
            return;
        };
        let k = (past.gen, past.epoch);
        let owed = asks.answered(k);
        if asks.sent.remove(&k).is_none() {
            // Nobody waits for it (or it came twice): only its place in the order counts
            self.send(who, m, out);
            return;
        }
        let key = (m.t.group.clone(), past.gen, past.epoch);
        let anchor = owed.and_then(|o| o.anchor);
        // Keyed by a row with neither a self-row nor a seed welcome: the member secret is not
        // here yet. A seat seated while its account was away gets it in a new Join's welcome
        // as it comes back (dive 3 F2), so the epoch is left unanswered: the account's sync
        // hands it over again a few times (`GK_PAST_TRIES`) before it gives it up
        let no_secret = p
            .seat
            .as_ref()
            .is_some_and(|k| k.row.is_some() && k.welcome.is_none())
            && p.seed_welcome.is_none()
            && p.self_rows.is_empty();
        // Taken on the binding alone while the relay uses the group key (`NOT_OURS`: no anchor
        // of the ask reached the epoch, §5.10) and keyed by what only an anchor lets count, a
        // welcome or a seed welcome with no self-row to show its `s_m` ours: left unanswered
        // too, for `ANCHOR_WAIT_MS`, so the sync's next try goes with an anchor that reaches
        // it. The ask went with none (this run held no keyholder header of the floor yet: a
        // sign-in's catch-up reads before the live answer), or with one older than the
        // epoch's set (a desktop's local floor, where the keyholders changed while it was
        // away). In `none` it was given up for the run (fix review P3-R1, review R2b-F1). Not
        // where this run holds the head and the next try goes with the same anchor: no answer
        // brings a better one (an epoch of another generation)
        let better = anchor.as_ref().is_none_or(|a| {
            m.head.is_none() || anchor_of(who, m).is_none_or(|next| next.d() != a.d())
        });
        let wants_anchor = better
            && who.on
            && p.seat.as_ref().is_some_and(|k| {
                k.welcome.is_some() || (k.row.is_some() && p.seed_welcome.is_some())
            });
        let now = crate::time::now_millis();
        let first = self.anchor_wait.remove(&key);
        let waits = wants_anchor
            && (first.is_some() || self.anchor_wait.len() < TAKEN_MOST)
            && first.is_none_or(|t| now < t.saturating_add(ANCHOR_WAIT_MS));
        match take(who, m, p, past, anchor.as_ref()) {
            Ok((k, row)) => {
                if let Some(r) = row {
                    if self
                        .wrote
                        .insert((r.group.clone(), r.gen, r.seed, r.sk, r.sx))
                    {
                        out.self_rows.push(r);
                    }
                }
                self.taken.push_back(k);
                if self.taken.len() > TAKEN_MOST {
                    self.taken.pop_front();
                }
            }
            Err(why) if no_secret => {
                tracing::debug!(group = %m.t.group, epoch = past.epoch, ?why, "a past epoch waits for its member secret");
                self.send(who, m, out);
                return;
            }
            Err(why) if waits && why == bad(NOT_OURS) => {
                tracing::debug!(group = %m.t.group, epoch = past.epoch, "a past epoch waits for an anchor");
                self.anchor_wait.insert(key, first.unwrap_or(now));
                self.send(who, m, out);
                return;
            }
            Err(why) => {
                tracing::debug!(group = %m.t.group, epoch = past.epoch, ?why, "a past epoch not taken");
                self.none.insert(key.clone());
            }
        }
        out.past_ready.push(key);
        self.send(who, m, out);
    }

    /// `EpochRefused{FETCH, NOT_STORED}`: the oldest reply owed, whose epoch is not to be had
    /// (the relay answers each `at` entry in the order asked); the next asks go.
    pub(super) fn not_stored(&mut self, who: &Who, m: &Member, out: &mut GkOut) {
        let Some(asks) = self.asks.get_mut(&m.t.group) else {
            return;
        };
        if let Some(o) = asks.order.pop_front() {
            if asks.sent.remove(&o.k).is_some() {
                let key = (m.t.group.clone(), o.k.0, o.k.1);
                self.none.insert(key.clone());
                out.past_ready.push(key);
            }
        }
        self.send(who, m, out);
    }

    /// `EpochRefused{FETCH, RATE}`: the oldest kept frame out, when none of it is answered
    /// yet. The relay refuses a fetch over its budget as it reads it, and answers every `at`
    /// entry of the frames before it first, so a `RATE` that finds the oldest frame
    /// unanswered is that frame's (unless a live fetch went just before it and was the one
    /// refused). Its asks go again after `RATE_PAUSE_MS`. `false`: the live fetch's.
    pub(super) fn rate(&mut self, m: &Member) -> bool {
        let Some(asks) = self.asks.get_mut(&m.t.group) else {
            return false;
        };
        if !asks.order.front().is_some_and(|o| o.first) {
            return false;
        }
        let mut first = true;
        while let Some(o) = asks.order.pop_front() {
            if !first && o.first {
                asks.order.push_front(o);
                break;
            }
            first = false;
            if let Some(sent) = asks.sent.get_mut(&o.k) {
                *sent = None;
            }
        }
        self.pace.paused_until = crate::time::now_millis().saturating_add(RATE_PAUSE_MS);
        true
    }

    /// History rows a live answer brought key nothing live: the relay seats the current seat
    /// there, and a past answer carries its own (`past_in`).
    pub(super) fn history_rows(
        &mut self,
        _who: &mut Who,
        _m: &mut Member,
        _rows: &[SelfRowIn],
        _out: &mut GkOut,
    ) {
    }

    /// A past epoch the member does not hold: taken, asked, or not to be had. An ask goes
    /// with the next `send` (`GroupKeying::past_asks`), and again once out `AGAIN_MS`.
    pub(super) fn past_epoch(
        &mut self,
        _who: &mut Who,
        m: &mut Member,
        gen: [u8; 16],
        epoch: u32,
    ) -> PastEpoch {
        let group = &m.t.group;
        if let Some(k) = self
            .taken
            .iter()
            .find(|k| k.group == *group && k.gen == gen && k.epoch == epoch)
        {
            return PastEpoch::Ready(k.clone());
        }
        let key = (group.clone(), gen, epoch);
        if m.t.kind != GroupKind::Text || !m.stored() || self.none.contains(&key) {
            return PastEpoch::Unknown;
        }
        let now = crate::time::now_millis();
        let asks = self.asks.entry(group.clone()).or_default();
        let sent = asks.sent.entry((gen, epoch)).or_insert(None);
        if sent.is_some_and(|t| now >= t.saturating_add(AGAIN_MS)) {
            // Its first reply stays owed: the relay answers both
            *sent = None;
        }
        PastEpoch::Asked
    }

    /// The asks of `m`'s group not out yet, in frames of 16 (fewer only when fewer wait),
    /// each once at most `OUT_MOST` are out with it and the pace lets one go. `have` is the
    /// floor where the relay uses the group key and this device holds the keyholder header it
    /// names, so the keyholder headers the relay sends lead back from that header (C1's anchor).
    pub(super) fn send(&mut self, who: &Who, m: &Member, out: &mut GkOut) {
        let Some(asks) = self.asks.get_mut(&m.t.group) else {
            return;
        };
        let now = crate::time::now_millis();
        loop {
            // Whole frames: the next goes once there is room for all of it
            let room = OUT_MOST.saturating_sub(asks.order.len());
            let due: Vec<([u8; 16], u32)> = asks
                .sent
                .iter()
                .filter(|(_, s)| s.is_none())
                .map(|(k, _)| *k)
                .take(gk::FETCH_AT_MAX)
                .collect();
            if due.is_empty() || due.len() > room || !self.pace.take(now) {
                return;
            }
            let anchor = anchor_of(who, m).cloned();
            let have = m
                .floor
                .as_ref()
                .filter(|_| anchor.is_some())
                .map(|f| gk::FloorRef {
                    gen: f.gen,
                    epoch: f.epoch,
                    join: f.join,
                    d: f.d,
                    kh: f.kh,
                });
            for (i, k) in due.iter().enumerate() {
                asks.sent.insert(*k, Some(now));
                asks.order.push_back(Owed {
                    k: *k,
                    first: i == 0,
                    anchor: anchor.clone(),
                });
            }
            out.send.push(ClientMessage::EpochFetch {
                group: m.t.group.clone(),
                have,
                at: due
                    .into_iter()
                    .map(|(gen, epoch)| gk::EpochRef { gen, epoch })
                    .collect(),
                seat: None,
            });
        }
    }

    /// The account's seat keys rotated: nothing here. Its kept rows are sealed again by
    /// `AccountSync` (`Reseal`), where the relay's answers come.
    pub(super) fn seat_keys_changed(
        &mut self,
        _who: &mut Who,
        _groups: &mut BTreeMap<String, Member>,
        _out: &mut GkOut,
    ) {
    }
}

/// The anchor a kept ask goes with: `have` names the floor only with the keyholder header it
/// names held here, as the relay walks back from that header, and the walk is checked from
/// it. With none held (a floor from the vault alone: a reloaded page before its live answer)
/// the answer is taken on the binding alone, and the relay sends it so (a Join's set).
fn anchor_of<'a>(who: &Who, m: &'a Member) -> Option<&'a SignedHeader> {
    m.floor
        .as_ref()
        .filter(|_| who.on)
        .and_then(|f| m.kh.as_ref().filter(|k| k.d() == f.kh))
}

/// A past answer's `CK`, by C1's `take_past_at`, as the epoch asked for, walked back from
/// `anchor` (or on the binding alone): at its opening header, or at a Join of it with the
/// opening. With it, the self-row to write where our seat's key came by a welcome's or a seed
/// welcome's `s_m` no self-row showed ours (`self_row_for`).
fn take(
    who: &Who,
    m: &Member,
    p: &InPiece,
    past: gk::EpochRef,
    anchor: Option<&SignedHeader>,
) -> Result<(GkEpoch, Option<SelfRowIn>), Refusal> {
    let group = &m.t.group;
    let form = |h: &gk::HeaderIn| {
        h.check().map_err(|_| bad("a header of the wrong size"))?;
        check_form(&h.body, &h.sig, GroupKind::Text, group)
    };
    // `head` and, with a Join there, `opening`; or the opening alone
    let (header, opening) = match (&p.head, &p.opening) {
        (Some(head), opening) => (form(&head.header)?, opening.as_ref().map(form).transpose()?),
        (None, Some(opening)) => (form(opening)?, None),
        (None, None) => return Err(bad("no opening header")),
    };
    if (header.header().gen, header.header().epoch) != (past.gen, past.epoch) {
        return Err(bad("not the epoch asked for"));
    }
    let khs = p
        .walk
        .iter()
        .map(|l| form(&l.header))
        .collect::<Result<Vec<_>, _>>()?;
    let (Some(leaf), Some(path), Some(seal)) = (&p.leaf, &p.path, &p.seal) else {
        return Err(bad("no leaf, path or seal"));
    };
    leaf.check().map_err(|_| bad("leaf"))?;
    path.check().map_err(|_| bad("path"))?;
    let leaf = Leaf::try_from(*leaf).map_err(|_| bad("leaf"))?;
    let path = Path::from(path.clone());
    let g = Group::new(GroupKind::Text, group, past.gen).map_err(|_| bad("group"))?;
    // On the binding alone, only a `BK` the relay could not have chosen
    let anchored = anchors(anchor, &header, opening.as_ref());
    let (bk, own, seeded) = bk_of(who, m, &g, &leaf, p, !anchored).ok_or(bad(if anchored {
        "no key of the leaf's version"
    } else {
        NOT_OURS
    }))?;
    let bk = if own {
        PastBk::Own(&bk)
    } else {
        PastBk::Relayed(&bk)
    };
    let pin = PastIn {
        header: &header,
        khs: &khs,
        leaf: &leaf,
        path: &path,
        seal,
    };
    let pe = take_past_at(GroupKind::Text, group, anchor, &pin, opening.as_ref(), bk)?;
    if (pe.group.gen(), pe.epoch.e) != (past.gen, past.epoch) {
        return Err(bad("not the epoch asked for"));
    }
    let open = opening.as_ref().unwrap_or(&header);
    let row = seeded
        .filter(|_| pe.anchored && m.stored())
        .and_then(|(seat, s_m)| {
            // Under a seed no higher than the epoch's (§3.11, as `Member::key_in`): the maker
            // holds that one, not one it never held, after its removal or above the head
            // (fix review P3-R1). No floor: a keying under the old seed keys epochs after
            // the floor rose (a row and its ratchets)
            let sk = p.seat.as_ref().filter(|sk| sk.s <= open.header().seed)?;
            let set = epoch_set(anchor, &khs, open)?;
            self_row_for(who, &g, sk, set, &seat, &s_m)
        });
    Ok((
        GkEpoch {
            group: group.clone(),
            gen: past.gen,
            epoch: past.epoch,
            d_e: pe.epoch.d_e,
            ck: pe.ck,
        },
        row,
    ))
}

/// The keyholder header whose set the past epoch stands on, as `take_past_at`'s walk from the
/// anchor reached it: the opening itself where it sets keyholders, else the header it names,
/// the anchor or one of the walk's links.
fn epoch_set<'a>(
    anchor: Option<&'a SignedHeader>,
    khs: &'a [SignedHeader],
    open: &'a SignedHeader,
) -> Option<&'a SignedHeader> {
    if open.header().kind.sets_keyholders() {
        return Some(open);
    }
    let want = open.kh();
    anchor
        .filter(|a| a.d() == want)
        .or_else(|| khs.iter().find(|k| k.d() == want))
}

/// The self-row for `s_m` of our seat `seat` under the keying's seed, which a seed welcome
/// gave and a row to the leaf's version opened by, or a welcome to that version (dive 3 P3).
/// An account seated while no device of it was there, back after a roll, reads the epochs
/// before it only through that welcome; with no self-row a seat-key rotation's history rows
/// leave that seed out (§5.11 step 2: they come from self-rows) and the welcome opens only
/// with the old KEM key, so those epochs were lost at the rotation. Written only as the live
/// path writes one (`Member::write_self_row`): the take was anchored and passed `confirm`,
/// the keying's maker is an entry of the set the walk reached, and its seed is no higher than
/// the epoch's (the caller's bound), so the relay alone, or a bucket-mate who knows `BK`,
/// cannot have chosen that `s_m`, nor a keyholder of that set under a seed past the ones it
/// held (one after its removal, or above the head). Under the epoch's own seed it derives
/// every seat's `s_m` anyway.
fn self_row_for(
    who: &Who,
    g: &Group,
    sk: &gk::SeatKeying,
    set: &SignedHeader,
    seat: &SeatRef,
    s_m: &[u8; 32],
) -> Option<SelfRowIn> {
    let keys = who.seat_keys.as_ref()?;
    if who.account.is_none() || seat.m.account() != who.account {
        return None;
    }
    let maker: MemberId = sk.from.m.into();
    let listed = set
        .header()
        .keyholders
        .iter()
        .any(|e| e.m == maker && e.kx == sk.from.kx);
    listed.then(|| SelfRowIn {
        group: g.id().to_string(),
        gen: g.gen(),
        seed: sk.s,
        sk: seat.tag_sk,
        sx: seat.tag_sx,
        kind: gk::self_row::SELF_ROW,
        sealed: self_row(g, sk.s, seat, keys.self_key(), s_m),
    })
}

/// `BK` of the leaf's version, and whether it is the device's own (C1 `PastBk`): held this
/// run in the floor's generation, else from the answer's keying, a welcome to one of our
/// seats or a row (`row_key`), and its ratchets. A welcome binds no more than its sender,
/// whom the relay names: it is our own only where its `s_m` is our self-row's (`self_s_m`).
/// With `own_only` (no anchor reaches the header, §5.10) only our own is given: the key
/// held this run is not (`Member::key_in` keeps one only once its seal's key passed
/// `confirm`, so it could be, RV). Last, the seat and `s_m` of a welcome not shown ours, or
/// of a seed welcome the row opened by (`row_key`).
fn bk_of(
    who: &Who,
    m: &Member,
    g: &Group,
    leaf: &Leaf,
    p: &InPiece,
    own_only: bool,
) -> Option<(Zeroizing<[u8; 32]>, bool, Option<Seeded>)> {
    let same_gen = m.floor.as_ref().is_some_and(|f| f.gen == g.gen()) && !own_only;
    if let Some(bk) = m.bks.get(&(leaf.b, leaf.v)).filter(|_| same_gen) {
        return Some((bk.clone(), false, None));
    }
    let sk = p.seat.as_ref().filter(|sk| sk.b == leaf.b)?;
    sk.check().ok()?;
    let from = Holder::from_raw(sk.from.m.into(), &sk.from.kx).ok()?;
    let base = Version {
        b: sk.b,
        v: sk.base_v,
    };
    let seats = seat_keys::mine(who, GroupKind::Text);
    let welcomed = sk.welcome.as_ref().and_then(|w| {
        let (seat, s_m, bk) = seats.iter().find_map(|me| {
            let (s_m, bk) = open_seat_welcome(g, sk.s, base, me, &from, w).ok()?;
            Some((me.keys.public().seat(me.m), s_m, bk))
        })?;
        let own = self_s_m(who, g, sk.s, &seat, p).is_some_and(|ours| same_secret(&ours, &s_m));
        // Not ours yet (no self-row shows it): its `s_m` for a self-row, as a seed welcome's
        // (`take`). An eager seat whose bucket was first re-keyed under the next seed reads
        // the epochs from its Join only by this welcome, which opens only with the KEM key
        // a rotation deletes (fix review P3-R2)
        (own || !own_only).then_some((bk, own, (!own).then_some((seat, s_m))))
    });
    let (mut bk, own, seeded) = match (welcomed, &sk.row) {
        (Some(got), _) => got,
        (None, Some(row)) => row_key(who, &seats, g, sk.s, &from, base, row, p, own_only)?,
        (None, None) if same_gen => (m.bks.get(&(sk.b, sk.base_v))?.clone(), false, None),
        (None, None) => return None,
    };
    let mut v = sk.base_v;
    for step in &sk.ratchets {
        bk = ratchet(g, step.e, Version { b: sk.b, v }, step.to, &bk);
        v = step.to;
    }
    (v == leaf.v).then_some((bk, own, seeded))
}

/// Our seat a welcome or seed welcome went to, and the `s_m` it carried.
type Seeded = (SeatRef, Zeroizing<[u8; 32]>);

/// `s_m` of our seat `seat` under seed `s` from the account's self-row in the answer, under
/// the self key or the old one while a rotation keeps it: only the account's devices seal
/// one, once a key under it passed `confirm` (`Member::write_self_row`).
fn self_s_m(
    who: &Who,
    g: &Group,
    s: u32,
    seat: &SeatRef,
    p: &InPiece,
) -> Option<Zeroizing<[u8; 32]>> {
    let account = who.account?;
    let keys = who.seat_keys.as_ref()?;
    if seat.m != MemberId::Account(account) {
        return None;
    }
    let self_keys = std::iter::once(keys.self_key()).chain(keys.old.as_ref().map(|o| o.self_key()));
    let rows: Vec<&SelfRowIn> = p
        .self_rows
        .iter()
        .filter(|r| {
            r.kind == gk::self_row::SELF_ROW
                && r.group == g.id()
                && r.gen == g.gen()
                && r.seed == s
                && (r.sk, r.sx) == (seat.tag_sk, seat.tag_sx)
                && r.check().is_ok()
        })
        .collect();
    self_keys
        .flat_map(|key| rows.iter().map(move |r| (key, r)))
        .find_map(|(key, r)| open_self_row(g, s, seat, key, &r.sealed).ok())
}

/// Equality of two secrets in time that does not depend on where they differ.
fn same_secret(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A row to one of our seats, opened by the row base `s_m` gives: from a seed welcome to it
/// (a seed roll), or for the account's seats by its rows (§3.11), a self-row's `s_m` with
/// that seat's private parts while this device holds them, or a history row once they are
/// gone. Rows are under the self key, or the old one while a rotation keeps it. With the
/// key, whether it is our own: by a self-row or history row it is; by a seed welcome, whose
/// maker the relay names, it is not, and with `own_only` that one is not tried. By a seed
/// welcome, also the seat it went to and its `s_m`.
#[allow(clippy::too_many_arguments)]
fn row_key(
    who: &Who,
    seats: &[Me],
    g: &Group,
    s: u32,
    from: &Holder,
    base: Version,
    row: &[u8],
    p: &InPiece,
    own_only: bool,
) -> Option<(Zeroizing<[u8; 32]>, bool, Option<Seeded>)> {
    let sw = p
        .seed_welcome
        .as_ref()
        .filter(|w| !own_only && w.s == s && w.check().is_ok());
    if let Some(sw) = sw {
        let maker = Holder::from_raw(sw.from.m.into(), &sw.from.kx).ok()?;
        let got = seats.iter().find_map(|me| {
            let s_m = open_seed_welcome(g, s, me, &maker, &sw.bytes).ok()?;
            let bk = RowBase::member_side(g, s, me, from, &s_m)
                .ok()?
                .open_row(base, row)
                .ok()?;
            Some((bk, me.keys.public().seat(me.m), s_m))
        });
        if let Some((bk, seat, s_m)) = got {
            return Some((bk, false, Some((seat, s_m))));
        }
    }
    let account = who.account?;
    let keys = who.seat_keys.as_ref()?;
    let self_keys: Vec<&[u8; 32]> = std::iter::once(keys.self_key())
        .chain(keys.old.as_ref().map(|o| o.self_key()))
        .collect();
    let ours = p
        .self_rows
        .iter()
        .filter(|r| r.group == g.id() && r.gen == g.gen() && r.seed == s && r.check().is_ok());
    for r in ours {
        let seat = SeatRef {
            m: MemberId::Account(account),
            tag_sk: r.sk,
            tag_sx: r.sx,
        };
        for key in &self_keys {
            let rb = if r.kind == gk::self_row::SELF_ROW {
                let Ok(s_m) = open_self_row(g, s, &seat, key, &r.sealed) else {
                    continue;
                };
                let me = seats.iter().find(|me| me.keys.public().seat(me.m) == seat);
                me.and_then(|me| RowBase::member_side(g, s, me, from, &s_m).ok())
            } else {
                let Ok(entries) = open_history_row(g, s, &seat, key, &r.sealed) else {
                    continue;
                };
                entries
                    .into_iter()
                    .find(|e| e.k == from.id())
                    .map(|e| RowBase::from_secret(g, s, seat.m, e.k, &e.rb))
            };
            if let Some(bk) = rb.and_then(|rb| rb.open_row(base, row).ok()) {
                return Some((bk, true, None));
            }
        }
    }
    None
}

// ── At a seat-key rotation (§5.11 step 2) ────────────────────────────────

/// The account's kept rows sealed again at a seat-key rotation, while the old keys are kept.
/// Every self-row and history row is listed (`SelfRowsList`), and those under the old self
/// key go again under the new one. For the old seat, a history row per group, generation and
/// seed keeps the row bases of every keyholder that made rows to it (`RowMakers`): its rows
/// open once its private parts are gone. Run one ask at a time by `AccountSync`; asking
/// again is harmless, since every row is kept once per seat, seed and kind.
#[derive(Default)]
pub(crate) struct Reseal {
    listed: bool,
    after: Option<Vec<u8>>,
    /// The old seat's `s_m` per group, generation and seed.
    s_m: BTreeMap<(String, [u8; 16], u32), Zeroizing<[u8; 32]>>,
    /// Groups and generations whose row makers are still to read, the first being read.
    makers: VecDeque<(String, [u8; 16])>,
    makers_after: Option<Vec<u8>>,
    /// Row bases of the group being read, per seed.
    entries: BTreeMap<u32, Vec<HistoryEntry>>,
}

impl Reseal {
    /// One whose listing is done: only row makers are read.
    pub(crate) fn listed() -> Reseal {
        Reseal {
            listed: true,
            ..Reseal::default()
        }
    }

    /// Self-rows this device writes for the old seat while its keys are kept (a welcome to
    /// it opened late, §5.11 step 2): their seeds get history rows too, by reading their
    /// group's row makers (again). `false` when none is the old seat's.
    pub(crate) fn own_rows(
        &mut self,
        keys: &SeatKeys,
        account: [u8; 16],
        rows: &[SelfRowIn],
    ) -> bool {
        let Some(old) = keys.old.as_ref() else {
            return false;
        };
        let old_seat = old.pair.public().seat(MemberId::Account(account));
        let mut any = false;
        for r in rows.iter().filter(|r| {
            r.kind == gk::self_row::SELF_ROW && (r.sk, r.sx) == (old_seat.tag_sk, old_seat.tag_sx)
        }) {
            let Ok(g) = Group::new(GroupKind::Text, &r.group, r.gen) else {
                continue;
            };
            let Ok(s_m) = open_self_row(&g, r.seed, &old_seat, keys.self_key(), &r.sealed) else {
                continue;
            };
            self.s_m.insert((r.group.clone(), r.gen, r.seed), s_m);
            // The group being read now is read again, for a seed its pages may have passed
            let at = (r.group.clone(), r.gen);
            if self.listed && !self.makers.iter().skip(1).any(|x| *x == at) {
                self.makers.push_back(at);
            }
            any = true;
        }
        any
    }

    /// Whether its next ask is a `SelfRowsList` page (else `RowMakers`).
    pub(crate) fn listing(&self) -> bool {
        !self.listed
    }

    /// The next ask; `None` once done, or once the old keys are gone (nothing opens then).
    pub(crate) fn next(&self, keys: &SeatKeys, account: [u8; 16]) -> Option<AccountRequest> {
        let old = keys.old.as_ref()?;
        if !self.listed {
            return Some(AccountRequest::SelfRowsList {
                after: self.after.clone(),
                limit: gk::SELF_ROWS_MAX as u16,
            });
        }
        let (group, gen) = self.makers.front()?;
        let seat = old.pair.public().seat(MemberId::Account(account));
        Some(AccountRequest::RowMakers {
            group: group.clone(),
            gen: *gen,
            sk: seat.tag_sk,
            sx: seat.tag_sx,
            after: self.makers_after.clone(),
        })
    }

    /// A page of `SelfRows`: what was under the old self key, sealed again under the new.
    pub(crate) fn rows_in(
        &mut self,
        keys: &SeatKeys,
        account: [u8; 16],
        rows: &[SelfRowIn],
        next: Option<Vec<u8>>,
    ) -> Vec<SelfRowIn> {
        let Some(old) = keys.old.as_ref() else {
            return Vec::new();
        };
        let me = MemberId::Account(account);
        let new_seat = keys.pair.public().seat(me);
        let old_seat = old.pair.public().seat(me);
        let mut again = Vec::new();
        for r in rows.iter().filter(|r| r.check().is_ok()) {
            let seat = SeatRef {
                m: me,
                tag_sk: r.sk,
                tag_sx: r.sx,
            };
            let Ok(g) = Group::new(GroupKind::Text, &r.group, r.gen) else {
                continue;
            };
            if seat == new_seat || !r.group.starts_with("c:") {
                continue;
            }
            let sealed = if r.kind == gk::self_row::SELF_ROW {
                // One already sealed again (an earlier pass) still gives the old seat's `s_m`
                let opened = open_self_row(&g, r.seed, &seat, old.self_key(), &r.sealed)
                    .map(|s_m| (s_m, true))
                    .or_else(|_| {
                        open_self_row(&g, r.seed, &seat, keys.self_key(), &r.sealed)
                            .map(|s_m| (s_m, false))
                    });
                let Ok((s_m, under_old)) = opened else {
                    continue;
                };
                let sealed = under_old.then(|| self_row(&g, r.seed, &seat, keys.self_key(), &s_m));
                if seat == old_seat {
                    self.s_m.insert((r.group.clone(), r.gen, r.seed), s_m);
                }
                sealed
            } else {
                open_history_row(&g, r.seed, &seat, old.self_key(), &r.sealed)
                    .ok()
                    .map(|e| history_row(&g, r.seed, &seat, keys.self_key(), &e))
            };
            if let Some(sealed) = sealed {
                again.push(SelfRowIn {
                    sealed,
                    ..r.clone()
                });
            }
        }
        // A page that moves on nothing is the end
        let more = next.is_some() && next != self.after && !rows.is_empty();
        self.after = next;
        if !more {
            self.listed = true;
            let mut groups: Vec<(String, [u8; 16])> = self
                .s_m
                .keys()
                .map(|(g, gen, _)| (g.clone(), *gen))
                .collect();
            groups.dedup();
            self.makers = groups.into();
        }
        again
    }

    /// A page of `RowMakers` for the group being read: at its last page, the old seat's
    /// history rows there, one per seed whose `s_m` it holds.
    pub(crate) fn makers_in(
        &mut self,
        keys: &SeatKeys,
        account: [u8; 16],
        makers: &[gk::RowMaker],
        next: Option<Vec<u8>>,
    ) -> Vec<SelfRowIn> {
        let (Some(old), Some((group, gen))) = (keys.old.as_ref(), self.makers.front().cloned())
        else {
            return Vec::new();
        };
        let Ok(g) = Group::new(GroupKind::Text, &group, gen) else {
            self.makers.pop_front();
            return Vec::new();
        };
        let me = Me {
            m: MemberId::Account(account),
            keys: &old.pair,
        };
        for mk in makers {
            let Some(s_m) = self.s_m.get(&(group.clone(), gen, mk.s)) else {
                continue;
            };
            let Ok(from) = Holder::from_raw(mk.from.m.into(), &mk.from.kx) else {
                continue;
            };
            let entries = self.entries.entry(mk.s).or_default();
            if entries.iter().any(|e| e.k == from.id()) {
                continue;
            }
            if let Ok(rb) = RowBase::member_side(&g, mk.s, &me, &from, s_m) {
                entries.push(HistoryEntry {
                    k: from.id(),
                    rb: Zeroizing::new(*rb.secret()),
                });
            }
        }
        let more = next.is_some() && next != self.makers_after && !makers.is_empty();
        self.makers_after = next;
        if more {
            return Vec::new();
        }
        self.makers.pop_front();
        self.makers_after = None;
        let seat = old.pair.public().seat(me.m);
        std::mem::take(&mut self.entries)
            .into_iter()
            .map(|(s, mut entries)| {
                entries.truncate(HISTORY_MOST);
                SelfRowIn {
                    group: group.clone(),
                    gen,
                    seed: s,
                    sk: seat.tag_sk,
                    sx: seat.tag_sx,
                    kind: gk::self_row::HISTORY_ROW,
                    sealed: history_row(&g, s, &seat, keys.self_key(), &entries),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
