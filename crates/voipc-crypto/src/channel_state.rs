//! Who is in which channel, and which of them hold which of our keys.
//!
//! Text channels made this the only place it can live. Before them a client
//! was in exactly one channel, so "the members" and "the key group" were one
//! thing each and could sit next to the socket that learned about them. Now a
//! client holds several groups at once, and the same bookkeeping has to be
//! right in the native client and in the browser — which it was not, because
//! it was written twice: one side dropped a message for a foreign channel and
//! the other filed it as undecryptable, and one side cancelled a pending key
//! rotation the other performed.
//!
//! So it is written once, here, as plain state with no IO in it. The platform
//! keeps its own sockets and events and asks this the questions.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::task::{Context, Poll, Waker};

use serde_json::{json, Value};
use voipc_protocol::messages::{ClientMessage, ServerMessage};
use voipc_protocol::types::{PreKeyBundleData, UserInfo};
use zeroize::Zeroizing;

use crate::stores::SignalStores;
use crate::{group, prekey, session};

/// How many members one channel's recent chat is asked from.
///
/// More than one because people hold different parts of a conversation —
/// somebody who was away has the older half — and the merge puts them
/// together. Not many more because each answer costs a peer an encryption of
/// up to 48 KiB, and the third rarely adds anything the first two lack.
pub const HISTORY_SOURCES: usize = 3;

/// Per-channel membership and sender-key bookkeeping.
#[derive(Default)]
pub struct ChannelKeying {
    /// Text channels we are subscribed to. Several at a time, and none of them
    /// is the channel we stand in — that one is the caller's `own_channel`.
    text_channels: HashSet<u32>,
    /// channel_id → who is in it, for the channel we stand in and every text
    /// channel we are in.
    ///
    /// A sender key is only ever handed to a member, and only ever accepted
    /// from one: the server relays a distribution between two members and
    /// drops the rest, so recording a key we sent to a non-member would make
    /// reciprocation skip somebody who never received anything — and
    /// accepting one from a non-member is how a stranger with a colluding
    /// relay writes into a channel they were never in.
    members: HashMap<u32, HashSet<u32>>,
    /// channel_id → set of user_ids we have sent our sender key to.
    distributed: HashMap<u32, HashSet<u32>>,
    /// channel_id → set of user_ids whose sender keys we have received.
    received: HashMap<u32, HashSet<u32>>,
    /// Channels where somebody has left since we last sent: our own sender key
    /// there is rotated before the next message, so the leaver's copy of the
    /// chain stops being able to read along.
    stale: HashSet<u32>,
    /// channel_id → the members we still want recent chat from, as each one's
    /// sender key arrives. Only members who say they share it, at most a few.
    history_wanted: HashMap<u32, HashSet<u32>>,
    /// The live path (protocol 21), below.
    live: Live,
}

impl ChannelKeying {
    /// Drop everything. A new connection reuses none of it — user ids are
    /// handed out afresh and the channels may not even be the same channels.
    pub fn clear(&mut self) {
        self.text_channels.clear();
        self.members.clear();
        self.distributed.clear();
        self.received.clear();
        self.stale.clear();
        self.history_wanted.clear();
        self.live = Live::default();
    }

    /// Whether `channel_id` is one we are in: the voice channel we stand in,
    /// or any text channel we subscribe to.
    pub fn in_channel(&self, own_channel: u32, channel_id: u32) -> bool {
        channel_id == own_channel || self.text_channels.contains(&channel_id)
    }

    /// Whether `channel_id` is a channel we are in *and* `user_id` is in it
    /// with us.
    ///
    /// The inbound mirror of the check every outbound key already makes. A
    /// relay that wants past this has to put the stranger in the roster, where
    /// the member list shows them — which is the most an untrusted relay lets
    /// us ask for.
    pub fn shares_channel_with(&self, own_channel: u32, channel_id: u32, user_id: u32) -> bool {
        self.in_channel(own_channel, channel_id) && self.is_member(channel_id, user_id)
    }

    /// Whether `user_id` is in `channel_id`, as the last roster said.
    pub fn is_member(&self, channel_id: u32, user_id: u32) -> bool {
        self.members
            .get(&channel_id)
            .is_some_and(|m| m.contains(&user_id))
    }

    /// Whether we subscribe to `channel_id` as a text channel.
    pub fn is_text(&self, channel_id: u32) -> bool {
        self.text_channels.contains(&channel_id)
    }

    /// Every text channel we are subscribed to.
    pub fn text_channels(&self) -> Vec<u32> {
        self.text_channels.iter().copied().collect()
    }

    /// Who is in `channel_id`, as the last roster said.
    pub fn members_of(&self, channel_id: u32) -> Option<&HashSet<u32>> {
        self.members.get(&channel_id)
    }

    /// Everybody in `channel_id` except `own_user_id`.
    pub fn others_in(&self, channel_id: u32, own_user_id: u32) -> Vec<u32> {
        self.members
            .get(&channel_id)
            .map(|m| m.iter().copied().filter(|u| *u != own_user_id).collect())
            .unwrap_or_default()
    }

    /// Replace a channel's roster.
    pub fn set_members(&mut self, channel_id: u32, users: impl IntoIterator<Item = u32>) {
        self.members.insert(channel_id, users.into_iter().collect());
    }

    /// Note one arrival.
    pub fn add_member(&mut self, channel_id: u32, user_id: u32) {
        self.members.entry(channel_id).or_default().insert(user_id);
    }

    /// Note one departure: they are out of the roster and hold nothing of ours
    /// any more, but this says nothing about the other channels we share with
    /// them — see `note_stale` for what their leaving costs.
    pub fn drop_member(&mut self, channel_id: u32, user_id: u32) {
        if let Some(set) = self.members.get_mut(&channel_id) {
            set.remove(&user_id);
        }
        if let Some(set) = self.distributed.get_mut(&channel_id) {
            set.remove(&user_id);
        }
        if let Some(set) = self.received.get_mut(&channel_id) {
            set.remove(&user_id);
        }
    }

    /// Subscribe to a text channel. Returns whether it is new to us; a repeat
    /// must not wipe the key state we already built there.
    pub fn join_text(&mut self, channel_id: u32) -> bool {
        self.text_channels.insert(channel_id)
    }

    /// Start a channel's group keying from nothing: our own chain is forgotten
    /// and nobody is recorded as holding it.
    ///
    /// Forgetting is the half that used to be missing. Clearing the stale flag
    /// on its own — which is what leaving, re-joining and deleting each did —
    /// cancelled a pending rotation and left us writing on the chain a
    /// departed member still had.
    pub fn reset_channel(
        &mut self,
        stores: Option<&mut SignalStores>,
        own_user_id: u32,
        channel_id: u32,
    ) {
        if let Some(stores) = stores {
            group::forget_own_sender_key(stores, own_user_id, channel_id);
        }
        self.distributed.remove(&channel_id);
        self.received.remove(&channel_id);
        self.stale.remove(&channel_id);
        self.live.writing.remove(&channel_id);
    }

    /// Leave a channel entirely: its keys, its roster and anything we still
    /// wanted from it.
    pub fn forget_channel(
        &mut self,
        stores: Option<&mut SignalStores>,
        own_user_id: u32,
        channel_id: u32,
    ) {
        self.reset_channel(stores, own_user_id, channel_id);
        self.text_channels.remove(&channel_id);
        self.members.remove(&channel_id);
        self.history_wanted.remove(&channel_id);
        self.live.gated.remove(&channel_id);
        self.live.quiet.remove(&channel_id);
        self.live.wraps.forget_channel(channel_id);
        self.live
            .opens
            .retain(|(channel, ..)| *channel != channel_id);
        let held_bytes = &mut self.live.held_bytes;
        self.live.held.retain(|(channel, _), held| {
            if *channel == channel_id {
                *held_bytes -= held.bytes;
            }
            *channel != channel_id
        });
    }

    /// Somebody left a channel we are still in: our next message there starts
    /// a fresh chain.
    pub fn note_stale(&mut self, channel_id: u32) {
        self.stale.insert(channel_id);
    }

    /// If a rotation is pending for `channel_id`, perform it and return who
    /// needs the new key.
    ///
    /// The chain is forgotten before the target list is read, not after: in a
    /// two-person channel the one member who held our key is also the one who
    /// left, so the list is empty — and returning early on that without
    /// forgetting is how the next person to join was handed the chain the
    /// leaver still had.
    pub fn take_rotation_targets(
        &mut self,
        stores: Option<&mut SignalStores>,
        own_user_id: u32,
        channel_id: u32,
    ) -> Vec<u32> {
        if !self.stale.remove(&channel_id) {
            return Vec::new();
        }
        if let Some(stores) = stores {
            group::forget_own_sender_key(stores, own_user_id, channel_id);
        }
        // Everyone we had given the old key needs the new one; until they have
        // it they cannot read us, so the set starts empty again.
        self.distributed
            .remove(&channel_id)
            .map(|s| s.into_iter().collect())
            .unwrap_or_default()
    }

    /// Record that `user_id` now holds our sender key for `channel_id`.
    pub fn record_distributed(&mut self, channel_id: u32, user_id: u32) {
        self.distributed
            .entry(channel_id)
            .or_default()
            .insert(user_id);
    }

    /// Whether anybody at all holds our sender key for `channel_id` — i.e.
    /// whether a message sent there could be read by anyone.
    pub fn anyone_holds_our_key(&self, channel_id: u32) -> bool {
        self.distributed
            .get(&channel_id)
            .is_some_and(|s| !s.is_empty())
    }

    /// Whether `user_id` already holds our sender key for `channel_id`.
    pub fn has_distributed(&self, channel_id: u32, user_id: u32) -> bool {
        self.distributed
            .get(&channel_id)
            .is_some_and(|s| s.contains(&user_id))
    }

    /// Record that we hold `user_id`'s sender key for `channel_id`.
    pub fn record_received(&mut self, channel_id: u32, user_id: u32) {
        self.received.entry(channel_id).or_default().insert(user_id);
    }

    /// What a new session gets our key for: the room we stand in, and on an older relay
    /// every text channel too. On the live path a session opening names nobody.
    pub fn keyed_by_a_bundle(&self, own_channel: u32, live: bool) -> Vec<u32> {
        let mut channels = vec![own_channel];
        if !live {
            channels.extend(self.text_channels());
        }
        channels
    }

    /// Note who we mean to ask for a channel's recent chat.
    pub fn want_history_from(&mut self, channel_id: u32, who: HashSet<u32>) {
        if who.is_empty() {
            self.history_wanted.remove(&channel_id);
        } else {
            self.history_wanted.insert(channel_id, who);
        }
    }

    /// Whether we were still waiting to ask `user_id` for `channel_id`'s chat.
    /// Consumes the intent, so each member is asked once.
    pub fn take_history_wanted(&mut self, channel_id: u32, user_id: u32) -> bool {
        let Some(set) = self.history_wanted.get_mut(&channel_id) else {
            return false;
        };
        let wanted = set.remove(&user_id);
        if set.is_empty() {
            self.history_wanted.remove(&channel_id);
        }
        wanted
    }

    /// Who mints the next media key for a channel: the lowest remaining user
    /// id, so every member elects the same one from the roster they hold and
    /// nobody has to be asked.
    pub fn media_key_minter(&self, channel_id: u32) -> Option<u32> {
        self.members.get(&channel_id)?.iter().copied().min()
    }
}

/// Pick the members to ask for a channel's recent chat, from `(user_id,
/// shares_history)` pairs. Never ourselves, never somebody who says they do
/// not share.
pub fn history_sources(candidates: &[(u32, bool)], own_user_id: u32) -> HashSet<u32> {
    let sharers: Vec<u32> = candidates
        .iter()
        .filter(|(uid, shares)| *uid != own_user_id && *shares)
        .map(|(uid, _)| *uid)
        .collect();
    pick_history_sources(&sharers)
}

/// Of the members who offer recent chat, the few we actually ask.
///
/// At random rather than in roster order, which matters when a whole server
/// reconnects at once: taking the first few of a list every client holds in
/// the same order aims every request at the same two or three people, who
/// each owe an encryption of up to 48 KiB per asker and have a budget for
/// answering. Spread out, the same work lands on everybody who volunteered.
pub fn pick_history_sources(sharers: &[u32]) -> HashSet<u32> {
    use rand::seq::IndexedRandom;
    sharers
        .choose_multiple(&mut crate::rng(), HISTORY_SOURCES)
        .copied()
        .collect()
}

// ── The live path (protocol 21) ─────────────────────────────────────────────
//
// Being in a text channel is one frame, nobody is told, and nobody holds a key until
// somebody writes. Before a post a writer asks whom it owes (`KeyCheck`), makes one sender
// key message at the current position, holds it with the set just named (a round), sends
// the post, and only then hands the key out: those it has a session with at once, the rest
// by asking them to open one. A reader holds a post it has no key for. Every post asks, or
// posts that wait behind one ask: someone who came a moment after a check is told of only by
// the next, and no later key opens what went before it (CI run 42696335107).
//
// All of it is here, so a frame does the same in both backends: the host passes each frame
// to `live_frame`, a post to `live_post`, and a second's tick to `live_tick`, sends what
// `LiveOut` says, and pulls key frames from `live_next_frame` one at a time, at its own
// pace, since voice and joins share the queue they go into.

/// How long a round answers a late hello or `KeyWanted` from the position it was named at,
/// which is what opens the post that went before its key. As long as a reader holds a post.
/// Once its chain has ended too (`Writing::end_chain`), but never past that chain's age, and
/// only while its chain is among the newest that owe the reader (`MAX_SENDER_KEY_STATES`).
const ROUND_LIFE_MS: u64 = 60_000;
/// A check unanswered this long drops the posts behind it, and says so.
const CHECK_WAIT_MS: u64 = 10_000;
/// A chain ends once this old, at its next post, at the answer to a check already out, or at
/// a yes to the mobile-data question, by the writer's own count of whom it named, so a relay
/// naming four million still gets an hour. What it covers is someone gone offline, and a
/// stolen chain key alone: a relay hiding that someone left simply names them again at the
/// restart. Past it nothing of the chain goes to anyone, not even a round's own message once
/// the chain has ended.
const CHAIN_AGE_PER_NAMED_MS: u64 = 2_000;
const CHAIN_AGE_MIN_MS: u64 = 60_000;
const CHAIN_AGE_MAX_MS: u64 = 3_600_000;
/// Exits rotate at most once per this, per the same count, from the chain's start: a raid of
/// leavers can cost a writer no more than it. Past it, what is sealed next goes on a new
/// chain: a post written then, one waiting behind a check that was out (`keys_owed`), or one
/// waiting behind the mobile-data question (`live_answer_job`). Inside it, still on this one.
/// It is no guard for a key job, being shorter than a heal's round trip (40 ms with three
/// online), so a round begun before the chain was over still answers whom it named while it
/// lives, over the exit and over the chain's end, as `Writing::answers` says (CI soak
/// 45269825608).
const EXIT_GAP_PER_NAMED_MS: u64 = 20;
const EXIT_GAP_MAX_MS: u64 = 36_000;
/// Wraps in one frame, and the bytes that end a frame sooner: a wrap in a session this
/// device opened is 1.9 KB until the peer answers once. A reader's keys go in one frame
/// together, at most `MAX_SENDER_KEY_STATES` of them: a reader whose keys would take a frame
/// that has keys already past this many (`wraps_most`), or at `WRAP_MOST_BYTES` each past
/// `WRAP_FRAME_BYTES`, goes first in the next. So no frame passes either, and one reader's
/// keys alone always fit one (asserted below), well under `MAX_MSG_SIZE`.
pub const WRAPS_A_FRAME: usize = 256;
const WRAP_FRAME_BYTES: usize = 56 * 1024;
/// The most one wrap takes of a frame, as `next_wraps` counts it: the ciphertext, and 8 bytes
/// for its id, kind and length. The largest is a pre-key message, 1.9 KB with the Kyber
/// ciphertext in it (`no_wrap_takes_more_of_a_frame_than_counted`).
const WRAP_MOST_BYTES: usize = 4 * 1024;
/// Sender-key states a reader keeps per writer and channel: libsignal's own
/// `consts::MAX_SENDER_KEY_STATES` (v0.105.4), private to it, which
/// `SenderKeyRecord::add_sender_key_state` in rust/protocol/src/sender_keys.rs keeps to by
/// dropping the state least lately taken, to make room for a key it does not hold. A key it
/// holds keeps its state; one it does not starts afresh at that key's position. What was read
/// stays read either way, at the reader, which keeps that apart from libsignal's states, by
/// the key each chain signs with (`group::open_once`, stores.rs "What was read"): a key a
/// relay held back and lets go late, or hands again, opens nothing read before, under
/// whichever id the relay names the writer by, and after a reconnect that kept the sessions
/// (`KeptSessions`), within `READ_CHAINS` chains read since. So a hand-off, and a frame,
/// carries one reader at most this many keys: with more, one would drop another handed with
/// it, for nothing, and a relay's made-up ask costs five keys a reader at most. The newest chains that owe them, the oldest
/// first and the current chain last, so it is the last a later key drops. A chain older than
/// those is not handed, though it still owes them: posts of it they still hold may not open.
const MAX_SENDER_KEY_STATES: usize = 5;
// One reader's keys fit a frame alone, and a full frame fits a message with room to spare
// for the frame's own fields (its kind, channel and count, under 16 bytes in postcard).
const _: () = assert!(MAX_SENDER_KEY_STATES * WRAP_MOST_BYTES <= WRAP_FRAME_BYTES);
const _: () = assert!(WRAP_FRAME_BYTES + 64 <= voipc_protocol::codec::MAX_MSG_SIZE as usize);
/// In a browser, in a call: wraps run on the page thread that also feeds the microphone.
pub const WRAPS_A_FRAME_BROWSER_CALL: usize = 8;
/// People asked to open a session in one frame, and in a call, where each brings back a hello.
const OPENS_A_FRAME: usize = 256;
const OPENS_A_FRAME_IN_CALL: usize = 33;
/// The next `OpenSessions` goes when half of the last answered, or after this.
const OPEN_WAIT_MS: u64 = 1_000;
/// How long a job's last hellos are waited for before it counts as over.
const JOB_SETTLE_MS: u64 = 5_000;
/// New session keys after a key job, at most this often, and this often anyway.
const RENEW_GAP_MS: u64 = 2_000;
const RENEW_EVERY_MS: u64 = 3_600_000;
/// Posts with no key yet: per writer per channel, how long, and how many bytes in all.
const HOLD_PER_WRITER: usize = 20;
const HOLD_MS: u64 = 60_000;
const HOLD_BYTES: usize = 2 * 1024 * 1024;
/// A held post with no key after this long asks for one.
const KEY_WANTED_AFTER_MS: u64 = 10_000;
/// Reader: a writer's ask to open is taken once per this. Writer: a reset once per this.
const REOPEN_MS: u64 = 600_000;
/// Hand-off asks go at most this often: the relay gives direct messages a small burst.
const ASK_EVERY_MS: u64 = 1_000;
/// An ask with no session after this long is dropped, and an answer after it is not taken.
const ASK_LIFE_MS: u64 = 30_000;
/// How long the relay's "not delivered" counts as being about a hand-off.
const SEALED_UNDELIVERED_MS: u64 = 10_000;
/// Past this much in an hour on mobile data a key job asks first: by the hour, or a raid of
/// leavers costs a phone 35 MB in jobs each too small to ask about.
const METERED_JOB_BYTES: u64 = 2_000_000;
const METERED_HOUR_MS: u64 = 3_600_000;
const WRAP_BYTES: u64 = 176;
const OPEN_BYTES: u64 = 1_800;
/// Key frames held for the pages of pins: more than a job's, only from a relay.
const PIN_FRAMES_MOST: usize = 4096;
/// Pairwise frames a host holds for them (`waits_for_pins`). The oldest goes past this.
pub const PIN_HELD_MOST: usize = 1024;
/// A post waits this long for them: all 56 pages take about 22 s on 1 Mbit.
const PIN_POST_WAIT_MS: u64 = 60_000;
/// What a hello carries. It names nobody and says nothing.
const HELLO: &[u8] = b"hello";

/// A chain's limit, by whom it has named.
pub fn chain_age_limit(named: usize) -> u64 {
    (named as u64)
        .saturating_mul(CHAIN_AGE_PER_NAMED_MS)
        .clamp(CHAIN_AGE_MIN_MS, CHAIN_AGE_MAX_MS)
}

/// The least time between two rotations caused by exits.
pub fn exit_gap(named: usize) -> u64 {
    (named as u64)
        .saturating_mul(EXIT_GAP_PER_NAMED_MS)
        .min(EXIT_GAP_MAX_MS)
}

/// Stores are in memory, so a libsignal future is ready on its first poll.
fn ready<T>(fut: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    match Box::pin(fut)
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(result) => result,
        Poll::Pending => anyhow::bail!("an in-memory store pended"),
    }
}

/// What the host does after a call on the live path.
#[derive(Default)]
pub struct LiveOut {
    pub send: Vec<ClientMessage>,
    /// Front-end events, name and payload, to emit as they are.
    pub emit: Vec<(&'static str, Value)>,
    /// People seen for the first time, or under another account: for the pin check.
    pub seen: Vec<Seen>,
    /// An identity someone showed, for the pin check: a bundle's.
    pub check: Vec<(u32, Vec<u8>)>,
    /// A direct message may use a session with these now.
    pub made: Vec<u32>,
    /// And no longer with these.
    pub gone: Vec<u32>,
    /// Text channels newly followed: the host keeps their logs.
    pub entered: Vec<u32>,
    /// Text channels found to have a gate, and accounts met in one: their pins keep the half
    /// of the room open channels cannot fill.
    pub gated: Vec<u32>,
    pub gated_people: Vec<[u8; 16]>,
    /// `live_next_frame` has something to send.
    pub work: bool,
}

impl LiveOut {
    fn absorb(&mut self, other: LiveOut) {
        self.send.extend(other.send);
        self.emit.extend(other.emit);
        self.seen.extend(other.seen);
        self.check.extend(other.check);
        self.made.extend(other.made);
        self.gone.extend(other.gone);
        self.entered.extend(other.entered);
        self.gated.extend(other.gated);
        self.gated_people.extend(other.gated_people);
        self.work |= other.work;
    }
}

/// One person a frame named, for the pins. The check an arrival would have had, which
/// `take_seen` gave before anyone knew whose id this was: the identity the session runs on,
/// if there is a session yet.
pub struct Seen {
    pub user_id: u32,
    pub account: Option<[u8; 16]>,
    pub name: String,
    pub identity: Option<Vec<u8>>,
}

/// A chain's sender key message at one position, and whom it was named to.
struct Round {
    message: Zeroizing<Vec<u8>>,
    started: u64,
    named: HashSet<u32>,
}

/// A round of a chain that ended, kept by `Writing::end_chain` for whom it named: its message
/// is a whole distribution message, which our sender key going does not undo. It names whom
/// its round named, less anyone a newer live round of the chain named and anyone told of as
/// gone (`MemberGone`), but not less one who left (`ChannelExits`): see `end_chain`.
struct Retired {
    /// The number of its chain (`Writing::chain`).
    chain: u64,
    round: Round,
    /// When it stops: its round's life, or its chain's age as it stood at the end, if sooner.
    until: u64,
}

impl Retired {
    /// Whether it still owes `id` its message.
    fn owes(&self, id: u32, now: u64) -> bool {
        now < self.until && self.round.named.contains(&id)
    }
}

/// What a wrap or an ask to open waiting in the queue is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum For {
    /// A round of the chain with this number named them: that chain's key.
    Chain(u64),
    /// They asked, or a hello came: whatever the channel's chains still owe them, of the
    /// newest that do (`Writing::hand_off`).
    Owed,
}

impl For {
    fn covers(self, chain: u64) -> bool {
        match self {
            For::Chain(number) => number == chain,
            For::Owed => true,
        }
    }
}

/// Wraps to make, in the order they were first owed. A reader is in it once a channel: what
/// else is owed them there joins their place, so a frame touches only the readers it takes,
/// and each takes in one hand-off whatever was queued for them (`next_wraps`).
#[derive(Default)]
struct Wraps {
    order: VecDeque<(u32, u32)>,
    /// By (channel, reader): each `For` once, or `Owed` alone, which covers every chain.
    whats: HashMap<(u32, u32), Vec<For>>,
}

impl Wraps {
    fn push(&mut self, channel_id: u32, id: u32, what: For) {
        match self.whats.entry((channel_id, id)) {
            std::collections::hash_map::Entry::Occupied(mut whats) => {
                let whats = whats.get_mut();
                if what == For::Owed {
                    *whats = vec![For::Owed];
                } else if !whats.contains(&what) && !whats.contains(&For::Owed) {
                    whats.push(what);
                }
            }
            std::collections::hash_map::Entry::Vacant(whats) => {
                whats.insert(vec![what]);
                self.order.push_back((channel_id, id));
            }
        }
    }

    /// The next reader: their channel and id.
    fn front(&self) -> Option<(u32, u32)> {
        self.order.front().copied()
    }

    /// What the next reader waits for.
    fn front_whats(&self) -> &[For] {
        self.front()
            .and_then(|key| self.whats.get(&key))
            .map_or(&[][..], Vec::as_slice)
    }

    fn pop_front(&mut self) -> Vec<For> {
        let key = self.order.pop_front();
        key.and_then(|key| self.whats.remove(&key))
            .unwrap_or_default()
    }

    fn forget_channel(&mut self, channel_id: u32) {
        self.order.retain(|(channel, _)| *channel != channel_id);
        self.whats.retain(|(channel, _), _| *channel != channel_id);
    }

    fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.order.len()
    }
}

/// Our writing in one text channel.
#[derive(Default)]
struct Writing {
    /// This chain's number, one up at each end: which chain's key a queued hand-off is for.
    chain: u64,
    /// When this chain started. None: no chain, the next post starts one.
    started: Option<u64>,
    /// Everyone this chain has been named to: its readers, by our own count.
    named: HashSet<u32>,
    rounds: Vec<Round>,
    /// Rounds of chains that ended here, still owed to whom they named (`end_chain`).
    retired: Vec<Retired>,
    /// Someone it reached is out. With no chain up, the chain that the check or the question
    /// then out starts takes this on; a post that starts one itself clears it. It ends a
    /// chain once `exit_gap` allows, at the next post, at the answer to a check already out,
    /// or at a yes to the question.
    exited: bool,
    /// A check is out: since when, and whether it asked for everyone.
    check_out: Option<(u64, bool)>,
    /// Who the frames of its answer named so far.
    owed: HashSet<u32>,
    /// Posts behind that check, or behind the question: in order, ready to encrypt.
    waiting: VecDeque<Zeroizing<Vec<u8>>>,
    /// Who was owed, while a person decides (`live_answer_job`).
    asking: Option<Vec<u32>>,
    /// An answer was not used, and the relay counts whom it named as told: the next check
    /// asks for everyone, and this chain's readers are taken off what comes.
    retell: bool,
    /// The last answer named someone no list had, which lists still on their way explain once.
    unlisted_once: bool,
}

impl Writing {
    /// Past its age or an exit's gap, or no chain: nothing more is sealed on it. A post starts
    /// a new one; an answer that finds a chain so, a check's (`keys_owed`) or a yes to the
    /// question (`live_answer_job`), ends it and asks for everyone again. Past its age, or
    /// none, this chain answers nobody; past an exit's gap, see `chain_answers`. Rounds of a
    /// chain that ended before are not this chain's (`answers`).
    fn over(&self, now: u64) -> bool {
        let Some(started) = self.started else {
            return true;
        };
        let age = now.saturating_sub(started);
        age >= chain_age_limit(self.named.len())
            || (self.exited && age >= exit_gap(self.named.len()))
    }

    /// Whether this chain still hands `id` its key. Anyone it named, while it is not over;
    /// past its age, or with no chain, nobody. Past an exit's gap alone, only whom a round
    /// still live named, from that round's position and never the current one: the exit's
    /// timer can land between a post and the heal of its round (CI soak 45269825608). Such a
    /// round began before the chain was over, before the exit or inside its gap, as every
    /// post on this chain was sealed then: whatever finds a chain over ends it (`over`). The
    /// one who left gets by it no more than being named gave them: a round names them only
    /// if they were owed its key when it began, before the chain was over, and nothing sealed
    /// once it was over is on this chain. What was sealed on it after the exit, inside its
    /// gap, is open to whoever holds it, them too. The honest relay passes a leaver no ask,
    /// hello or wrap; through one that does, a live round that named them still hands them
    /// its message, which they may never have got, and with it the posts inside the gap, until
    /// the round's life ends, past the chain's end too (`end_chain`).
    fn chain_answers(&self, id: u32, now: u64) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        if !self.named.contains(&id) {
            return false;
        }
        if !self.over(now) {
            return true;
        }
        now.saturating_sub(started) < chain_age_limit(self.named.len())
            && self.round_for(id, now).is_some()
    }

    /// Whether a hand-off to `id` for `what` may still go: a key, an ask to open, a wrap
    /// after a hello. That is, whether `hand_off` has a key for it: from this chain
    /// (`chain_answers`), or from a round of a chain that ended here and still owes them
    /// (`end_chain`), if that chain is among the newest that owe them. Nobody a round did not
    /// name gets a key from it, and nothing sealed after a chain ended is on it.
    fn answers(&self, id: u32, what: For, now: u64) -> bool {
        !self.hand_off(id, &[what], now).is_empty()
    }

    /// The keys a hand-off to `id` for any of `whats` carries now, one a chain, the oldest
    /// chain first by chain number: a round's own message, or None for this chain's current
    /// position, which only a chain not over gives. Of the chains that owe them, the newest
    /// `MAX_SENDER_KEY_STATES` alone, and of those whichever `whats` covers: so this chain,
    /// when it owes them, is always the last, and nothing goes for an older chain past those,
    /// not even for its own `For::Chain`, as its key could drop one of the newest at them.
    fn hand_off(
        &self,
        id: u32,
        whats: &[For],
        now: u64,
    ) -> Vec<(u64, Option<&Zeroizing<Vec<u8>>>)> {
        let mut keys: Vec<(u64, Option<&Zeroizing<Vec<u8>>>)> = self
            .retired
            .iter()
            .filter(|r| r.owes(id, now))
            .map(|r| (r.chain, Some(&r.round.message)))
            .collect();
        if self.chain_answers(id, now) {
            let round = self.round_for(id, now).map(|round| &round.message);
            keys.push((self.chain, round));
        }
        // `retired` goes up by chain, one round a reader a chain (`end_chain`)
        let older = keys.len().saturating_sub(MAX_SENDER_KEY_STATES);
        keys.drain(..older);
        keys.retain(|(chain, _)| whats.iter().any(|what| what.covers(*chain)));
        keys
    }

    /// The newest round of this chain still live that named `id`.
    fn round_for(&self, id: u32, now: u64) -> Option<&Round> {
        self.rounds.iter().rev().find(|round| {
            round.named.contains(&id) && now.saturating_sub(round.started) < ROUND_LIFE_MS
        })
    }

    /// The chain ends: nothing more is sealed on it, nor handed out at its current position.
    /// Its rounds still live go on answering whom each named, from its own message, until
    /// that round's life ends, and never past this chain's age as it stands now: a reader
    /// whose heal or open for a post before the end is in flight still gets that post, and
    /// the next chain's key too, while it is among the newest chains that owe them
    /// (`hand_off`). Each reader only from the round `round_for` gives them, so one round a
    /// reader a chain. One who left stays on them, as on this chain (`chain_answers`): a
    /// relay passing what an honest one would not can still hand them a round's message, and
    /// with it what went on this chain inside the exit's gap.
    fn end_chain(&mut self, now: u64) {
        if let Some(started) = self.started {
            let limit = started.saturating_add(chain_age_limit(self.named.len()));
            let mut seen = HashSet::new();
            for mut round in std::mem::take(&mut self.rounds).into_iter().rev() {
                let until = round.started.saturating_add(ROUND_LIFE_MS).min(limit);
                if now >= until {
                    continue;
                }
                round.named.retain(|id| seen.insert(*id));
                if !round.named.is_empty() {
                    self.retired.push(Retired {
                        chain: self.chain,
                        round,
                        until,
                    });
                }
            }
        }
        self.chain += 1;
        self.started = None;
        self.named.clear();
        self.rounds.clear();
        self.exited = false;
    }
}

/// A post with no key yet.
struct HeldPost {
    username: String,
    account: Option<[u8; 16]>,
    is_admin: bool,
    is_moderator: bool,
    ciphertext: Vec<u8>,
    timestamp: u64,
    arrived: u64,
}

/// One writer's posts held in one channel, oldest first.
#[derive(Default)]
struct HeldPosts {
    posts: VecDeque<HeldPost>,
    bytes: usize,
    /// Asked for the key by `KeyWanted`.
    asked: bool,
}

/// A token bucket on the app's own clock.
#[derive(Default)]
struct Bucket {
    spent: f64,
    at: u64,
}

impl Bucket {
    fn take(&mut self, burst: f64, per_sec: f64, now: u64) -> bool {
        let refill = now.saturating_sub(self.at) as f64 / 1000.0 * per_sec;
        self.spent = (self.spent - refill).max(0.0);
        self.at = now;
        if self.spent + 1.0 > burst {
            return false;
        }
        self.spent += 1.0;
        true
    }
}

#[derive(Default)]
struct Live {
    /// When this connection started, which dates a session it made.
    connected_at: u64,
    /// On mobile data: asks before a large key job, and reader's bucket is smaller.
    metered: bool,
    /// What key jobs took on mobile data, and since when.
    metered_spent: u64,
    metered_since: u64,
    /// Gated channels: a guest is refused there, either way.
    gated: HashSet<u32>,
    /// Followed but quiet: no post, no key.
    quiet: HashSet<u32>,
    /// Who a list or a frame has named, and the account if it said one. A bare id means
    /// nothing without this: `check_identity` is a no-op off the roster.
    people: HashMap<u32, Option<[u8; 16]>>,
    /// What those lists call them, for naming a reader to whoever hands them a key.
    names: HashMap<u32, String>,
    /// Each account's last id here, and the id it had before: someone who reconnected while
    /// we stayed is found by that, since the session runs under the old one.
    last_id: HashMap<[u8; 16], u32>,
    prior_id: HashMap<u32, u32>,
    /// The warnings given once, by kind and channel.
    warned: HashSet<(&'static str, u32)>,
    /// Records from before this connection, and which of ours came from there, since
    /// when. Those read only as keys: a direct message needs a session both ends hold.
    kept: KeptSessions,
    moved: HashMap<u32, u64>,

    writing: HashMap<u32, Writing>,
    /// Wraps to make, by channel and reader, in the order they were first owed: a reader's
    /// in a channel go as one hand-off, in the first frame that takes them, however many were
    /// queued (`Wraps`, `next_wraps`). And people to ask to open, in the order they were owed:
    /// by channel, reader, and what for.
    wraps: Wraps,
    opens: VecDeque<(u32, u32, For)>,
    /// Asked to open, no hello yet. Out of how many, when.
    awaiting: HashSet<u32>,
    open_frame: usize,
    opens_sent_at: u64,
    /// New session keys are due, and when they last went.
    renew_due: bool,
    last_renew: u64,
    /// The relay ran low on our one-time keys: more go when the job ends.
    refill_due: bool,
    /// One reset per reader per ten minutes, and all `KeyWanted` under one budget.
    resets: HashMap<u32, u64>,
    wanted_bucket: Bucket,

    held: HashMap<(u32, u32), HeldPosts>,
    held_bytes: usize,
    /// Reader-wide: `KeyWanted`, and hellos made.
    key_wanted_bucket: Bucket,
    hello_bucket: Bucket,
    /// When each writer's ask to open was last taken. Ids change per connection, so a real
    /// reconnect is not held back.
    opened_for: HashMap<u32, u64>,
    /// Writers we asked for a key: their next ask to open is taken at once.
    key_asked: HashSet<u32>,

    /// Hand-offs to ask, as (target, channel, since when), and the last that went.
    asks: VecDeque<(u32, u32, u64)>,
    last_ask: u64,
    /// The sealed asks out, by (channel, target): an answer is taken only to one of these.
    asked: HashMap<(u32, u32), u64>,
    /// Sealed messages sent lately per target, which the relay may answer "not delivered".
    sealed_out: HashMap<u32, (u32, u64)>,
    /// Bundles we asked for an ask.
    bundle_asked: HashSet<u32>,

    /// The pages of pins are out (`sync::pins`): a key job would decide on pins not read,
    /// so its frames and the posts that start one wait here.
    pins_wait: bool,
    pin_frames: VecDeque<ServerMessage>,
    pin_posts: VecDeque<(u32, Zeroizing<Vec<u8>>, u64)>,
}

impl ChannelKeying {
    /// This connection is on the live path, from `now`.
    pub fn live_start(&mut self, now: u64) {
        self.live.connected_at = now;
        self.live.last_renew = now;
    }

    /// On mobile data or not. Off until a host says so.
    pub fn live_set_metered(&mut self, metered: bool) {
        self.live.metered = metered;
    }

    /// Take these channels whole or quiet.
    pub fn live_set_quiet(&mut self, channels: &[u32], quiet: bool) {
        for channel in channels {
            if quiet {
                self.live.quiet.insert(*channel);
            } else {
                self.live.quiet.remove(channel);
            }
        }
    }

    /// Takes over what an earlier connection of this account kept (`live_keep_sessions`):
    /// its sessions, and into `stores` what it read, so a key of then the relay held back
    /// opens nothing read then (`group::open_once`).
    pub fn live_adopt_kept(&mut self, stores: &mut SignalStores, mut kept: KeptSessions) {
        stores
            .sender_key
            .adopt_reads(std::mem::take(&mut kept.reads));
        self.live.kept = kept;
    }

    /// What this connection hands to the next: every session with an account, by account,
    /// over what it took over and did not use, and what was read here, its own included.
    /// Called before the stores go. A guest passes nothing on, and calls nothing.
    pub fn live_keep_sessions(&mut self, stores: &SignalStores, now: u64) -> KeptSessions {
        let mut kept = std::mem::take(&mut self.live.kept);
        // A copy: a frame the host still feeds this connection before the end reads by it
        kept.reads = stores.sender_key.kept_reads();
        // Oldest id first: a peer who reconnected here is the same account twice, and the
        // later session is the one both ends hold.
        let mut sessions: Vec<(u32, &[u8])> = stores.session.by_user().collect();
        sessions.sort_unstable_by_key(|(id, _)| *id);
        for (id, record) in sessions {
            if let Some(Some(account)) = self.live.people.get(&id) {
                let born = self
                    .live
                    .moved
                    .get(&id)
                    .copied()
                    .unwrap_or(self.live.connected_at);
                kept.put(*account, record, born, now);
            }
        }
        kept.trim(now);
        kept
    }

    /// Someone a list or a frame named. `true` the first time, or under another account.
    /// A row with no account does not take one away: an anonymous room's list shows none.
    pub fn live_note_person(&mut self, user_id: u32, account: Option<[u8; 16]>) -> bool {
        if user_id == 0 {
            return false;
        }
        match self.live.people.get(&user_id) {
            Some(known) if account.is_none() || *known == account => false,
            _ => {
                self.live.people.insert(user_id, account);
                if let Some(account) = account {
                    if let Some(before) = self.live.last_id.insert(account, user_id) {
                        if before != user_id {
                            self.live.prior_id.insert(user_id, before);
                            // Their older id is no one's now, ids not coming round again: its
                            // name and its own step back go, or the maps grew with every
                            // reconnect a long connection saw (R3 F9). The step from this id
                            // stays, for the session to move by, and the old id's account
                            // while a session is under it (`live_tick` trims the rest)
                            self.live.names.remove(&before);
                            self.live.prior_id.remove(&before);
                        }
                    }
                }
                true
            }
        }
    }

    /// A session to wrap in or read by for `user_id`: one here, or one this account had
    /// under its last id, or one kept from before this connection. On need it goes under
    /// their current id, and `save_identity` runs it past the pins again. Those read only
    /// as keys. Voice rooms and direct messages never come this way.
    fn find_session(
        &mut self,
        stores: &mut SignalStores,
        user_id: u32,
        account: Option<[u8; 16]>,
        now: u64,
    ) -> bool {
        if stores.session.has(user_id) {
            return true;
        }
        let Some(account) = account else {
            return false;
        };
        let live = &mut self.live;
        if let Some(before) = live.prior_id.remove(&user_id) {
            if let Some(record) = stores.session.take(before) {
                let born = live.moved.remove(&before).unwrap_or(live.connected_at);
                if now.saturating_sub(born) < KEPT_MS {
                    stores.session.put(user_id, record);
                    live.moved.insert(user_id, born);
                    return true;
                }
            }
        }
        match live.kept.take(&account, now) {
            Some((record, born)) => {
                stores.session.put(user_id, record);
                live.moved.insert(user_id, born);
                true
            }
            None => false,
        }
    }

    /// The rows of a list, for the pins: those it is news of.
    pub fn live_note_rows(&mut self, stores: &SignalStores, rows: &[UserInfo]) -> Vec<Seen> {
        for row in rows.iter().filter(|row| !row.username.is_empty()) {
            self.live.names.insert(row.user_id, row.username.clone());
        }
        rows.iter()
            .filter(|row| self.live_note_person(row.user_id, row.account))
            .map(|row| Seen {
                user_id: row.user_id,
                account: row.account,
                name: row.username.clone(),
                identity: stores.identity.identity_of(row.user_id).map(<[u8]>::to_vec),
            })
            .collect()
    }

    /// A session with `user_id` came up that both ends hold: not one kept from earlier.
    pub fn live_session_up(&mut self, user_id: u32) {
        self.live.moved.remove(&user_id);
    }

    /// A kept session whose peer's key disagrees with their pin: gone, so what comes next
    /// opens afresh and is checked as anyone's is. `false`: it was no kept session.
    pub fn live_drop_kept_session(&mut self, stores: &mut SignalStores, user_id: u32) -> bool {
        if self.live.moved.remove(&user_id).is_none() {
            return false;
        }
        stores.session.take(user_id);
        true
    }

    /// No key job and no key frame until `live_pins_in`.
    pub fn live_wait_for_pins(&mut self) {
        self.live.pins_wait = true;
    }

    /// Whether the pages of pins are still out.
    pub fn live_pins_out(&self) -> bool {
        self.live.pins_wait
    }

    /// Whether a host holds this frame back now, and hands it on in order after `live_pins_in`.
    pub fn live_holds_frame(&self, msg: &ServerMessage) -> bool {
        self.live.pins_wait && waits_for_pins(msg)
    }

    /// The pages of pins are in: what waited for them, in the order it came.
    pub fn live_pins_in(
        &mut self,
        stores: &mut SignalStores,
        own_channel: u32,
        now: u64,
    ) -> LiveOut {
        let mut out = LiveOut::default();
        if !std::mem::take(&mut self.live.pins_wait) {
            return out;
        }
        for frame in std::mem::take(&mut self.live.pin_frames) {
            out.absorb(self.live_frame(stores, own_channel, &frame, now));
        }
        for (channel_id, payload, _) in std::mem::take(&mut self.live.pin_posts) {
            match self.live_post(stores, channel_id, payload.to_vec(), now) {
                Ok(more) => out.absorb(more),
                Err(e) => {
                    tracing::warn!(channel_id, "a post that waited could not go: {e}");
                    out.emit.push((
                        "channel-undelivered",
                        json!({ "channel_id": channel_id, "expired": 1 }),
                    ));
                }
            }
        }
        out.work |= self.live_has_work();
        out
    }

    /// A post in a text channel. It goes behind the check this starts, or behind the check
    /// already out. Its own row shows it as sent either way. `payload` is what the envelope
    /// holds.
    pub fn live_post(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        payload: Vec<u8>,
        now: u64,
    ) -> Result<LiveOut, String> {
        let own = stores.own_user_id;
        let payload = Zeroizing::new(payload);
        if self.live.pins_wait {
            self.live.pin_posts.push_back((channel_id, payload, now));
            return Ok(LiveOut::default());
        }
        let w = self.live.writing.entry(channel_id).or_default();
        let mut out = LiveOut::default();
        if w.check_out.is_some() || w.asking.is_some() {
            w.waiting.push_back(payload);
            return Ok(out);
        }
        if w.over(now) {
            // Forgotten here, not when the answer comes: nothing more is sealed on it, nor
            // handed out at its position; its live rounds still answer whom they named
            group::forget_own_sender_key(stores, own, channel_id);
            w.end_chain(now);
            w.check_out = Some((now, true));
            w.waiting.push_back(payload);
            out.send.push(ClientMessage::KeyCheck {
                channel_id,
                restart: true,
            });
            return Ok(out);
        }
        let restart = std::mem::take(&mut w.retell);
        w.check_out = Some((now, restart));
        w.waiting.push_back(payload);
        out.send.push(ClientMessage::KeyCheck {
            channel_id,
            restart,
        });
        Ok(out)
    }

    /// A person's answer to "this key job is large, on mobile data". No: what waits is
    /// dropped, and said to be.
    pub fn live_answer_job(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        go: bool,
        now: u64,
    ) -> LiveOut {
        let mut out = LiveOut::default();
        let Some(w) = self.live.writing.get_mut(&channel_id) else {
            return out;
        };
        let Some(named) = w.asking.take() else {
            return out;
        };
        // What was true when it was asked may not be now (R3 F13). A chain past its age while
        // the question was up answers nobody: sealed on it the posts would open for none of
        // those just told they can read them. Past an exit's gap, for the one who left. A
        // check for everyone starts again, as a post on an over chain does, and the chain's
        // live rounds still answer whom they named (`end_chain`). (Someone told of as gone
        // meanwhile is off `asking` already.)
        if go && w.started.is_some() && w.over(now) {
            group::forget_own_sender_key(stores, stores.own_user_id, channel_id);
            w.end_chain(now);
            w.check_out = Some((now, true));
            out.send.push(ClientMessage::KeyCheck {
                channel_id,
                restart: true,
            });
            return out;
        }
        if go {
            self.start_round(stores, channel_id, named, now, &mut out);
        } else {
            w.retell = true;
            drop_waiting(w, channel_id, &mut out);
        }
        out
    }

    /// A frame of the live path. Everything else is answered by nothing here.
    pub fn live_frame(
        &mut self,
        stores: &mut SignalStores,
        own_channel: u32,
        msg: &ServerMessage,
        now: u64,
    ) -> LiveOut {
        let mut out = LiveOut::default();
        if self.live.pins_wait
            && matches!(
                msg,
                ServerMessage::KeysOwed { .. }
                    | ServerMessage::SessionAsked { .. }
                    | ServerMessage::SessionHello { .. }
                    | ServerMessage::TextKeyReceived { .. }
                    | ServerMessage::KeyWanted { .. }
            )
        {
            if self.live.pin_frames.len() >= PIN_FRAMES_MOST {
                self.live.pin_frames.pop_front();
            }
            self.live.pin_frames.push_back(msg.clone());
            return out;
        }
        match msg {
            ServerMessage::TextJoined { joined, refused } => {
                self.text_joined(stores, joined, refused, &mut out);
            }
            ServerMessage::KeysOwed {
                channel_id,
                ids,
                rows,
                more,
                refused,
            } => {
                out.seen.extend(self.live_note_rows(stores, rows));
                self.note_gated_people(
                    *channel_id,
                    ids.iter().chain(rows.iter().map(|row| &row.user_id)),
                    &mut out,
                );
                self.keys_owed(
                    stores,
                    *channel_id,
                    (ids, rows),
                    *more,
                    *refused,
                    now,
                    &mut out,
                );
            }
            ServerMessage::SessionAsked {
                channel_id,
                from,
                account,
                name,
                bundle,
            } => {
                if self.live_note_person(*from, *account) {
                    out.seen.push(Seen {
                        user_id: *from,
                        account: *account,
                        name: name.clone(),
                        identity: None,
                    });
                }
                self.note_gated_people(*channel_id, [from], &mut out);
                self.session_asked(stores, *channel_id, *from, *account, bundle, now, &mut out);
            }
            ServerMessage::SessionHello {
                from,
                message_type,
                ciphertext,
            } => self.session_hello(stores, *from, *message_type, ciphertext, now, &mut out),
            ServerMessage::TextKeyReceived {
                channel_id,
                from,
                account,
                message_type,
                ciphertext,
            } => {
                if self.in_channel(own_channel, *channel_id) {
                    self.note_gated_people(*channel_id, [from], &mut out);
                    self.text_key(
                        stores,
                        *channel_id,
                        *from,
                        *account,
                        (*message_type, ciphertext),
                        now,
                        &mut out,
                    );
                }
            }
            ServerMessage::KeyWanted {
                channel_id,
                from,
                reset,
            } => self.key_wanted(stores, *channel_id, *from, *reset, now, &mut out),
            ServerMessage::ChannelExits { channels } => {
                for channel in channels {
                    if let Some(w) = self.live.writing.get_mut(channel) {
                        w.exited = true;
                    }
                }
            }
            ServerMessage::MemberGone {
                channel_id,
                user_id,
            } => {
                // Whatever the relay says about keys, this chain ends: a person told of as
                // gone and seated again without a word is named again that way. Nor does a
                // round of a chain that ended answer them.
                if let Some(w) = self.live.writing.get_mut(channel_id) {
                    w.exited = true;
                    w.named.remove(user_id);
                    for round in &mut w.rounds {
                        round.named.remove(user_id);
                    }
                    w.retired.retain_mut(|r| {
                        r.round.named.remove(user_id);
                        !r.round.named.is_empty()
                    });
                    // Nor named by a yes to a question asked before they went (R3 F13)
                    if let Some(asked) = w.asking.as_mut() {
                        asked.retain(|id| id != user_id);
                    }
                }
                out.emit.push((
                    "member-gone",
                    json!({ "channel_id": channel_id, "user_id": user_id }),
                ));
            }
            ServerMessage::TextPost {
                channel_id,
                user_id,
                username,
                account,
                is_admin,
                is_moderator,
                ciphertext,
                timestamp,
            } => {
                let post = HeldPost {
                    username: username.clone(),
                    account: *account,
                    is_admin: *is_admin,
                    is_moderator: *is_moderator,
                    ciphertext: ciphertext.clone(),
                    timestamp: *timestamp,
                    arrived: now,
                };
                self.text_post(stores, own_channel, *channel_id, *user_id, post, &mut out);
                self.note_gated_people(*channel_id, [user_id], &mut out);
            }
            ServerMessage::ChannelPage {
                channel_id,
                ids,
                rows,
                next,
                total,
            } => {
                out.seen.extend(self.live_note_rows(stores, rows));
                self.note_gated_people(
                    *channel_id,
                    ids.iter().chain(rows.iter().map(|row| &row.user_id)),
                    &mut out,
                );
                out.emit.push((
                    "channel-page",
                    json!({ "channel_id": channel_id, "ids": ids, "rows": rows, "next": next, "total": total }),
                ));
            }
            ServerMessage::ChannelMarks { marks } => {
                let marks: Vec<Value> = marks
                    .iter()
                    .map(|(channel_id, at)| json!({ "channel_id": channel_id, "last_post_ms": at }))
                    .collect();
                out.emit.push(("channel-marks", json!({ "marks": marks })));
            }
            ServerMessage::Evicted { channel_id, reason } => {
                out.emit.push((
                    "evicted",
                    json!({ "channel_id": channel_id, "reason": reason }),
                ));
            }
            ServerMessage::PreKeysLow { .. } => {
                self.live.refill_due = true;
                out.work = true;
            }
            _ => {}
        }
        out
    }

    /// Who a gated channel's frame named, for the pins.
    fn note_gated_people<'a>(
        &self,
        channel_id: u32,
        ids: impl IntoIterator<Item = &'a u32>,
        out: &mut LiveOut,
    ) {
        if self.live.gated.contains(&channel_id) {
            out.gated_people.extend(
                ids.into_iter()
                    .filter_map(|id| self.live.people.get(id).copied().flatten()),
            );
        }
    }

    fn text_joined(
        &mut self,
        stores: &mut SignalStores,
        joined: &[(u32, bool, bool, u64)],
        refused: &[u32],
        out: &mut LiveOut,
    ) {
        let own = stores.own_user_id;
        let mut rows = Vec::with_capacity(joined.len());
        for (channel_id, listen_only, gated, last_post_ms) in joined.iter().copied() {
            if self.join_text(channel_id) {
                self.reset_channel(Some(&mut *stores), own, channel_id);
                out.entered.push(channel_id);
            }
            let had_gate = if gated {
                self.live.gated.insert(channel_id);
                out.gated.push(channel_id);
                false
            } else {
                self.live.gated.remove(&channel_id)
            };
            if had_gate {
                warn_of(out, "gate-gone", channel_id);
            }
            rows.push(json!({
                "channel_id": channel_id,
                "listen_only": listen_only,
                "gated": gated,
                "last_post_ms": last_post_ms,
            }));
        }
        out.emit
            .push(("text-joined", json!({ "joined": rows, "refused": refused })));
    }

    #[allow(clippy::too_many_arguments)]
    fn keys_owed(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        (ids, rows): (&[u32], &[UserInfo]),
        more: bool,
        refused: bool,
        now: u64,
        out: &mut LiveOut,
    ) {
        let own = stores.own_user_id;
        let Some(w) = self.live.writing.get_mut(&channel_id) else {
            return;
        };
        // Nobody asked: a relay cannot make an app wrap by answering what it never asked
        let Some((_, restart)) = w.check_out else {
            return;
        };
        if refused {
            w.check_out = None;
            w.owed.clear();
            w.retell = true;
            drop_waiting(w, channel_id, out);
            return;
        }
        w.owed.extend(ids.iter().copied());
        w.owed.extend(rows.iter().map(|row| row.user_id));
        if more {
            return;
        }
        let owed = std::mem::take(&mut w.owed);
        w.check_out = None;
        // The chain went over while the check was out (CI soak 45269825608): past its age,
        // or past an exit's gap, the exit having come while the check was out or before it,
        // inside the gap. Sealed on this chain what waits would go on one the one who left
        // holds, or past its age, open for nobody. A check for everyone starts again, as a
        // post on an over chain does, and what waits stays for its answer, which finds no
        // chain and starts one: so this asks once. The chain's live rounds still answer whom
        // they named (`end_chain`), so a heal in flight for a post before still comes.
        if w.started.is_some() && w.over(now) {
            group::forget_own_sender_key(stores, own, channel_id);
            w.end_chain(now);
            w.check_out = Some((now, true));
            out.send.push(ClientMessage::KeyCheck {
                channel_id,
                restart: true,
            });
            return;
        }
        let gated = self.live.gated.contains(&channel_id);
        let (mut named, mut unlisted, mut guests) = (Vec::with_capacity(owed.len()), false, false);
        for id in owed {
            if id == own {
                continue;
            }
            match self.live.people.get(&id) {
                // A bare id nobody listed: a stranger in waiting, unchecked by any pin
                None => unlisted = true,
                Some(None) if gated => guests = true,
                // Asked for everyone: who holds this chain already needs nothing
                Some(_) if restart && w.named.contains(&id) => {}
                Some(_) => named.push(id),
            }
        }
        // The relay counts them as told. Right after a connect the public lists may simply
        // not be here yet, so it takes a second answer to say so.
        let again = std::mem::replace(&mut w.unlisted_once, unlisted);
        w.retell |= unlisted;
        if unlisted && again && self.live.warned.insert(("unlisted", 0)) {
            warn_of(out, "unlisted", channel_id);
        }
        if guests && self.live.warned.insert(("guest-in-gate", channel_id)) {
            warn_of(out, "guest-in-gate", channel_id);
        }
        if self.live.metered {
            let bytes = self.job_bytes(stores, &named, now);
            if now.saturating_sub(self.live.metered_since) >= METERED_HOUR_MS {
                self.live.metered_since = now;
                self.live.metered_spent = 0;
            }
            if self.live.metered_spent + bytes > METERED_JOB_BYTES {
                out.emit.push((
                    "key-job-ask",
                    json!({ "channel_id": channel_id, "people": named.len(), "bytes": bytes }),
                ));
                if let Some(w) = self.live.writing.get_mut(&channel_id) {
                    w.asking = Some(named);
                }
                return;
            }
            self.live.metered_spent += bytes;
        }
        self.start_round(stores, channel_id, named, now, out);
    }

    /// What wrapping for these takes, on the link that pays for it.
    fn job_bytes(&self, stores: &SignalStores, named: &[u32], now: u64) -> u64 {
        named
            .iter()
            .map(|id| {
                let kept = matches!(
                    self.live.people.get(id),
                    Some(Some(account)) if self.live.kept.holds(account, now)
                );
                if stores.session.has(*id) || kept {
                    WRAP_BYTES
                } else {
                    WRAP_BYTES + OPEN_BYTES
                }
            })
            .sum()
    }

    /// The round: one sender key message at the current position, held with the set just
    /// named. Only then the posts, and the wraps behind them, so a reader's upload is not
    /// what a person's message waits for.
    fn start_round(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        named: Vec<u32>,
        now: u64,
        out: &mut LiveOut,
    ) {
        let own = stores.own_user_id;
        let message = match ready(group::create_distribution_message(stores, own, channel_id)) {
            Ok(message) => Zeroizing::new(message),
            Err(e) => {
                tracing::warn!(channel_id, "could not make a sender key: {e}");
                if let Some(w) = self.live.writing.get_mut(&channel_id) {
                    w.retell = true;
                    drop_waiting(w, channel_id, out);
                }
                return;
            }
        };
        let Some(w) = self.live.writing.get_mut(&channel_id) else {
            return;
        };
        if w.started.is_none() && named.is_empty() {
            out.emit
                .push(("nobody-here", json!({ "channel_id": channel_id })));
        }
        w.started.get_or_insert(now);
        let chain = w.chain;
        if !named.is_empty() {
            w.named.extend(named.iter().copied());
            w.rounds.push(Round {
                message,
                started: now,
                named: named.iter().copied().collect(),
            });
            // Only this device hands them a key, so only it can say who it just handed one
            // to. The front end says so where who reads is what matters.
            let readers: Vec<Value> = named
                .iter()
                .map(|id| {
                    json!({
                        "user_id": id,
                        "account": self.live.people.get(id).copied().flatten(),
                        "name": self.live.names.get(id).map_or("", String::as_str),
                    })
                })
                .collect();
            out.emit.push((
                "key-readers",
                json!({ "channel_id": channel_id, "readers": readers }),
            ));
            let mut sorted = named;
            sorted.sort_unstable();
            // By whether a session is there, then by id, and never by who was mentioned,
            // which would show the relay who was. This chain's key alone: what one that
            // ended still owes them is out already, or queued as its own, which goes with
            // this in one hand-off; a hello or an ask brings what the newest chains owe.
            for id in sorted {
                let account = self.live.people.get(&id).copied().flatten();
                if self.find_session(stores, id, account, now) {
                    self.live.wraps.push(channel_id, id, For::Chain(chain));
                } else {
                    self.live
                        .opens
                        .push_back((channel_id, id, For::Chain(chain)));
                }
            }
            self.live.renew_due = true;
            out.work = true;
        }
        let Some(w) = self.live.writing.get_mut(&channel_id) else {
            return;
        };
        let (mut failed, waiting) = (0, std::mem::take(&mut w.waiting));
        for payload in waiting {
            match post_frame(stores, channel_id, &payload) {
                Ok(frame) => out.send.push(frame),
                Err(e) => {
                    tracing::warn!(channel_id, "could not encrypt a post: {e}");
                    failed += 1;
                }
            }
        }
        if failed > 0 {
            out.emit.push((
                "channel-undelivered",
                json!({ "channel_id": channel_id, "expired": failed }),
            ));
        }
    }

    /// A writer has no session with us and is about to write. A hello names nobody, so
    /// asking costs a writer nothing it can use to read: it costs us an upload, which is
    /// what the two limits are for.
    #[allow(clippy::too_many_arguments)]
    fn session_asked(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        from: u32,
        account: Option<[u8; 16]>,
        bundle: &PreKeyBundleData,
        now: u64,
        out: &mut LiveOut,
    ) {
        if !self.text_channels.contains(&channel_id) || self.live.quiet.contains(&channel_id) {
            return;
        }
        if account.is_none() && self.live.gated.contains(&channel_id) {
            if self.live.warned.insert(("guest-in-gate", channel_id)) {
                warn_of(out, "guest-in-gate", channel_id);
            }
            return;
        }
        let we_asked = self.live.key_asked.remove(&from);
        let lately = self
            .live
            .opened_for
            .get(&from)
            .is_some_and(|at| now.saturating_sub(*at) < REOPEN_MS);
        if lately && !we_asked {
            return;
        }
        let (burst, per_sec) = if self.live.metered {
            (32.0, 0.25)
        } else {
            (128.0, 2.0)
        };
        if !self.live.hello_bucket.take(burst, per_sec, now) {
            return;
        }
        self.live.opened_for.insert(from, now);
        out.check.push((from, bundle.identity_key.clone()));
        // Beside what is there, which libsignal archives and decrypt still tries: that is
        // what makes two people opening each other at once safe.
        let hello = ready(session::establish_session(stores, from, bundle))
            .and_then(|()| ready(session::encrypt_message(stores, from, HELLO)));
        match hello {
            Ok((ciphertext, message_type)) => {
                self.live.moved.remove(&from);
                out.made.push(from);
                out.send.push(ClientMessage::SessionHello {
                    to: from,
                    message_type,
                    ciphertext,
                });
            }
            Err(e) => tracing::warn!(from, "could not open the session asked for: {e}"),
        }
    }

    /// A reader opened a session. It names nobody: a wrap goes only for a chain that has
    /// already named them, and only while that chain still answers them: past an exit's gap,
    /// or once it ended, from a live round that named them (`Writing::answers`). Which ask
    /// it answers it does not say, so it gets them whatever is owed, in one session, of the
    /// newest chains that owe them (`Writing::hand_off`).
    fn session_hello(
        &mut self,
        stores: &mut SignalStores,
        from: u32,
        message_type: u8,
        ciphertext: &[u8],
        now: u64,
        out: &mut LiveOut,
    ) {
        if let Err(e) = ready(session::decrypt_message(
            stores,
            from,
            ciphertext,
            message_type,
        )) {
            tracing::warn!(from, "a hello that does not open: {e}");
            return;
        }
        self.live.moved.remove(&from);
        self.live.awaiting.remove(&from);
        // What just answered it is in memory until the keys it used go
        self.live.renew_due = true;
        out.made.push(from);
        let Live { writing, wraps, .. } = &mut self.live;
        for (channel_id, w) in writing.iter() {
            if w.answers(from, For::Owed, now) {
                wraps.push(*channel_id, from, For::Owed);
                out.work = true;
            }
        }
    }

    /// A writer's key. A relay lying about the account gets a failed MAC, and the same heal.
    #[allow(clippy::too_many_arguments)]
    fn text_key(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        from: u32,
        account: Option<[u8; 16]>,
        (message_type, ciphertext): (u8, &[u8]),
        now: u64,
        out: &mut LiveOut,
    ) {
        self.find_session(stores, from, account, now);
        let opened = ready(session::decrypt_message(
            stores,
            from,
            ciphertext,
            message_type,
        ))
        .and_then(|plain| {
            ready(group::process_distribution_message(
                stores, from, channel_id, &plain,
            ))
        });
        match opened {
            Ok(()) => {
                if message_type == 1 {
                    self.live.moved.remove(&from);
                    out.made.push(from);
                }
                self.record_received(channel_id, from);
                self.open_held(stores, channel_id, from, out);
            }
            Err(e) => {
                tracing::info!(
                    from,
                    channel_id,
                    "a key that does not open, asking again: {e}"
                );
                // A kept record that fails is of no more use: their app has restarted
                if self.live.moved.remove(&from).is_some() {
                    stores.session.take(from);
                }
                self.ask_key(channel_id, from, true, now, out);
            }
        }
    }

    /// Asks a writer for their key, under one budget for all of them, so a raider's junk
    /// posts cannot make every reader send frames in the queue voice shares.
    fn ask_key(&mut self, channel_id: u32, from: u32, reset: bool, now: u64, out: &mut LiveOut) {
        if !self.live.key_wanted_bucket.take(8.0, 1.0, now) {
            return;
        }
        self.live.key_asked.insert(from);
        out.send.push(ClientMessage::KeyWanted {
            channel_id,
            from,
            reset,
        });
    }

    /// A reader lacks our key here, of which chain it does not say: whatever is owed them, of
    /// the newest chains that owe them (`Writing::hand_off`).
    /// From a round naming them, or else at the current position; past an exit's gap only
    /// from a live round that named them, which began before the chain was over; and from a
    /// live round of a chain that ended, that named them. A chain past its age answers
    /// nothing, and someone it never named gets nothing (`Writing::answers`).
    fn key_wanted(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        from: u32,
        reset: bool,
        now: u64,
        out: &mut LiveOut,
    ) {
        let Some(w) = self.live.writing.get(&channel_id) else {
            return;
        };
        if !w.answers(from, For::Owed, now) || !self.live.wanted_bucket.take(64.0, 2.0, now) {
            return;
        }
        out.work = true;
        if reset {
            if self
                .live
                .resets
                .get(&from)
                .is_some_and(|at| now.saturating_sub(*at) < REOPEN_MS)
            {
                return;
            }
            self.live.resets.insert(from, now);
            if stores.session.take(from).is_some() {
                self.live.moved.remove(&from);
                out.gone.push(from);
            }
            self.live.opens.push_back((channel_id, from, For::Owed));
            return;
        }
        let account = self.live.people.get(&from).copied().flatten();
        if self.find_session(stores, from, account, now) {
            self.live.wraps.push(channel_id, from, For::Owed);
        } else {
            self.live.opens.push_back((channel_id, from, For::Owed));
        }
    }

    /// A post, held if its key has not come.
    #[allow(clippy::too_many_arguments)]
    fn text_post(
        &mut self,
        stores: &mut SignalStores,
        own_channel: u32,
        channel_id: u32,
        from: u32,
        post: HeldPost,
        out: &mut LiveOut,
    ) {
        if from == stores.own_user_id
            || !self.in_channel(own_channel, channel_id)
            || self.live.quiet.contains(&channel_id)
        {
            return;
        }
        if self.live_note_person(from, post.account) {
            out.seen.push(Seen {
                user_id: from,
                account: post.account,
                name: post.username.clone(),
                identity: stores.identity.identity_of(from).map(<[u8]>::to_vec),
            });
        }
        // Whatever waits from them: a post on a chain whose key is here opens now, and
        // what is held waits for another key than this one.
        match ready(group::decrypt_group_message(
            stores,
            from,
            channel_id,
            &post.ciphertext,
        )) {
            Ok(plain) => {
                out.emit.push((
                    "channel-chat-message",
                    post_event(channel_id, from, &post, &plain),
                ));
                return;
            }
            Err(e) if !group::lacks_key(&e) => {
                tracing::info!(from, channel_id, "a post that cannot open: {e}");
                ring(out, channel_id, from, post.timestamp);
                return;
            }
            Err(_) => {}
        }
        self.hold_post(channel_id, from, post, out);
    }

    fn hold_post(&mut self, channel_id: u32, from: u32, post: HeldPost, out: &mut LiveOut) {
        let size = post.ciphertext.len();
        let held = self.live.held.entry((channel_id, from)).or_default();
        held.posts.push_back(post);
        held.bytes += size;
        self.live.held_bytes += size;
        if held.posts.len() > HOLD_PER_WRITER {
            self.evict_held((channel_id, from), out);
        }
        // The largest holder pays, so a raider's posts do not cost a real writer's
        while self.live.held_bytes > HOLD_BYTES {
            let largest = self
                .live
                .held
                .iter()
                .max_by_key(|(_, held)| held.bytes)
                .map(|(key, _)| *key);
            match largest {
                Some(key) => self.evict_held(key, out),
                None => break,
            }
        }
    }

    fn evict_held(&mut self, key: (u32, u32), out: &mut LiveOut) {
        let Some(held) = self.live.held.get_mut(&key) else {
            return;
        };
        if let Some(post) = held.posts.pop_front() {
            held.bytes -= post.ciphertext.len();
            self.live.held_bytes -= post.ciphertext.len();
            ring(out, key.0, key.1, post.timestamp);
        }
        if held.posts.is_empty() {
            self.live.held.remove(&key);
        }
    }

    /// A key came: whatever it opens, in order. A post from before its position never will.
    fn open_held(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        from: u32,
        out: &mut LiveOut,
    ) {
        let Some(held) = self.live.held.remove(&(channel_id, from)) else {
            return;
        };
        self.live.held_bytes -= held.bytes;
        let mut left = HeldPosts {
            asked: held.asked,
            ..HeldPosts::default()
        };
        for post in held.posts {
            match ready(group::decrypt_group_message(
                stores,
                from,
                channel_id,
                &post.ciphertext,
            )) {
                Ok(plain) => {
                    let mut event = post_event(channel_id, from, &post, &plain);
                    // It waited: its place among the others is by its own time
                    event["held"] = json!(true);
                    out.emit.push(("channel-chat-message", event));
                }
                Err(e) if group::lacks_key(&e) => {
                    left.bytes += post.ciphertext.len();
                    left.posts.push_back(post);
                }
                Err(_) => ring(out, channel_id, from, post.timestamp),
            }
        }
        if !left.posts.is_empty() {
            self.live.held_bytes += left.bytes;
            self.live.held.insert((channel_id, from), left);
        }
    }

    /// A second's work: posts and rounds that ran out, the key a held post has waited for,
    /// and old session keys going.
    pub fn live_tick(&mut self, stores: &mut SignalStores, now: u64) -> LiveOut {
        let mut out = LiveOut::default();
        // An account's older ids with no session left under them: nothing reads them now
        let live = &mut self.live;
        live.people.retain(|id, account| match account {
            Some(a) => live.last_id.get(a) == Some(id) || stores.session.has(*id),
            None => true,
        });
        live.names.retain(|id, _| live.people.contains_key(id));
        // Pages that do not come: what waited is said to be lost, as behind any answer
        while let Some((channel_id, ..)) = self
            .live
            .pin_posts
            .front()
            .filter(|(_, _, at)| now.saturating_sub(*at) >= PIN_POST_WAIT_MS)
        {
            out.emit.push((
                "channel-undelivered",
                json!({ "channel_id": channel_id, "expired": 1 }),
            ));
            self.live.pin_posts.pop_front();
        }
        for (channel_id, w) in &mut self.live.writing {
            w.rounds
                .retain(|round| now.saturating_sub(round.started) < ROUND_LIFE_MS);
            w.retired.retain(|r| now < r.until);
            if w.check_out
                .is_some_and(|(at, _)| now.saturating_sub(at) >= CHECK_WAIT_MS)
            {
                w.check_out = None;
                w.owed.clear();
                w.retell = true;
                drop_waiting(w, *channel_id, &mut out);
            }
        }
        let mut asks = Vec::new();
        let mut lost = Vec::new();
        self.live.held.retain(|(channel_id, from), held| {
            while held
                .posts
                .front()
                .is_some_and(|post| now.saturating_sub(post.arrived) >= HOLD_MS)
            {
                if let Some(post) = held.posts.pop_front() {
                    held.bytes -= post.ciphertext.len();
                    lost.push((*channel_id, *from, post.timestamp, post.ciphertext.len()));
                }
            }
            let waited = held
                .posts
                .front()
                .is_some_and(|post| now.saturating_sub(post.arrived) >= KEY_WANTED_AFTER_MS);
            if waited && !held.asked {
                asks.push((*channel_id, *from));
            }
            !held.posts.is_empty()
        });
        for (channel_id, from, timestamp, size) in lost {
            self.live.held_bytes -= size;
            ring(&mut out, channel_id, from, timestamp);
        }
        for (channel_id, from) in asks {
            let before = out.send.len();
            self.ask_key(channel_id, from, false, now, &mut out);
            if out.send.len() > before {
                if let Some(held) = self.live.held.get_mut(&(channel_id, from)) {
                    held.asked = true;
                }
            }
        }
        prekey::retire_session_keys(stores, now);
        if now.saturating_sub(self.live.last_renew) >= RENEW_EVERY_MS {
            self.live.renew_due = true;
        }
        self.live
            .resets
            .retain(|_, at| now.saturating_sub(*at) < REOPEN_MS);
        self.live
            .opened_for
            .retain(|_, at| now.saturating_sub(*at) < REOPEN_MS);
        self.live
            .asked
            .retain(|_, at| now.saturating_sub(*at) < ASK_LIFE_MS);
        self.live
            .sealed_out
            .retain(|_, (_, at)| now.saturating_sub(*at) < SEALED_UNDELIVERED_MS);
        out.work = self.live_has_work();
        out
    }

    /// Whether `live_next_frame` could have something now.
    pub fn live_has_work(&self) -> bool {
        !self.live.pins_wait
            && (!self.live.wraps.is_empty()
                || !self.live.opens.is_empty()
                || !self.live.asks.is_empty()
                || self.live.renew_due
                || self.live.refill_due)
    }

    /// The next key frame, if one may go now. One at a time: `in_call` asks fewer people to
    /// open at once, and the host pauses behind each. `wraps_most`: how many wraps it makes.
    pub fn live_next_frame(
        &mut self,
        stores: &mut SignalStores,
        now: u64,
        in_call: bool,
        wraps_most: usize,
    ) -> Option<ClientMessage> {
        if self.live.pins_wait {
            return None;
        }
        self.next_ask(stores, now)
            .or_else(|| self.next_wraps(stores, now, wraps_most))
            .or_else(|| self.next_opens(now, in_call))
            .or_else(|| self.job_over(stores, now))
    }

    /// A job that is over gets what it put off: one-time keys, then new session keys.
    fn job_over(&mut self, stores: &mut SignalStores, now: u64) -> Option<ClientMessage> {
        if !self.live.wraps.is_empty() || !self.live.opens.is_empty() {
            return None;
        }
        let settled = self.live.awaiting.is_empty()
            || now.saturating_sub(self.live.opens_sent_at) >= JOB_SETTLE_MS;
        if !settled {
            return None;
        }
        if std::mem::take(&mut self.live.refill_due) {
            match prekey::more_prekeys(stores, prekey::PREKEY_REFILL_COUNT) {
                Ok(prekeys) => return Some(ClientMessage::UploadPreKeys { prekeys }),
                Err(e) => tracing::warn!("could not make more pre-keys: {e}"),
            }
        }
        if self.live.renew_due && now.saturating_sub(self.live.last_renew) >= RENEW_GAP_MS {
            self.live.renew_due = false;
            self.live.last_renew = now;
            match prekey::renew_session_keys(stores, now) {
                Ok(frame) => return Some(frame),
                Err(e) => tracing::warn!("could not renew session keys: {e}"),
            }
        }
        None
    }

    /// A frame of wraps, all for one channel. Everything a reader waits for there goes as one
    /// hand-off, whatever queued it, in the first frame they go in: each chain's key once,
    /// the newest few, the oldest first and the current chain last (`Writing::hand_off`).
    /// A reader's keys go together, so a frame ends before a reader whose keys would take it
    /// past `most`, or past `WRAP_FRAME_BYTES` at the most a wrap can take. A frame touches
    /// only the readers it takes, and the one it leaves first for the next (`Wraps`).
    fn next_wraps(
        &mut self,
        stores: &mut SignalStores,
        now: u64,
        most: usize,
    ) -> Option<ClientMessage> {
        let own = stores.own_user_id;
        while let Some((channel_id, _)) = self.live.wraps.front() {
            let mut keys = Vec::new();
            let mut bytes = 0;
            // Made once per frame, and only if somebody needs it
            let mut current: Option<Zeroizing<Vec<u8>>> = None;
            while let Some((channel, id)) = self.live.wraps.front() {
                if channel != channel_id || keys.len() >= most || bytes >= WRAP_FRAME_BYTES {
                    break;
                }
                let owed: Vec<Option<Zeroizing<Vec<u8>>>> = match self.live.writing.get(&channel) {
                    Some(w) => w
                        .hand_off(id, self.live.wraps.front_whats(), now)
                        .into_iter()
                        .map(|(_, message)| message.cloned())
                        .collect(),
                    None => Vec::new(),
                };
                // A reader's keys go together: first in the next frame, if not all fit this one
                if !keys.is_empty()
                    && (keys.len() + owed.len() > most
                        || bytes + owed.len() * WRAP_MOST_BYTES > WRAP_FRAME_BYTES)
                {
                    break;
                }
                let whats = self.live.wraps.pop_front();
                for message in owed {
                    let message = match message {
                        Some(message) => message,
                        None => {
                            if current.is_none() {
                                current = ready(group::create_distribution_message(
                                    stores, own, channel_id,
                                ))
                                .map(Zeroizing::new)
                                .ok();
                            }
                            match &current {
                                Some(message) => message.clone(),
                                None => continue,
                            }
                        }
                    };
                    match ready(session::encrypt_message(stores, id, &message)) {
                        Ok((ciphertext, message_type)) => {
                            bytes += ciphertext.len() + 8;
                            keys.push((id, message_type, ciphertext));
                        }
                        Err(e) => {
                            // A record that will not do: they open a new one, whose hello
                            // brings back what is owed them
                            tracing::info!(id, channel_id, "could not wrap a key: {e}");
                            if stores.session.take(id).is_some() {
                                self.live.moved.remove(&id);
                            }
                            for what in &whats {
                                self.live.opens.push_back((channel_id, id, *what));
                            }
                            break;
                        }
                    }
                }
            }
            if !keys.is_empty() {
                return Some(ClientMessage::DistributeSenderKeys { channel_id, keys });
            }
        }
        None
    }

    fn next_opens(&mut self, now: u64, in_call: bool) -> Option<ClientMessage> {
        if self.live.opens.is_empty() {
            return None;
        }
        let answered = self.live.awaiting.len() * 2 <= self.live.open_frame;
        if !answered && now.saturating_sub(self.live.opens_sent_at) < OPEN_WAIT_MS {
            return None;
        }
        let most = if in_call {
            OPENS_A_FRAME_IN_CALL
        } else {
            OPENS_A_FRAME
        };
        while let Some(&(channel_id, ..)) = self.live.opens.front() {
            let mut targets = Vec::new();
            // Once a frame each, whatever for: the one hello it brings answers them all, and
            // each time the relay hands out a one-time key of ours
            let mut asked = HashSet::new();
            while let Some(&(channel, id, what)) = self.live.opens.front() {
                if channel != channel_id || targets.len() >= most {
                    break;
                }
                self.live.opens.pop_front();
                let owed = self
                    .live
                    .writing
                    .get(&channel)
                    .is_some_and(|w| w.answers(id, what, now));
                if owed && asked.insert(id) {
                    targets.push(id);
                }
            }
            if !targets.is_empty() {
                self.live.awaiting = asked;
                self.live.open_frame = targets.len();
                self.live.opens_sent_at = now;
                return Some(ClientMessage::OpenSessions {
                    channel_id,
                    targets,
                });
            }
        }
        None
    }

    /// Ask for a channel's recent chat, sealed. Of `targets`, a few at random, which go one
    /// a second. Who they are, for the pane to say.
    pub fn live_ask_history(&mut self, channel_id: u32, targets: &[u32], now: u64) -> Vec<u32> {
        let picked: Vec<u32> = pick_history_sources(targets).into_iter().collect();
        for target in &picked {
            self.live.asks.push_back((*target, channel_id, now));
        }
        picked
    }

    fn next_ask(&mut self, stores: &mut SignalStores, now: u64) -> Option<ClientMessage> {
        if now.saturating_sub(self.live.last_ask) < ASK_EVERY_MS {
            return None;
        }
        let mut waiting = VecDeque::with_capacity(self.live.asks.len());
        let mut frame = None;
        while let Some((target, channel_id, since)) = self.live.asks.pop_front() {
            if frame.is_some() {
                waiting.push_back((target, channel_id, since));
                continue;
            }
            if now.saturating_sub(since) >= ASK_LIFE_MS {
                self.live.bundle_asked.remove(&target);
                continue;
            }
            // Only a session both ends hold: an answer sealed in a stale one is lost for good
            if !stores.session.has(target) || self.live.moved.contains_key(&target) {
                waiting.push_back((target, channel_id, since));
                if self.live.bundle_asked.insert(target) {
                    frame = Some(ClientMessage::RequestPreKeyBundle {
                        target_user_id: target,
                    });
                }
                continue;
            }
            match ready(session::encrypt_message(
                stores,
                target,
                &crate::envelope::sealed_ask(channel_id),
            )) {
                Ok((ciphertext, message_type)) => {
                    self.live.last_ask = now;
                    self.live.bundle_asked.remove(&target);
                    self.live.asked.insert((channel_id, target), now);
                    let sent = self.live.sealed_out.entry(target).or_insert((0, now));
                    *sent = (sent.0 + 1, now);
                    frame = Some(ClientMessage::SendEncryptedDirectMessage {
                        target_user_id: target,
                        ciphertext,
                        message_type,
                    });
                }
                Err(e) => tracing::info!(target, "could not seal an ask: {e}"),
            }
        }
        self.live.asks = waiting;
        frame
    }

    /// A bundle came: whether the live path has something to send over a session with them.
    /// One opened for nothing is the writer's first message waiting to be sent on keys of
    /// theirs that retire within the hour, and on those no message starts. The host adds what
    /// it has queued for them; everyone else has a session opened when there is something to say.
    pub fn live_bundle_wanted(&self, user_id: u32, own_room: u32, now: u64) -> bool {
        (own_room != 0 && self.is_member(own_room, user_id))
            || self.live.asks.iter().any(|(target, _, since)| {
                *target == user_id && now.saturating_sub(*since) < ASK_LIFE_MS
            })
    }

    /// The connection ends: how many posts waited in each channel behind a check, a person's
    /// answer or the pins, showing as sent. They go with it, and the host says so.
    pub fn live_end(&mut self) -> Vec<(u32, usize)> {
        let mut lost: HashMap<u32, usize> = HashMap::new();
        for (channel_id, w) in &mut self.live.writing {
            if !w.waiting.is_empty() {
                *lost.entry(*channel_id).or_default() += w.waiting.len();
                w.waiting.clear();
            }
            w.asking = None;
        }
        for (channel_id, ..) in self.live.pin_posts.drain(..) {
            *lost.entry(channel_id).or_default() += 1;
        }
        let mut lost: Vec<(u32, usize)> = lost.into_iter().collect();
        lost.sort_unstable();
        lost
    }

    /// The relay has no bundle for them: what we meant to ask them goes, without a word.
    pub fn live_no_bundle(&mut self, user_id: u32) {
        self.live.bundle_asked.remove(&user_id);
        self.live.asks.retain(|(target, _, _)| *target != user_id);
    }

    /// An answer to an ask, sealed in the session the ask came through.
    pub fn live_seal_answer(
        &mut self,
        stores: &mut SignalStores,
        channel_id: u32,
        target: u32,
        messages: &Value,
        now: u64,
    ) -> anyhow::Result<ClientMessage> {
        anyhow::ensure!(!self.live.pins_wait, "the pins are not in yet");
        let payload = crate::envelope::sealed_answer(channel_id, messages);
        anyhow::ensure!(
            payload.len() <= voipc_protocol::codec::MAX_RELAY_CIPHERTEXT,
            "history payload too large"
        );
        let (ciphertext, message_type) = ready(session::encrypt_message(stores, target, &payload))?;
        let sent = self.live.sealed_out.entry(target).or_insert((0, now));
        *sent = (sent.0 + 1, now);
        Ok(ClientMessage::SendEncryptedDirectMessage {
            target_user_id: target,
            ciphertext,
            message_type,
        })
    }

    /// Whether an answer from `from` is one we asked for, which it uses up. Anyone else's
    /// second-hand rows are an injection, which `members` on a live path cannot stop.
    pub fn live_answer_wanted(&mut self, channel_id: u32, from: u32, now: u64) -> bool {
        self.live
            .asked
            .remove(&(channel_id, from))
            .is_some_and(|at| now.saturating_sub(at) < ASK_LIFE_MS)
    }

    /// A plain ask went for this channel (the new-member wait refuses a sealed one).
    pub fn live_note_asked(&mut self, channel_id: u32, from: u32, now: u64) {
        self.live.asked.insert((channel_id, from), now);
    }

    /// Whether the relay's "not delivered" is about a hand-off, which nobody is to see.
    pub fn live_undelivered_was_sealed(&mut self, target: u32, now: u64) -> bool {
        let Some((count, at)) = self.live.sealed_out.get_mut(&target) else {
            return false;
        };
        if now.saturating_sub(*at) >= SEALED_UNDELIVERED_MS || *count == 0 {
            return false;
        }
        *count -= 1;
        true
    }
}

/// The frames a host holds while the pages of pins are out: each opens a pairwise message or
/// starts a session, and what comes of it goes by a pin not read yet. A key taken in now is
/// warned of only later, so a person would read or answer a swapped key with no warning. Held,
/// each is opened and checked when the pins are in, and a warning still comes first.
pub fn waits_for_pins(msg: &ServerMessage) -> bool {
    matches!(
        msg,
        ServerMessage::PreKeyBundle { .. }
            | ServerMessage::EncryptedDirectChatMessage { .. }
            | ServerMessage::PokeReceived { .. }
            | ServerMessage::ChannelHistoryRequested { .. }
            | ServerMessage::ChannelHistoryReceived { .. }
            | ServerMessage::SenderKeyReceived { .. }
            | ServerMessage::MediaKeyReceived { .. }
    )
}

fn post_frame(
    stores: &mut SignalStores,
    channel_id: u32,
    payload: &[u8],
) -> Result<ClientMessage, String> {
    let own = stores.own_user_id;
    let ciphertext = ready(group::encrypt_group_message(
        stores, own, channel_id, payload,
    ))
    .map_err(|e| format!("group encryption: {e}"))?;
    Ok(ClientMessage::SendEncryptedChannelMessage {
        channel_id,
        ciphertext,
    })
}

/// Posts that will not go: they showed as sent, so it is said.
fn drop_waiting(w: &mut Writing, channel_id: u32, out: &mut LiveOut) {
    let expired = w.waiting.len();
    w.waiting.clear();
    if expired > 0 {
        out.emit.push((
            "channel-undelivered",
            json!({ "channel_id": channel_id, "expired": expired }),
        ));
    }
}

fn warn_of(out: &mut LiveOut, kind: &str, channel_id: u32) {
    out.emit.push((
        "key-warning",
        json!({ "kind": kind, "channel_id": channel_id }),
    ));
}

/// Someone wrote here and we will not read it: all a row can honestly show.
fn ring(out: &mut LiveOut, channel_id: u32, from: u32, timestamp: u64) {
    out.emit.push((
        "channel-ring",
        json!({ "channel_id": channel_id, "from_user_id": from, "timestamp": timestamp }),
    ));
}

/// A post as the front end takes it, with what it would otherwise read off a roster.
fn post_event(channel_id: u32, from: u32, post: &HeldPost, plain: &[u8]) -> Value {
    let msg = crate::envelope::open_envelope(plain);
    json!({
        "channel_id": channel_id,
        "user_id": from,
        "username": post.username,
        "account": post.account,
        "is_admin": post.is_admin,
        "is_moderator": post.is_moderator,
        "content": msg.text,
        "timestamp": post.timestamp,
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

/// How long a session with an account stays in memory, from when it was made.
const KEPT_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// How many, least recently used out.
const KEPT_MAX: usize = 5000;

/// One kept session: its record, when the session was made, when it was last in use.
struct KeptSession {
    record: Zeroizing<Vec<u8>>,
    born: u64,
    used: u64,
}

/// Sessions with accounts, kept in memory across a reconnect, by peer account alone: user
/// ids change, the identity keys a session's MAC binds do not. Both apps up, and a writer's
/// return costs 176 B a reader, not a new session. A reader that restarted fails the
/// wrap, and heals by one reset. Never on disk, wiped at sign-out, none for a guest.
///
/// What was read goes with them (stores.rs, "What was read"): a wrap a relay made within a
/// round and held back opens by a kept session for as long as that lives, a week, and with
/// it a chain read before, installed afresh; what this connection read refuses its posts on
/// the next one too. Both apps move this whole, as they move the sessions.
#[derive(Default)]
pub struct KeptSessions {
    rows: HashMap<[u8; 16], KeptSession>,
    reads: crate::stores::Reads,
}

impl KeptSessions {
    fn put(&mut self, account: [u8; 16], record: &[u8], born: u64, now: u64) {
        self.rows.insert(
            account,
            KeptSession {
                record: Zeroizing::new(record.to_vec()),
                born,
                used: now,
            },
        );
    }

    fn holds(&self, account: &[u8; 16], now: u64) -> bool {
        self.rows
            .get(account)
            .is_some_and(|row| now.saturating_sub(row.born) < KEPT_MS)
    }

    /// The record, out of here, and when its session was made. None past its week.
    fn take(&mut self, account: &[u8; 16], now: u64) -> Option<(Vec<u8>, u64)> {
        let row = self.rows.remove(account)?;
        (now.saturating_sub(row.born) < KEPT_MS).then(|| (row.record.to_vec(), row.born))
    }

    fn trim(&mut self, now: u64) {
        self.rows
            .retain(|_, row| now.saturating_sub(row.born) < KEPT_MS);
        if self.rows.len() > KEPT_MAX {
            let mut by_use: Vec<([u8; 16], u64)> =
                self.rows.iter().map(|(a, row)| (*a, row.used)).collect();
            by_use.sort_unstable_by_key(|(_, used)| *used);
            for (account, _) in &by_use[..by_use.len() - KEPT_MAX] {
                self.rows.remove(account);
            }
        }
    }

    /// Sessions kept, what was read aside.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// No session kept, what was read aside.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

#[cfg(test)]
mod tests;
