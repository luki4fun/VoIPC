//! The group epoch key in the browser (plan 3i): the desktop app's own
//! `voipc_crypto::group_state::GroupKeying`, with what the page holds around it: the
//! account's book and floors (through `AccountLink`), the roster its events name people
//! from, the kept copy of a post that went (`group_state::Copies`, the desktop's rule too),
//! posts to a channel not tracked yet (`group_state::Early`), and the voice keys for
//! `MediaKeys`. Plain Rust, host-testable; lib.rs wraps it for JS.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use voipc_crypto::account_session::{AccountSession, Actions};
use voipc_crypto::group_key::{GroupKind, MemberId};
use voipc_crypto::group_state::{
    group_id, BuildJob, Copies, Early, EarlyPost, GkCtx, GkEpoch, GkEvent, GkNames, GkOut, GkPins,
    GkStart, GkTrack, GroupKeying, KeptCopy, LocalGk, MemoryPins, OpenedPost, PastEpoch, Platform,
    SeenBook, VaultFloor, VoiceKeys,
};
use voipc_crypto::time::now_millis;
use voipc_crypto::{MediaKeyRing, SignalStores};
use voipc_protocol::messages::{ClientMessage, ServerMessage};
use voipc_protocol::types::UserInfo;

use crate::account::AccountLink;

/// Rounds of account news one call settles; what is left goes at the next call.
const SETTLE_ROUNDS: usize = 4;

/// What this browser keeps of a signed-in account's `LocalGk::mirror` past the page (dive 1
/// F1): the seat-key counters its pages checked or raised, which a relay that withholds the
/// vault's group-key pages would otherwise take with them at a reload. gk-mirror.ts seals
/// these postcard bytes into IndexedDB. They name the relay and the account, and a sign-in
/// of another takes none of them.
#[derive(Serialize, Deserialize)]
struct StoredMirror<B> {
    version: u32,
    relay: [u8; 16],
    account: [u8; 16],
    book: B,
}

/// `StoredMirror::version`.
const MIRROR_VERSION: u32 = 1;
/// Stored bytes past this are not read. A mirror at its bound (`group_state::MIRROR_MOST`,
/// 32,768 accounts, and its slack) is about 1.1 MB: at most 32 bytes a row.
const MIRROR_MOST_BYTES: usize = 4 << 20;

impl StoredMirror<SeenBook> {
    fn read(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MIRROR_MOST_BYTES {
            return None;
        }
        let m: Self = postcard::from_bytes(bytes).ok()?;
        (m.version == MIRROR_VERSION).then_some(m)
    }
}

fn mirror_bytes(relay: [u8; 16], account: [u8; 16], book: &SeenBook) -> Vec<u8> {
    let m = StoredMirror {
        version: MIRROR_VERSION,
        relay,
        account,
        book,
    };
    postcard::to_allocvec(&m).expect("a mirror encodes")
}

/// What to write over a stored mirror with ours (`Gk::mirror`'s bytes): of one relay and
/// account, the two as one, the higher of each counter standing and bounded as the mirror is,
/// so what another tab of this browser kept meanwhile is not lost; over one that does not read
/// (or none), ours alone. `None`: write nothing, over one of another relay or account, over
/// one a newer VoIPC wrote (an older build never writes over newer data, COMPATIBILITY.md), or
/// when ours do not read. Another account's is left because the account id is the relay's
/// word (`Authenticated`): one sign-in it names under another id must not cost the next
/// honest one these counters. The cost: a name a new account took after the old one was
/// deleted elsewhere keeps its counters only for the page, until the old row is forgotten
/// (gk-mirror.ts `forgetMirror`: the device forgotten, or the account deleted, here).
pub fn mirror_merge(stored: &[u8], ours: &[u8]) -> Option<Vec<u8>> {
    let b = StoredMirror::read(ours)?;
    let newer = postcard::take_from_bytes::<u32>(stored).is_ok_and(|(v, _)| v > MIRROR_VERSION);
    if newer {
        return None;
    }
    let Some(a) = StoredMirror::read(stored) else {
        return Some(ours.to_vec());
    };
    if (a.relay, a.account) != (b.relay, b.account) {
        return None;
    }
    let mut local = LocalGk {
        mirror: b.book,
        ..LocalGk::default()
    };
    local.mirror_in(&a.book);
    Some(mirror_bytes(b.relay, b.account, &local.mirror))
}

/// The variant tags of the group key's frames: from the one after `GroupKeys` to
/// `EpochPostTaken`, the last (protocol 26 appended them in that order).
fn gk_tags() -> (u32, u32) {
    static TAGS: OnceLock<(u32, u32)> = OnceLock::new();
    *TAGS.get_or_init(|| {
        let tag = |m: &ServerMessage| {
            let bytes = postcard::to_allocvec(m).expect("a server message encodes");
            postcard::take_from_bytes::<u32>(&bytes).expect("a tag").0
        };
        let first = tag(&ServerMessage::GroupKeys {
            on: false,
            run: [0; 16],
            clock: 0,
        }) + 1;
        let last = ServerMessage::EpochPostTaken {
            group: String::new(),
            post: [0; 16],
        };
        (first, tag(&last))
    })
}

/// Whether a frame's postcard bytes are one of the group key's frames, from its tag alone:
/// the page hands those here undecoded, so a 56 KiB part never becomes a JS array.
pub fn is_gk_frame(payload: &[u8]) -> bool {
    let (first, last) = gk_tags();
    postcard::take_from_bytes::<u32>(payload).is_ok_and(|(tag, _)| (first..=last).contains(&tag))
}

/// Who goes by what on this relay, and who is on it, as its lists said (`GkNames`).
#[derive(Default)]
pub struct Roster {
    users: HashMap<u32, (Option<[u8; 16]>, String, u32)>,
}

impl Roster {
    /// The rows of a list.
    pub fn note(&mut self, rows: &[UserInfo]) {
        for r in rows.iter().filter(|r| !r.username.is_empty()) {
            self.users
                .insert(r.user_id, (r.account, r.username.clone(), r.channel_id));
        }
    }

    /// `UserLeft`: out of the room they stood in, which a disconnect is. Leaving a text
    /// channel, or a room they already moved on from, leaves them here.
    pub fn left(&mut self, user_id: u32, channel_id: u32) {
        if self.users.get(&user_id).is_some_and(|u| u.2 == channel_id) {
            self.users.remove(&user_id);
        }
    }

    fn of(&self, m: &MemberId) -> Option<&String> {
        match m {
            MemberId::Conn(u) => self.users.get(u).map(|u| &u.1),
            MemberId::Account(a) => self
                .users
                .values()
                .find(|u| u.0.as_ref() == Some(a))
                .map(|u| &u.1),
        }
    }
}

impl GkNames for Roster {
    fn name(&self, m: &MemberId) -> Option<String> {
        self.of(m).cloned()
    }

    fn online(&self, m: &MemberId) -> bool {
        self.of(m).is_some()
    }
}

/// What the page does after a call: note who posted (the live path's `seen`), send these,
/// emit these, hand the voice keys to `MediaKeys` (`voice_into`), run the keyholder's build
/// (`build_step`), and with `held` call the account (what it holds goes with that call).
#[derive(Default)]
pub struct Out {
    pub seen: Vec<(u32, Option<[u8; 16]>, String)>,
    pub send: Vec<ClientMessage>,
    pub emit: Vec<(String, Value)>,
    pub voice: bool,
    pub build: bool,
    pub held: bool,
    /// What this browser keeps of the account's counters may have moved: `Gk::mirror`.
    pub kept: bool,
}

/// Each channel's keyholder set as last told (`GkEvent::Keyholders`), and the holders the
/// roster had no name for then. Names come from the roster as it stands at the telling, and a
/// set is told once a run: one the roster named later stayed unnamed, and a line with nobody
/// named says nothing at all. After a relay restart the sets can come before any list names
/// their holders, and "Keys held by …" was gone until the next change of the set (A-1, as the
/// desktop's `gk_net.rs` `HolderLines`).
#[derive(Default)]
struct HolderLines(HashMap<u32, (GkEvent, Vec<MemberId>)>);

impl HolderLines {
    fn unnamed(e: &GkEvent, names: &dyn GkNames) -> Vec<MemberId> {
        match e {
            GkEvent::Keyholders { holders, .. } => holders
                .iter()
                .flatten()
                .filter(|m| names.name(m).is_none())
                .copied()
                .collect(),
            _ => Vec::new(),
        }
    }

    /// An event as the page is told it: a keyholder set is kept, with who it left unnamed.
    fn told(&mut self, e: &GkEvent, names: &dyn GkNames) {
        if let GkEvent::Keyholders { channel_id, .. } = e {
            self.0
                .insert(*channel_id, (e.clone(), Self::unnamed(e, names)));
        }
    }

    /// The sets with a holder `rows` name, who had no name when told: to be told again.
    fn named_by(&mut self, rows: &[UserInfo], names: &dyn GkNames) -> Vec<GkEvent> {
        let named = |m: &MemberId| {
            rows.iter().any(|u| match m {
                MemberId::Conn(id) => u.user_id == *id,
                MemberId::Account(a) => u.account.as_ref() == Some(a),
            })
        };
        let mut again = Vec::new();
        for (e, unnamed) in self.0.values_mut() {
            if unnamed.iter().any(named) {
                *unnamed = Self::unnamed(e, names);
                again.push(e.clone());
            }
        }
        again
    }
}

/// One connection's group keys in the browser.
#[derive(Default)]
pub struct Gk {
    keying: GroupKeying,
    /// A guest's book (an account's is its `AccountSync`).
    pins: MemoryPins,
    pub roster: Roster,
    /// The account signed in on this connection, shared with the page's `AccountSession`.
    pub(crate) account: Option<Rc<AccountLink>>,
    started: bool,
    run: [u8; 16],
    tracked: HashMap<u32, String>,
    job: Option<BuildJob>,
    voice: Vec<VoiceKeys>,
    /// Our posts' kept copies, until they are filed (C4).
    copies: Copies,
    /// Our posts to channels not tracked yet (their join not answered).
    early: Early,
    /// The relay and the account of a signed-in connection, whose counters this browser
    /// keeps past the page (`mirror`).
    mirror_of: Option<([u8; 16], [u8; 16])>,
    /// The bytes `mirror` last handed out, or `Start::mirror` handed in: those again are not.
    mirror_sent: Option<Vec<u8>>,
    /// Each channel's keyholder line as last told, for a list that names one of it later.
    holders: HolderLines,
    /// Keyholder lines a list named someone in for the first time: told again (`again`).
    retell: Vec<(String, serde_json::Value)>,
}

/// A connection's start (`GroupKeys`), with the page's state.
pub struct Start {
    pub on: bool,
    pub run: [u8; 16],
    pub clock: u64,
    pub help: bool,
    pub visible: bool,
    pub in_call: bool,
    /// The floors an earlier connection to this relay kept, in this page.
    pub local: Option<LocalGk>,
    /// A signed-in account's counters as this browser kept them past the page (`mirror`'s
    /// bytes): merged into `local`'s, the higher of each standing. A guest's are ignored.
    pub mirror: Option<Vec<u8>>,
}

impl Gk {
    /// `GroupKeys`: with `on` the relay uses the group key, else only kept history is read.
    /// A browser offers to hold text keys only while shown and out of a call (3g). Once a
    /// connection: a second one put an empty book in place of the floors held here, and with
    /// them went what refuses an epoch from before a removal (the desktop's `gk_net.rs` too).
    pub fn start(&mut self, st: &SignalStores, s: Start) -> anyhow::Result<Out> {
        let mut out = Out::default();
        if self.started {
            return Ok(out);
        }
        let identity = st.identity.key_pair.to_identity_key_pair()?;
        let mut account = None;
        let mut seat_keys = None;
        if let Some(link) = self.account.clone() {
            // After a reset with the recovery key, once the keys are on, before anything else
            // (§5.11)
            let rotate = s.on && link.take_reset();
            let on = self.with_session(|session| {
                (
                    session.account_id(),
                    session.gk_begin(s.on, s.clock, rotate),
                )
            });
            if let Some((id, mut a)) = on {
                account = Some(id);
                seat_keys = a.seat_keys.take();
                self.actions(a, &mut out);
            }
        }
        // A guest's highest counters seen go on from the connection before (an account's are
        // its book's)
        if let (None, Some(local)) = (account, &s.local) {
            self.pins.counters = local.counters.clone();
        }
        let mut local = s.local;
        // An account's counters this browser kept past its last page, with what this page
        // kept (dive 1 F1): a reload no longer loses them to a relay that withholds the
        // vault's pages
        let relay = self
            .account
            .as_ref()
            .and_then(|l| l.whose.borrow().as_ref().map(|w| w.0));
        self.mirror_of = None;
        self.mirror_sent = None;
        if let (Some(id), Some(relay)) = (account, relay) {
            self.mirror_of = Some((relay, id));
            let stored = s.mirror.as_deref().and_then(StoredMirror::read);
            if let Some(m) = stored.filter(|m| m.relay == relay && m.account == id) {
                local
                    .get_or_insert_with(LocalGk::default)
                    .mirror_in(&m.book);
                self.mirror_sent = s.mirror;
            }
            out.kept = true;
        }
        let o = self.keying.start(GkStart {
            on: s.on,
            run: s.run,
            relay_clock: s.clock,
            platform: Platform::Browser,
            help_hold_keys: s.help,
            user_id: st.own_user_id,
            identity,
            account,
            seat_keys,
            local,
            visible: s.visible && !s.in_call,
        });
        self.take(o, &mut out);
        let o = self.keying.visibility(s.visible, s.in_call);
        self.take(o, &mut out);
        self.started = true;
        self.run = s.run;
        self.settle(&mut out);
        Ok(out)
    }

    /// A channel we are in: a text channel we follow, or the voice room we stand in. The
    /// same channel again takes what changed of it and keeps its keys.
    pub fn track(
        &mut self,
        channel_id: u32,
        text: bool,
        log: &str,
        anonymous: bool,
        hide_members: bool,
        viewer_admin: bool,
    ) -> Out {
        let mut out = Out::default();
        if !self.started {
            return out;
        }
        let kind = if text {
            GroupKind::Text
        } else {
            GroupKind::Voice
        };
        let group = group_id(kind, log, &self.run, channel_id);
        let vault = self
            .with_session(|s| s.gk_floor(&group))
            .unwrap_or(VaultFloor::None);
        let t = GkTrack {
            channel_id,
            group: group.clone(),
            kind,
            anonymous,
            hide_members,
            viewer_admin,
            keeps_history: text && !log.is_empty(),
        };
        let o = self.keying.track(t, vault);
        self.tracked.insert(channel_id, group);
        self.take(o, &mut out);
        self.settle(&mut out);
        out
    }

    /// Out of a channel: its held posts are given up, and those that waited for it to be
    /// tracked.
    /// A list's rows: noted, and each keyholder line they name a holder of for the first time
    /// is kept to be told again, named (A-1), until the page asks for them (`again`).
    pub fn note_rows(&mut self, rows: &[UserInfo]) {
        self.roster.note(rows);
        let again = self.holders.named_by(rows, &self.roster);
        for e in again {
            let (name, payload) = e.to_wire(&self.roster);
            self.retell.push((name.to_string(), payload));
        }
    }

    /// The keyholder lines to tell again since the last call.
    pub fn again(&mut self) -> Vec<(String, serde_json::Value)> {
        std::mem::take(&mut self.retell)
    }

    pub fn untrack(&mut self, channel_id: u32) -> Out {
        let mut out = Out::default();
        self.tracked.remove(&channel_id);
        self.holders.0.remove(&channel_id);
        let o = self.keying.untrack(channel_id);
        self.take(o, &mut out);
        let o = self.early.gone(channel_id);
        self.take(o, &mut out);
        out
    }

    /// The relay did not let us into `channel_id` (`TextJoined.refused`): what waited for it
    /// is dropped, the refusal told first.
    pub fn join_refused(&mut self, channel_id: u32) -> Out {
        let mut out = Out::default();
        let o = self.early.refused(channel_id);
        self.take(o, &mut out);
        self.tracked.remove(&channel_id);
        let o = self.keying.untrack(channel_id);
        self.take(o, &mut out);
        out
    }

    /// A frame `is_gk_frame` named, as its postcard bytes.
    pub fn frame(&mut self, st: &mut SignalStores, payload: &[u8]) -> anyhow::Result<Out> {
        let mut out = Out::default();
        let msg = voipc_protocol::codec::decode_server_msg(payload)?;
        self.early_out(st, &mut out);
        if let ServerMessage::EpochReseated { n, left } = msg {
            if let Some(a) = self.with_session(|s| s.gk_reseated(n, left)) {
                self.actions(a, &mut out);
            }
        } else if let ServerMessage::EpochPostTaken { .. } = msg {
            // The relay took a post of ours: its kept copy is filed now, not at the next tick,
            // so a page closed a moment after posting still keeps it
            let due = self.copies.taken(&msg);
            self.file(due.into_iter().collect(), &mut out);
        } else {
            // A post's refusal to the copies before the group key sends it again
            self.copies.refused(&msg);
            let o = self.call(|k, c| k.frame(st, &msg, c));
            self.take(o, &mut out);
        }
        self.settle(&mut out);
        Ok(out)
    }

    /// A post of ours (`post_id`: its message id). With a channel log its kept copy is
    /// filed once the relay took it, under the epoch it went under (`Copies`). A channel
    /// whose group is not tracked yet (its join not answered) holds it until it is (`Early`).
    pub fn post(
        &mut self,
        st: &mut SignalStores,
        channel_id: u32,
        post_id: [u8; 16],
        envelope: Vec<u8>,
        log: String,
        ttl_secs: Option<u32>,
    ) -> Out {
        let mut out = Out::default();
        let now = now_millis();
        let copy = (self.account.is_some() && !log.is_empty()).then(|| KeptCopy {
            log,
            envelope: envelope.clone(),
            sent_at: now,
            ttl_secs,
        });
        let post = EarlyPost {
            post_id,
            envelope,
            copy,
        };
        if !self.tracked.contains_key(&channel_id) {
            let o = self.early.hold(channel_id, post, now);
            self.take(o, &mut out);
            return out;
        }
        self.early_out(st, &mut out);
        self.send(st, channel_id, vec![post], &mut out);
        self.settle(&mut out);
        out
    }

    /// Posts to the group key, in order, each kept copy waiting for the epoch its post goes
    /// out under.
    fn send(
        &mut self,
        st: &mut SignalStores,
        channel_id: u32,
        posts: Vec<EarlyPost>,
        out: &mut Out,
    ) {
        for p in posts {
            if let Some(copy) = p.copy {
                self.copies.wait(p.post_id, copy, now_millis());
            }
            let o = self.call(|k, c| k.post(st, channel_id, p.post_id, &p.envelope, c));
            self.take(o, out);
        }
    }

    /// The posts that waited for their channel, now tracked, go to the group key: at the
    /// first call with the stores after `track`, before anything else (the answer to the
    /// track's fetch, a post, a tick).
    fn early_out(&mut self, st: &mut SignalStores, out: &mut Out) {
        if self.early.is_empty() {
            return;
        }
        let mut channels: Vec<u32> = self.tracked.keys().copied().collect();
        channels.sort_unstable();
        for channel_id in channels {
            let posts = self.early.take(channel_id);
            self.send(st, channel_id, posts, out);
        }
    }

    /// Our posts' kept copies to the account, each under the epoch to file it under.
    fn file(&mut self, copies: Vec<(KeptCopy, GkEpoch)>, out: &mut Out) {
        for (k, ep) in copies {
            let a = self.with_session(|s| {
                s.outgoing_channel_gk(&k.log, k.envelope, k.sent_at, k.ttl_secs, ep)
            });
            if let Some(a) = a {
                self.actions(a, out);
            }
        }
    }

    /// Every second: what waits goes again, what waited too long is given up, and the past
    /// epochs kept history asked for are asked (part 16).
    pub fn tick(&mut self, st: &mut SignalStores) -> Out {
        let mut out = Out::default();
        if !self.started {
            return out;
        }
        let now = now_millis();
        self.early_out(st, &mut out);
        let o = self.early.tick(now);
        self.take(o, &mut out);
        let o = self.call(|k, c| k.tick(st, c));
        self.take(o, &mut out);
        let o = self.keying.past_asks();
        self.take(o, &mut out);
        let keying = &self.keying;
        let due = self.copies.file(now, |group| keying.current_epoch(group));
        self.file(due, &mut out);
        self.settle(&mut out);
        out
    }

    /// After the account's own calls (a reply, its tick): what they said for the group key.
    pub fn news(&mut self) -> Out {
        let mut out = Out::default();
        self.settle(&mut out);
        out
    }

    /// The keyholder's next upload, as postcard bytes.
    pub fn next_frame(&mut self, in_call: bool) -> Option<Vec<u8>> {
        let frame = self.keying.next_frame(now_millis(), in_call)?;
        Some(postcard::to_allocvec(&frame).expect("a client message encodes"))
    }

    /// One step of at most `budget_ms` of the keyholder's build; `None`: no build waits.
    /// `Out::build` says to step again.
    pub fn build_step(&mut self, budget_ms: f64) -> Option<Out> {
        if self.job.is_none() {
            self.job = self.keying.take_build();
        }
        let job = self.job.as_mut()?;
        let mut out = Out {
            build: true,
            ..Out::default()
        };
        let budget = Duration::from_secs_f64(budget_ms.max(0.0) / 1000.0);
        if let Some(b) = job.step(budget) {
            self.job = None;
            let o = self.call(|k, c| k.built(b, c));
            self.take(o, &mut out);
            self.settle(&mut out);
        }
        Some(out)
    }

    /// "Help hold keys" switched while connected.
    pub fn set_volunteer(&mut self, on: bool) -> Out {
        let mut out = Out::default();
        let o = self.keying.set_volunteer(on);
        self.take(o, &mut out);
        out
    }

    /// The page was hidden or shown, or a call began or ended.
    pub fn visibility(&mut self, visible: bool, in_call: bool) -> Out {
        let mut out = Out::default();
        let o = self.keying.visibility(visible, in_call);
        self.take(o, &mut out);
        out
    }

    /// Media came in voice room `channel_id` that this page holds no key for, for longer
    /// than a join or a switch of epochs takes (`key-health.ts`): the room's head is asked
    /// again (`GroupKeying::voice_unreadable`).
    pub fn voice_unreadable(&mut self, channel_id: u32) -> Out {
        let mut out = Out::default();
        if !self.started {
            return out;
        }
        let o = self.call(|k, c| k.voice_unreadable(channel_id, c));
        self.take(o, &mut out);
        self.settle(&mut out);
        out
    }

    /// The voice keys handed out since, into the room's ring (V1's gk mode). Whether the
    /// ring took any.
    pub fn voice_into(&mut self, ring: &mut MediaKeyRing, own_channel: u32) -> bool {
        let mut took = false;
        for keys in self.voice.drain(..) {
            took |= ring.install_gk(&keys, own_channel);
        }
        took
    }

    /// The connection ended: posts still held are given up, and those that waited for their
    /// channel; the copies of posts that went are filed as they stand.
    pub fn end(&mut self) -> Out {
        let mut out = Out::default();
        let o = self.early.end();
        self.take(o, &mut out);
        if !self.started {
            return out;
        }
        let o = self.keying.end();
        self.take(o, &mut out);
        // A copy is kept only on the relay's word that it took the post (`Copies::end`)
        self.copies.end();
        self.started = false;
        self.tracked.clear();
        self.job = None;
        self.voice.clear();
        out
    }

    /// The floors this connection took, for the next one to this relay in this page (3d),
    /// with a guest's highest counters seen.
    pub fn keep(&self) -> Option<LocalGk> {
        let mut local = self.keying.local()?.clone();
        if self.account.is_none() {
            local.counters = self.pins.counters.clone();
        }
        Some(local)
    }

    /// A signed-in account's counters (`LocalGk::mirror`, every one this page checked or
    /// raised), as bytes for `Start::mirror`, for this browser to keep past the page: when
    /// they differ from those last handed out or in. Also after `end`.
    pub fn mirror(&mut self) -> Option<Vec<u8>> {
        let (relay, account) = self.mirror_of?;
        let book = &self.keying.local()?.mirror;
        // Nothing met, and nothing kept to go on from
        if self.mirror_sent.is_none() && *book == SeenBook::default() {
            return None;
        }
        let bytes = mirror_bytes(relay, account, book);
        if self.mirror_sent.as_ref() == Some(&bytes) {
            return None;
        }
        self.mirror_sent = Some(bytes.clone());
        Some(bytes)
    }

    /// A call that checks against the book: the account's, else the guest's.
    fn call(&mut self, f: impl FnOnce(&mut GroupKeying, GkCtx) -> GkOut) -> GkOut {
        let now = now_millis();
        let mut session = self.account.as_ref().map(|l| l.session.borrow_mut());
        let pins: &mut dyn GkPins = match session.as_deref_mut().and_then(Option::as_mut) {
            Some(s) => s.gk_pins(),
            None => &mut self.pins,
        };
        f(&mut self.keying, GkCtx { pins, now })
    }

    fn with_session<R>(&self, f: impl FnOnce(&mut AccountSession) -> R) -> Option<R> {
        self.account.as_ref()?.session.borrow_mut().as_mut().map(f)
    }

    /// What a call handed back: frames and events out, the account's parts to the account.
    /// The posts that went are noted before their frames go (`Copies::sent`).
    fn take(&mut self, o: GkOut, out: &mut Out) {
        self.copies.sent(&o, now_millis());
        out.kept |= o.local_dirty && self.mirror_of.is_some();
        let GkOut {
            send,
            posts,
            events,
            vault_floors,
            voice,
            past_ready,
            self_rows,
            build_ready,
            seat_keys_wanted,
            ..
        } = o;
        out.send.extend(send);
        for p in &posts {
            // Someone may be named here first, as on the live path's `TextPost`
            out.seen.push((p.user_id, p.account, p.username.clone()));
            out.emit
                .push(("channel-chat-message".to_string(), post_event(p)));
        }
        for e in &events {
            self.holders.told(e, &self.roster);
            let (name, payload) = e.to_wire(&self.roster);
            out.emit.push((name.to_string(), payload));
        }
        out.voice |= !voice.is_empty();
        self.voice.extend(voice);
        out.build |= build_ready;
        let done = self.account.as_ref().and_then(|link| {
            let mut session = link.session.borrow_mut();
            let s = session.as_mut()?;
            let mut done = Vec::new();
            if !vault_floors.is_empty() {
                done.push(s.gk_put_floors(vault_floors));
            }
            if !self_rows.is_empty() {
                done.push(s.gk_self_rows(self_rows));
            }
            if seat_keys_wanted {
                done.push(s.seat_keys_wanted());
            }
            Some(done)
        });
        for a in done.into_iter().flatten() {
            self.actions(a, out);
        }
        for (group, gen, epoch) in past_ready {
            self.past(&group, gen, epoch, out);
        }
    }

    /// A past epoch kept history waits for: its key to the account, or word that none comes.
    fn past(&mut self, group: &str, gen: [u8; 16], epoch: u32, out: &mut Out) {
        if self.account.is_none() {
            return;
        }
        let a = match self.keying.past_epoch(group, gen, epoch) {
            PastEpoch::Asked => return,
            PastEpoch::Ready(k) => self.with_session(|s| s.gk_past_in(&k)),
            PastEpoch::Unknown => self.with_session(|s| s.gk_past_none(group, gen, epoch)),
        };
        if let Some(a) = a {
            self.actions(a, out);
        }
    }

    /// An account action from here: its frames go out with the call's, what it says for the
    /// group key waits for `settle`, and its events, read cursors and remembering wait for
    /// the page's next call of the account (`Out::held`), whose `run` marks a replay and
    /// writes the cursors.
    fn actions(&self, mut a: Actions, out: &mut Out) {
        let Some(link) = &self.account else {
            return;
        };
        link.news.borrow_mut().take_from(&mut a);
        let mut held = link.held.borrow_mut();
        held.park(&mut a);
        out.held |= !held.is_empty();
        out.send.extend(a.send);
    }

    /// The account's news for the group key: new seat keys, floors that moved, past epochs
    /// kept history needs (`Actions`' own rules).
    fn settle(&mut self, out: &mut Out) {
        let Some(link) = self.account.clone() else {
            return;
        };
        if !self.started {
            return;
        }
        for _ in 0..SETTLE_ROUNDS {
            let news = std::mem::take(&mut *link.news.borrow_mut());
            if news.is_empty() {
                return;
            }
            if let Some(keys) = news.seat_keys {
                let o = self.keying.seat_keys_changed(keys);
                self.take(o, out);
            }
            if news.floors {
                let groups: Vec<String> = self.tracked.values().cloned().collect();
                let moved = self
                    .with_session(|s| s.gk_floors_moved(&groups))
                    .unwrap_or_default();
                for (group, f) in moved {
                    let o = self.keying.floors_in(&group, f);
                    self.take(o, out);
                }
            }
            if !news.past.is_empty() {
                for (group, gen, epoch) in news.past {
                    self.past(&group, gen, epoch, out);
                }
                let o = self.keying.past_asks();
                self.take(o, out);
            }
        }
    }
}

/// A post that opened, as the front end takes it: the live path's `channel-chat-message`
/// (channel_state.rs `post_event`).
fn post_event(p: &OpenedPost) -> Value {
    let msg = voipc_crypto::envelope::open_envelope(&p.envelope);
    json!({
        "channel_id": p.channel_id,
        "user_id": p.user_id,
        "username": p.username,
        "account": p.account,
        "is_admin": p.is_admin,
        "is_moderator": p.is_moderator,
        "content": msg.text,
        "timestamp": p.timestamp,
        "message_id": msg.id,
        "ttl_secs": msg.ttl_secs,
        "reply_to": msg.extras.reply,
        "thread": msg.extras.thread,
        "file": msg.extras.file,
        "fwd": msg.extras.fwd,
        "event": msg.extras.event,
        "encrypted": true,
    })
}

#[cfg(test)]
mod tests;

// Dive 1 F1 in the browser: a signed-in account's counters, past a reload. A page is a fresh
// `SignalCore` and a fresh `AccountSession` of the same account, fed by a relay that is this
// test; what the browser keeps between the two is `Gk::mirror`'s bytes (gk-mirror.ts keeps
// them in IndexedDB), and nothing else of the page.
#[cfg(test)]
mod reload_tests;
