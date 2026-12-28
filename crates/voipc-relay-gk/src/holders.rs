//! Keyholders on the relay (plan 2d "Keyholders", "Pass-over"): the volunteers among a
//! group's followers and their ranks, the set the head names with each entry's misses,
//! who a due goes to, who is promoted and whose removal is proposed.

use std::collections::{HashMap, HashSet, VecDeque};

use voipc_crypto::group_key::commit::{Candidate, HolderRef, Joiner, Pair};
use voipc_crypto::group_key::timers::{
    BROWSER_MAX_SEATS, COUNTER_STALE_SECS, KEYHOLDERS_ONLINE_MIN, MAX_GUEST_KEYHOLDERS,
    REMOVAL_AWAY_SECS, REMOVAL_MISSES, REMOVAL_WINDOW_MS,
};
use voipc_crypto::group_key::{GroupKind, Keyholder, MemberId, MAX_KEYHOLDERS};
use voipc_protocol::gk::{origin, platform};
use voipc_protocol::types::UserId;

/// A connection that offered to hold keys (`KeyholdVolunteer`), as the relay checked it.
#[derive(Clone)]
pub struct Volunteer {
    pub sid: UserId,
    /// A `platform` code.
    pub platform: u8,
    /// The account, or `Conn(sid)` for a guest.
    pub m: MemberId,
    /// Its identity key, raw.
    pub ik: [u8; 32],
    /// A desktop's keyholder pair (0x03), or the connection's seat pair (0x02).
    pub pair: Pair,
    /// Its own member seat, for a Genesis: the account's seat keys, or the connection pair.
    pub seat: Option<Joiner>,
    /// Its offer taken back after its entry resigned ("Help hold keys" off): online for its
    /// dues until a KeyholdersRemove takes the entry (it signs the promotion of whoever takes
    /// over), but no volunteer: never promoted nor asked to start anew, asked a due last, and
    /// an account desktop so keeps no browser or guest out (§5.6; `GroupState::volunteer`).
    pub off: bool,
}

impl Volunteer {
    /// Lower is better: account desktop, account browser, account browser hidden or in a
    /// call (`BROWSER_BUSY`, the fallback of choice 31), then the same three for guests.
    /// `None` where it may not hold this kind of group's keys (a phone in text). A voice
    /// room ranks nobody: it picks by user id (§5.9).
    pub fn rank(&self, kind: GroupKind) -> Option<u8> {
        if self.off {
            return None;
        }
        let guest = 3 * u8::from(self.m.is_conn());
        match (kind, self.platform) {
            (GroupKind::Voice, _) => Some(0),
            (_, platform::DESKTOP) => Some(guest),
            (_, platform::BROWSER) => Some(guest + 1),
            (_, platform::BROWSER_BUSY) => Some(guest + 2),
            _ => None,
        }
    }

    pub fn by(&self) -> HolderRef {
        HolderRef {
            m: self.m,
            kx: self.pair.kx(),
        }
    }

    pub fn candidate(&self) -> Candidate {
        Candidate {
            m: self.m,
            ik: self.ik,
            pair: self.pair.clone(),
        }
    }

    /// The entry its pair makes in a group of `kind`.
    pub fn entry(&self, kind: GroupKind) -> Option<Keyholder> {
        self.pair.entry(kind, self.m, self.ik)
    }

    fn browser(&self) -> bool {
        matches!(self.platform, platform::BROWSER | platform::BROWSER_BUSY)
    }

    /// A browser hidden or in a call: asked only when no other online entry is (choice 31).
    fn busy(&self) -> bool {
        self.platform == platform::BROWSER_BUSY
    }
}

/// How many dues in a row every online entry may let pass before somebody else may start anew
/// (`Holders::all_missed`). In a voice room that takes some 24 s; a stored group's new start
/// waits on top, as it does with no keyholder online (`GroupState::ask`).
const SILENT_ROUNDS: u32 = 3;

/// One entry's record: misses and declines in the last hour, when it was last asked,
/// since when it is away.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub missed: VecDeque<u64>,
    pub declined: VecDeque<u64>,
    pub asked_ms: u64,
    pub away_since: Option<u64>,
}

impl Stats {
    fn trim(&mut self, now: u64) {
        let old = now.saturating_sub(REMOVAL_WINDOW_MS);
        while self.missed.front().is_some_and(|t| *t < old) {
            self.missed.pop_front();
        }
        while self.declined.front().is_some_and(|t| *t < old) {
            self.declined.pop_front();
        }
    }

    /// Misses and declines this hour.
    pub fn count(&self) -> usize {
        self.missed.len() + self.declined.len()
    }
}

/// The set the head names, each entry's pair and record.
#[derive(Default)]
pub struct Holders {
    pub set: Vec<Keyholder>,
    /// By raw KX: the pair each entry holds, for its `KRK` welcome (`DuePiece.pairs`).
    pub pairs: HashMap<[u8; 32], Pair>,
    pub stats: HashMap<[u8; 32], Stats>,
    /// By raw KX: the rank its volunteer had when it was promoted (`Volunteer::rank`), for
    /// a hand-over while it is offline.
    pub rank: HashMap<[u8; 32], u8>,
    /// By raw KX: the device of an account's entry, where its session named one (a device
    /// removed from its account takes its entries with it).
    pub device: HashMap<[u8; 32], Vec<u8>>,
    /// Entries whose removal is proposed outright: their device was removed (plan 2d), or
    /// their account was banned, reset or deleted.
    pub forced: Vec<HolderRef>,
    /// Each account's newest seat-key counter and since when (unix ms): an entry below it
    /// for `COUNTER_STALE_SECS` is proposed for removal.
    pub newest: HashMap<[u8; 16], (u32, u64)>,
    /// Sessions whose entry declines every due here (its clock off, or a browser past its
    /// seat limit: `CLOCK`, `PLATFORM`): not online for any due, a promotion or a new
    /// start, until the session ends (dive 2 F2).
    pub unable: HashSet<UserId>,
    /// How many times in a row this session let a due pass and no other entry took it, and
    /// since when, unix ms (`all_missed`). A commit that lands ends every row.
    silent: HashMap<UserId, (u32, u64)>,
    /// Sessions that are `unable` for their silence alone (`give_up`).
    given_up: HashSet<UserId>,
    /// By raw KX: a voice room's entries whose member left it. Its app let go of the room's
    /// keys as it went, so one back before its removal landed is no keyholder online, and the
    /// removal goes on: asked, it could build nothing, and a due waited out its deadline.
    pub left: HashSet<[u8; 32]>,
    /// By raw KX: candidates a keyholder declined as such (`CANDIDATE`), not proposed again
    /// while this set stands: one refused volunteer stops no other due (dive 2 F3).
    pub refused: HashSet<[u8; 32]>,
    /// The online entries `seen` last counted: another online entry may take a candidate
    /// the ones before refused, so `refused` goes when they change (review C-P5).
    online_last: Vec<[u8; 32]>,
}

/// An entry's rank where no online volunteer gives it: what was recorded at its promotion,
/// else what its origin says (an account desktop's 0x03 pair, an account browser's 0x02,
/// a guest's 0x02 as a guest desktop).
fn entry_rank(k: &Keyholder, recorded: Option<u8>) -> u8 {
    recorded.unwrap_or(match (k.origin, k.m.is_conn()) {
        (origin::DESKTOP, _) => 0,
        (_, false) => 1,
        (_, true) => 3,
    })
}

/// A rank as the hand-over compares it: a browser hidden or in a call (2, 5) as the browser
/// it is (1, 4). Busy only puts it last when a due is asked (`pick`): no rule has it resign
/// for a shown browser of its kind, so a promotion over it would only grow the set, one
/// connected tab at a time, until no desktop finds room (choice 31: desktops stay first).
fn handed(rank: u8) -> u8 {
    rank - u8::from(rank % 3 == 2)
}

impl Holders {
    /// The set a taken header names; `pairs` gives a new entry's pair.
    pub fn set_to(&mut self, set: Vec<Keyholder>, mut pair: impl FnMut(&[u8; 32]) -> Option<Pair>) {
        for k in &set {
            if let std::collections::hash_map::Entry::Vacant(e) = self.pairs.entry(k.kx) {
                if let Some(p) = pair(&k.kx) {
                    e.insert(p);
                }
            }
            self.stats.entry(k.kx).or_default();
        }
        self.pairs.retain(|kx, _| set.iter().any(|k| k.kx == *kx));
        self.stats.retain(|kx, _| set.iter().any(|k| k.kx == *kx));
        self.rank.retain(|kx, _| set.iter().any(|k| k.kx == *kx));
        self.device.retain(|kx, _| set.iter().any(|k| k.kx == *kx));
        self.forced
            .retain(|r| set.iter().any(|k| HolderRef::of(k) == *r));
        self.left.retain(|kx| set.iter().any(|k| k.kx == *kx));
        // Another set may take a candidate this one refused
        if self.set.iter().map(|k| k.kx).ne(set.iter().map(|k| k.kx)) {
            self.refused.clear();
        }
        self.set = set;
    }

    pub fn clear(&mut self) {
        self.set.clear();
        self.pairs.clear();
        self.stats.clear();
        self.rank.clear();
        self.device.clear();
        self.forced.clear();
        self.left.clear();
    }

    /// The entries of `account` made on `device`: proposed for removal (plan 2d "device
    /// removed from its account").
    pub fn device_removed(&mut self, account: &[u8; 16], device: &[u8]) {
        for k in &self.set {
            let r = HolderRef::of(k);
            if k.m.account().as_ref() == Some(account)
                && self.device.get(&k.kx).is_some_and(|d| d == device)
                && !self.forced.contains(&r)
            {
                self.forced.push(r);
            }
        }
    }

    /// The entry a volunteer's pair is, if any.
    pub fn entry_of(&self, v: &Volunteer) -> Option<&Keyholder> {
        let kx = v.pair.kx();
        self.set.iter().find(|k| k.kx == kx && k.m == v.m)
    }

    /// Online entries: the volunteers among the followers whose pair is an entry they still
    /// hold the keys of.
    pub fn online<'a>(&self, vols: &'a HashMap<UserId, Volunteer>) -> Vec<&'a Volunteer> {
        let mut on: Vec<&Volunteer> = vols
            .values()
            .filter(|v| !self.unable.contains(&v.sid) && !self.left.contains(&v.pair.kx()))
            .filter(|v| self.entry_of(v).is_some())
            .collect();
        on.sort_by_key(|v| v.sid);
        on
    }

    /// Who a due goes to: an online entry not in `skip`, by fewest misses this hour, then
    /// rank, then least recently asked; a browser hidden or in a call only when no other is.
    pub fn pick<'a>(
        &mut self,
        kind: GroupKind,
        vols: &'a HashMap<UserId, Volunteer>,
        skip: &[UserId],
        now: u64,
    ) -> Option<&'a Volunteer> {
        for s in self.stats.values_mut() {
            s.trim(now);
        }
        let best = self
            .online(vols)
            .into_iter()
            .filter(|v| !skip.contains(&v.sid))
            .min_by_key(|v| {
                let s = self.stats.get(&v.pair.kx()).cloned().unwrap_or_default();
                (
                    v.busy(),
                    s.count(),
                    v.rank(kind).unwrap_or(u8::MAX),
                    s.asked_ms,
                    v.sid,
                )
            })?;
        self.stats.entry(best.pair.kx()).or_default().asked_ms = now;
        Some(best)
    }

    pub fn missed(&mut self, kx: &[u8; 32], now: u64) {
        self.stats.entry(*kx).or_default().missed.push_back(now);
    }

    pub fn declined(&mut self, kx: &[u8; 32], now: u64) {
        self.stats.entry(*kx).or_default().declined.push_back(now);
    }

    /// Nobody took a due: `passed` were asked. Since when (unix ms) no online entry has
    /// answered, once each let `SILENT_ROUNDS` in a row pass and somebody else here can start
    /// anew: an app that offers to hold keys and then answers nothing would else keep
    /// everybody who comes without them for as long as it stays (`give_up`).
    pub fn all_missed(
        &mut self,
        kind: GroupKind,
        vols: &HashMap<UserId, Volunteer>,
        gated: bool,
        passed: &[UserId],
        now: u64,
    ) -> Option<u64> {
        let on: Vec<UserId> = self.online(vols).iter().map(|v| v.sid).collect();
        for sid in on.iter().filter(|s| passed.contains(s)) {
            self.silent.entry(*sid).or_insert((0, now)).0 += 1;
        }
        let mut since = None;
        for sid in &on {
            let (_, t) = self.silent.get(sid).filter(|(n, _)| *n >= SILENT_ROUNDS)?;
            since = since.max(Some(*t));
        }
        let without = self.unable.iter().chain(&on).copied().collect();
        starter(kind, vols, gated, &without)?;
        since
    }

    /// The online entries are `unable` from now on, for their silence.
    pub fn give_up(&mut self, vols: &HashMap<UserId, Volunteer>) {
        let on: Vec<UserId> = self.online(vols).iter().map(|v| v.sid).collect();
        self.unable.extend(&on);
        self.given_up.extend(on);
    }

    /// With nobody else left to start anew, the silent ones are asked again: they may only
    /// have had a bad link for a while.
    pub fn forgive_silent(&mut self) {
        for sid in std::mem::take(&mut self.given_up) {
            self.unable.remove(&sid);
            self.silent.remove(&sid);
        }
    }

    /// A commit landed: somebody answers.
    pub fn answered(&mut self) {
        self.silent.clear();
    }

    /// `sid`'s session ended.
    pub fn gone(&mut self, sid: UserId) {
        self.unable.remove(&sid);
        self.silent.remove(&sid);
        self.given_up.remove(&sid);
    }

    /// Marks who is away from now on (or back).
    pub fn seen(&mut self, vols: &HashMap<UserId, Volunteer>, now: u64) {
        let on: Vec<[u8; 32]> = self.online(vols).iter().map(|v| v.pair.kx()).collect();
        if on != self.online_last {
            self.refused.clear();
            self.online_last = on.clone();
        }
        // An entry's pair the relay lost (a stop between a head move and the write of the
        // entries, dive 4 F5) comes back with the entry's own volunteer: its pair is that
        // entry's (`entry_of` matched it), which other keyholders need for a `KRK` welcome
        let lost: Vec<([u8; 32], Pair)> = self
            .online(vols)
            .iter()
            .filter(|v| !self.pairs.contains_key(&v.pair.kx()))
            .map(|v| (v.pair.kx(), v.pair.clone()))
            .collect();
        self.pairs.extend(lost);
        for k in &self.set {
            let s = self.stats.entry(k.kx).or_default();
            if on.contains(&k.kx) {
                s.away_since = None;
            } else if s.away_since.is_none() {
                s.away_since = Some(now);
            }
        }
    }

    /// An entry whose removal the relay proposes now, if any (plan 2d): three misses or
    /// declines this hour, a desktop (0x03) away seven days, a connection pair's entry
    /// (0x02: a guest's or an account browser's, by origin) offline, a browser past 10 000
    /// seats, a guest before the gate turns on, its device removed from its account, its
    /// counter below its account's newest for seven days. Never the last entry. Only an
    /// entry `ok` takes: one another online entry can sign (rule 2 keeps a Remove's signer
    /// in the set), so an entry no other can remove never holds up the dues behind it.
    pub fn removal_where(
        &mut self,
        vols: &HashMap<UserId, Volunteer>,
        seats: usize,
        gate_wanted: bool,
        now: u64,
        ok: impl Fn(&HolderRef) -> bool,
    ) -> Option<HolderRef> {
        if self.set.len() < 2 {
            return None;
        }
        if let Some(r) = self.forced.iter().find(|r| ok(r)) {
            return Some(*r);
        }
        let online = self.online(vols);
        let browser = |k: &Keyholder| online.iter().any(|v| v.pair.kx() == k.kx && v.browser());
        let newest = &self.newest;
        let stale = |k: &Keyholder| {
            k.m.account()
                .and_then(|a| newest.get(&a))
                .is_some_and(|(n, since)| {
                    k.n < *n && now >= since.saturating_add(COUNTER_STALE_SECS * 1000)
                })
        };
        for k in &self.set {
            let s = self.stats.entry(k.kx).or_default();
            s.trim(now);
            let away = s.away_since.map_or(0, |t| now.saturating_sub(t));
            let offline = s.away_since.is_some();
            let conn_pair = k.origin == origin::CONNECTION;
            let r = HolderRef { m: k.m, kx: k.kx };
            if (s.count() >= REMOVAL_MISSES
                || (k.origin == origin::DESKTOP && away >= REMOVAL_AWAY_SECS * 1000)
                || (conn_pair && offline)
                || (browser(k) && seats > BROWSER_MAX_SEATS as usize)
                || (k.m.is_conn() && gate_wanted)
                || stale(k))
                && ok(&r)
            {
                return Some(r);
            }
        }
        None
    }

    /// At eight entries a promotion first removes the one away longest (plan 2d): that
    /// entry, when the set is full, one is away and a volunteer is wanted. Likewise a guest
    /// handed over to at two guest entries first removes the guest ranked lowest (choice 31:
    /// a desktop on a relay without accounts is a guest, and two busy tabs stay online).
    pub fn swap_out(
        &self,
        kind: GroupKind,
        vols: &HashMap<UserId, Volunteer>,
        gated: bool,
        seats: usize,
    ) -> Option<HolderRef> {
        let v = self.wanted(kind, vols, gated, seats)?;
        if self.guests_full(kind, v) {
            if !self.outranks_all(kind, vols, v) {
                return None;
            }
            return self
                .set
                .iter()
                .filter(|k| k.m.is_conn())
                .max_by_key(|k| (self.rank_of(kind, vols, k), k.kx))
                .map(HolderRef::of);
        }
        if self.set.len() < MAX_KEYHOLDERS {
            return None;
        }
        self.set
            .iter()
            .filter_map(|k| Some((self.stats.get(&k.kx)?.away_since?, k)))
            .min_by_key(|(t, _)| *t)
            .map(|(_, k)| HolderRef::of(k))
    }

    /// The volunteer to promote, if the set wants one (plan 2d): while fewer than two are
    /// online, or a hand-over, up to eight and at most two guests.
    pub fn promotion<'a>(
        &self,
        kind: GroupKind,
        vols: &'a HashMap<UserId, Volunteer>,
        gated: bool,
        seats: usize,
    ) -> Option<&'a Volunteer> {
        if self.set.len() >= MAX_KEYHOLDERS {
            return None;
        }
        self.wanted(kind, vols, gated, seats)
            .filter(|v| !self.guests_full(kind, v))
    }

    /// A guest that would be a third guest entry of a text group.
    fn guests_full(&self, kind: GroupKind, v: &Volunteer) -> bool {
        kind == GroupKind::Text
            && v.m.is_conn()
            && self.set.iter().filter(|k| k.m.is_conn()).count() >= MAX_GUEST_KEYHOLDERS
    }

    /// An entry's rank: its online volunteer's, else the recorded one (`entry_rank`).
    fn rank_of(&self, kind: GroupKind, vols: &HashMap<UserId, Volunteer>, k: &Keyholder) -> u8 {
        vols.values()
            .find(|v| v.pair.kx() == k.kx && v.m == k.m)
            .and_then(|v| v.rank(kind))
            .unwrap_or_else(|| entry_rank(k, self.rank.get(&k.kx).copied()))
    }

    /// The hand-over (text): every entry ranks below `v`.
    fn outranks_all(
        &self,
        kind: GroupKind,
        vols: &HashMap<UserId, Volunteer>,
        v: &Volunteer,
    ) -> bool {
        let Some(rank) = v.rank(kind).map(handed) else {
            return false;
        };
        kind == GroupKind::Text
            && self
                .set
                .iter()
                .all(|k| handed(self.rank_of(kind, vols, k)) > rank)
    }

    /// The best-ranked follower allowed to hold this group's keys that is no entry, when
    /// the set wants one whatever its size: while fewer than two entries are online, or
    /// (text, the hand-over) while every entry ranks below it, so one at a time; the lower
    /// one resigns by its own rules once that promotion is taken.
    fn wanted<'a>(
        &self,
        kind: GroupKind,
        vols: &'a HashMap<UserId, Volunteer>,
        gated: bool,
        seats: usize,
    ) -> Option<&'a Volunteer> {
        if self.set.is_empty() {
            return None;
        }
        let best = allowed(kind, vols, gated, seats, &self.unable)
            .filter(|v| self.entry_of(v).is_none() && !self.set.iter().any(|k| k.kx == v.pair.kx()))
            .filter(|v| v.entry(kind).is_some())
            .filter(|v| !self.unable.contains(&v.sid) && !self.refused.contains(&v.pair.kx()))
            .min_by_key(|v| (v.rank(kind), v.sid))?;
        if self.online(vols).len() < KEYHOLDERS_ONLINE_MIN {
            return Some(best);
        }
        self.outranks_all(kind, vols, best).then_some(best)
    }
}

/// The volunteers allowed to hold a group's keys (plan 2d): phones never in text;
/// browsers only with no account desktop online and at most 10 000 seats; guests only in
/// an open group with no account volunteer online. In a voice room every member may (its
/// volunteers are its members, voice.rs `room_seat`).
///
/// `unable`: sessions that decline every due here (`Holders::unable`). They are not allowed,
/// and an account desktop among them keeps no browser or guest out (review C-P1: else the
/// one desktop whose clock is off keeps every other volunteer from starting anew).
pub fn allowed<'a, 'b>(
    kind: GroupKind,
    vols: &'a HashMap<UserId, Volunteer>,
    gated: bool,
    seats: usize,
    unable: &'b HashSet<UserId>,
) -> impl Iterator<Item = &'a Volunteer> + 'b
where
    'a: 'b,
{
    let able = move |v: &&Volunteer| !unable.contains(&v.sid);
    let desktop = vols
        .values()
        .filter(able)
        .any(|v| !v.m.is_conn() && v.platform == platform::DESKTOP && !v.off);
    let account = vols
        .values()
        .filter(able)
        .any(|v| !v.m.is_conn() && v.rank(kind).is_some());
    vols.values().filter(able).filter(move |v| {
        kind == GroupKind::Voice
            || (v.rank(kind).is_some()
                && (!v.browser() || (!desktop && seats <= BROWSER_MAX_SEATS as usize))
                && (!v.m.is_conn() || (!gated && !account)))
    })
}

/// The volunteer asked for a Genesis or Regenesis: the best-ranked allowed one with its
/// own seat at hand.
pub fn starter<'a>(
    kind: GroupKind,
    vols: &'a HashMap<UserId, Volunteer>,
    gated: bool,
    unable: &HashSet<UserId>,
) -> Option<&'a Volunteer> {
    allowed(kind, vols, gated, 0, unable)
        .filter(|v| v.seat.is_some() && v.entry(kind).is_some())
        .min_by_key(|v| (v.rank(kind), v.sid))
}
