//! A channel's keys on a relay at protocol 21, as `AccountSync` runs them. `crate::log` makes
//! and opens the rows, and the relay's `chain_put` says what it holds a writer to. Direct
//! conversations, and channels on an older relay, stay on epochs.
//!
//! The rules that carry the security, as a writer:
//!
//! - A key reaches a person only by a row this device made after naming them, or by a seal to
//!   a list it has read, checked against its own row's digest, and named. No list, no seal.
//! - A bucket never grows: someone gone means a new version with fewer people, someone new
//!   means a new bucket with no way down.
//! - Index 0 of a chain with a back-link goes only to who is proven to have held the start of
//!   the chain it names: their seal or row there opens to the start this device holds. Never
//!   the relay's word, and anything it left out fails to not index 0.
//! - Told someone is gone, this device ends the chain at its next post whatever the relay says.
//! - A member it cannot reach, with no log key or none it can trust, gets a blank row: random
//!   bytes that give them nothing and name nobody. So one person stops nobody's posts, and
//!   they read none of them until a real key means a real row.
//! - A sharer's answer counts when its last frame is stored. Until then the joiner still waits
//!   on us, and a lost answer is answered again at the next `LogIndex`.
//!
//! And as a reader: a row opens only as a static wrap, by length and label, and only once
//! an entry on that chain needs it, with the writer's log key in hand first.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use voipc_protocol::gk::{GkChainKey, CHAIN_KEYS_MAX};
use voipc_protocol::messages::{
    AccountRequest, BucketIn, ChainAsk, ChainKeys, ChainRow, ChainSeal, ClientMessage, LogEntry,
    OwnBucket, OwnChain, WrapIn,
};
use zeroize::Zeroizing;

use super::{ask, AccountSync, Event, Fetch, Outgoing, LOST_AFTER_TICKS, MAX_REKEYS};
use crate::group_key::{chain_seal, open_chain_seal, Epoch, Group, GroupKind, MemberId};
use crate::group_state::GkEpoch;
use crate::log::{
    blank_pq_row, blank_row, bucket_id, chain_epoch, epoch_key, epoch_parts, open_chain_entry,
    seal_chain_entry, self_open_state, self_wrap_state, Bucket, Chain, ListedSeat, LogError,
    StaticKey, MAX_CHAIN, PQ_ROW_BYTES,
};

mod gk;
mod reader;
mod seating;
mod writer;

type Id = [u8; 16];
type Key = Zeroizing<[u8; 32]>;

/// Seats a bucket is made up to.
const BUCKET_SEATS: usize = 62;
/// A bucket under this many seats is a small one, and this many small ones merge into one.
const SMALL_SEATS: usize = 16;
const SMALL_BUCKETS: usize = 16;
/// The newest index a chain takes: past it a writer starts a new chain (the relay's own bound).
const MAX_TOP: u32 = 128;
/// What one `ChainRekey` names at most. At these a writer goes by other means.
const MAX_MISSING: usize = 256;
const MAX_ARRIVALS: usize = 2048;
const MAX_GONE: usize = 1024;
/// New buckets in one `ChainPut` while the writer has a live one, lists and chain asks in one
/// ask, channels in one `LogJoinMany` (the relay's own bounds).
const MAX_NEW_BUCKETS: usize = 3;
const MAX_LISTS: usize = 32;
const MAX_CHAIN_ASKS: usize = 64;
const MAX_JOIN_MANY: usize = 512;
/// What one `ChainPut` carries, under the 64 KiB frame.
const FRAME_BYTES: usize = 56 * 1024;
/// Rows in one such frame, at 78 B a row, and wraps of a version before chains, at 110 B.
const ROWS_PER_FRAME: usize = FRAME_BYTES / 80;
/// And rows on a gk chain, each a hybrid one (`PQ_ROW_BYTES`, and at most 32 B around it).
const PQ_ROWS_PER_FRAME: usize = FRAME_BYTES / (PQ_ROW_BYTES + 32);
pub(super) const WRAPS_PER_FRAME: usize = FRAME_BYTES / 112;
/// Readers a writer takes the relay's word for: where the pins stop anyway. Paged, the ids
/// would otherwise let a relay name a million people for a writer to upload a row to.
const MOST_READERS: usize = 32_000;
/// Hops a reader walks down a writer's run of links past what one answer holds.
const MAX_WALK: u32 = 4096;
/// `behind`s in a row before giving up on what waits. Each is a read back and another frame.
const MAX_BEHINDS: u32 = 3;
/// gk chains (part 4, open choice 12) are numbered past every 0010 chain, from here, and
/// packed `chain << 1 | index`: a chain number above `MAX_CHAIN` is a gk chain's wherever a
/// chain is named, and a gk chain's epochs lie above every 0010 epoch of its writer.
const GK_CHAIN_MIN: u32 = MAX_CHAIN + 1;
/// A gk chain takes posts for an hour at most, and only in its epoch.
const GK_CHAIN_SECS: u64 = 60 * 60;
/// `tick`s the host gets to answer a past epoch, and the times it is asked.
const GK_PAST_TICKS: u32 = 5;
const GK_PAST_TRIES: u32 = 3;

fn is_gk(chain: u32) -> bool {
    chain >= GK_CHAIN_MIN
}

/// The wire's epoch of `chain` at `index`: a gk chain's (index 0 or 1) or a 0010 one's.
pub(super) fn chain_at(chain: u32, index: u32) -> Option<u32> {
    if !is_gk(chain) {
        return chain_epoch(chain, index);
    }
    (index <= 1 && chain < 1 << 31).then_some(chain << 1 | index)
}

/// `(chain, index)` of an epoch on a gk chain, if it can be one.
fn gk_parts(epoch: u32) -> Option<(u32, u32)> {
    let chain = epoch >> 1;
    is_gk(chain).then_some((chain, epoch & 1))
}

/// The 0010 chain whose epochs a gk chain's lie among. A writer's gk chains and 0010 chains
/// never share one (`make_gk_chain` numbers past its 0010 chains, and a 0010 chain made
/// after gk ones past them), so once one gk chain asked for there is none, every entry there
/// is that 0010 chain's.
fn gk_range(chain: u32) -> u32 {
    chain >> 11
}

/// Index 1 of a gk chain with a back-link, from its start: one way, so the seal (index 1)
/// opens no link, while whoever a sharer gave the start reads the chain's entries too. A gk
/// chain stores no step, so this is the only way from 0 to 1.
fn gk_index1(conv: &str, owner: &Id, chain: u32, start: &[u8; 32]) -> Key {
    let info = format!(
        "voipc-chain/v1/gk-index1|{conv}|{}|{chain}",
        voipc_protocol::conv::hex(owner)
    );
    let mut k = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<sha2::Sha256>::new(None, start)
        .expand(info.as_bytes(), &mut *k)
        .expect("32 bytes is a valid HKDF length");
    k
}

/// A row nobody opens goes at `top`, or at 0 on a gk chain, where the relay takes no other.
fn blank_at(chain: u32, top: u32) -> u32 {
    if is_gk(chain) {
        0
    } else {
        top
    }
}

/// A row nobody opens, of the shape `chain`'s rows have: a hybrid one on a gk chain.
fn blank_for(chain: u32) -> Vec<u8> {
    if is_gk(chain) {
        blank_pq_row()
    } else {
        blank_row()
    }
}

/// Where our newest chain in a channel stands.
struct Standing {
    chain: u32,
    index: u32,
    state: Key,
    start: Key,
}

/// Our gk chain in a channel (part 4): its one `EpochChainStart`, sealed under the key of
/// the epoch it lives in.
struct GkStanding {
    chain: u32,
    index: u32,
    state: Key,
    gen: Id,
    epoch: u32,
    /// When it was made (unix seconds).
    made: u64,
}

/// A bucket the newest chain is sealed to, as our own row opened it.
struct LiveBucket {
    version: u32,
    key: Key,
    digest: [u8; 32],
    /// The relay's count until the list is read, which only chooses what to read.
    seats: usize,
    list: Option<Vec<ListedSeat>>,
}

/// Proven holders of the start of the chain a new one links to.
#[derive(Default)]
struct Proof {
    buckets: BTreeSet<u64>,
    people: BTreeSet<Id>,
}

/// What the next frames are to do.
#[derive(Default)]
struct Want {
    new_chain: bool,
    /// People to give a seat. `None`: find out, from all the ids less all the lists, and
    /// whoever is on a list and not among the ids has gone.
    arrivals: Option<BTreeSet<Id>>,
    ids: BTreeSet<Id>,
    ids_after: Option<Id>,
    ids_done: bool,
    /// Whoever the relay says is gone, and from which bucket.
    gone: BTreeSet<(Id, u64)>,
    proof: Proof,
    proof_after: Option<Id>,
    proof_done: bool,
}

/// `ChainRekey`s not acted on yet: posts under one key come back one by one.
#[derive(Default)]
struct Rekey {
    new_chain: bool,
    missing: BTreeSet<Id>,
    gone: BTreeSet<(Id, u64)>,
}

/// What the frames going out come to, once the last is stored.
enum Done {
    Chain {
        standing: Standing,
        live: BTreeMap<u64, LiveBucket>,
        info: OwnChain,
    },
    Step {
        index: u32,
        state: Key,
    },
    Rows {
        joiners: Vec<Id>,
    },
    Gk {
        standing: GkStanding,
        start: Key,
        info: OwnChain,
    },
}

/// One writer's business in one channel, read back from the relay as far as a post needs.
#[derive(Default)]
pub(super) struct Writer {
    chains_read: bool,
    all_chains: bool,
    chains: BTreeMap<u32, OwnChain>,
    newest: Option<u32>,
    standing_read: bool,
    steps_asked: bool,
    now: Option<Standing>,
    buckets_read: bool,
    buckets_after: Option<u64>,
    live: BTreeMap<u64, LiveBucket>,
    /// A bucket the newest chain is sealed to that we could not open or read: its people
    /// are found from the ids.
    lost: bool,
    want: Option<Want>,
    /// The one ask out: its request's name.
    out: Option<&'static str>,
    idle: u32,
    /// The frame at the front is the one out, or the next to go.
    frames: VecDeque<AccountRequest>,
    done: Option<Done>,
    rekey: Option<Rekey>,
    /// Told someone is gone (`MemberGone`): a new chain at the next post.
    ended: bool,
    gone_seen: BTreeSet<Id>,
    last_missing: BTreeSet<Id>,
    /// `ChainStored { behind }` in a row.
    behinds: u32,
    /// Our gk chain, once stored.
    gk: Option<GkStanding>,
}

impl WrapsAsked {
    pub(super) fn is_writer(&self) -> bool {
        self.writer
    }
}

impl Writer {
    /// The one ask of this writer out, by its request's name.
    pub(super) fn out(&self) -> Option<&'static str> {
        self.out
    }

    /// A post may go on `now`.
    fn ready(&self) -> bool {
        self.chains_read
            && self.standing_read
            && self.now.is_some()
            && !self.ended
            && self.want.is_none()
            && self.out.is_none()
            && self.frames.is_empty()
            && self.rekey.is_none()
    }

    /// What we took for true may not be: all of it again. What is wanted stays.
    fn read_again(&mut self) {
        self.chains_read = false;
        self.all_chains = false;
        self.chains.clear();
        self.newest = None;
        self.standing_read = false;
        self.steps_asked = false;
        self.now = None;
        self.buckets_read = false;
        self.buckets_after = None;
        self.live.clear();
        self.lost = false;
        self.out = None;
        self.idle = 0;
        self.frames.clear();
        self.done = None;
        self.gk = None;
        if let Some(want) = &mut self.want {
            want.proof = Proof::default();
            want.proof_after = None;
            want.proof_done = false;
        }
    }

    /// The highest chain number known; with `gk` false of 0010 chains only.
    fn highest(&self, gk: bool) -> Option<u32> {
        let keep = |c: &u32| gk || !is_gk(*c);
        self.chains
            .keys()
            .copied()
            .rfind(keep)
            .max(self.newest.filter(keep))
            .max(self.now.as_ref().map(|n| n.chain))
    }

    /// Which seats of a bucket are to go, on what is known before any key has come.
    fn leaving_said(&self, want: &Want, id: u64, seat: &ListedSeat) -> bool {
        want.gone.contains(&(seat.account, id))
            || self.gone_seen.contains(&seat.account)
            || (want.ids_done && !want.ids.contains(&seat.account))
    }

    /// How many seats a bucket comes to once who is gone has gone.
    fn seats_after(&self, want: &Want, id: u64, b: &LiveBucket) -> usize {
        match &b.list {
            Some(list) => list
                .iter()
                .filter(|s| !self.leaving_said(want, id, s))
                .count(),
            None => b.seats,
        }
    }

    /// The buckets to merge at the next chain: every small one once there are enough, and a
    /// re-pack of the smallest others up to a bucket's size once there are too many for the
    /// seats. Without the re-pack buckets only ever shrink, and a chain seals to more and
    /// more of them: 88 at a year where 32 were made.
    fn merges(&self, want: &Want) -> (BTreeSet<u64>, BTreeSet<u64>) {
        let sizes: Vec<(u64, usize)> = self
            .live
            .iter()
            .map(|(id, b)| (*id, self.seats_after(want, *id, b)))
            .filter(|(_, n)| *n > 0)
            .collect();
        let arrivals = want.arrivals.as_ref().map_or(0, BTreeSet::len);
        let small: BTreeSet<u64> = sizes
            .iter()
            .filter(|(_, n)| *n < SMALL_SEATS)
            .map(|(id, _)| *id)
            .collect();
        let new_small = usize::from(arrivals > 0 && arrivals < SMALL_SEATS);
        let small = if small.len() + new_small >= SMALL_BUCKETS {
            small
        } else {
            BTreeSet::new()
        };
        let seats: usize = sizes.iter().map(|(_, n)| n).sum::<usize>() + arrivals;
        let small_seats: usize = sizes
            .iter()
            .filter(|(id, _)| small.contains(id))
            .map(|(_, n)| n)
            .sum::<usize>();
        let buckets = sizes.len() - small.len()
            + (if small.is_empty() {
                arrivals
            } else {
                small_seats + arrivals
            })
            .div_ceil(BUCKET_SEATS);
        let mut repack = BTreeSet::new();
        // B > 1.5 x S/m + 16, in whole numbers
        if 2 * buckets * BUCKET_SEATS > 3 * seats + 32 * BUCKET_SEATS {
            let mut others: Vec<(u64, usize)> = sizes
                .iter()
                .filter(|(id, _)| !small.contains(id))
                .copied()
                .collect();
            others.sort_unstable_by_key(|(_, n)| *n);
            let mut sum = 0;
            for (id, n) in others {
                if sum + n > BUCKET_SEATS {
                    break;
                }
                sum += n;
                repack.insert(id);
            }
            if repack.len() < 2 {
                repack.clear();
            }
        }
        (small, repack)
    }
}

/// What this device holds of one writer's chain in one channel.
#[derive(Default)]
struct Held {
    /// Rows as they came: opened when an entry first needs them.
    rows: Vec<ChainKeys>,
    states: BTreeMap<u32, Key>,
    steps: BTreeMap<u32, Vec<u8>>,
    link: Option<(u32, Vec<u8>)>,
    /// Asks answered, for one more when an entry's chain was minted during a read, and the
    /// highest index an entry had when asking: a later step can only show under a later ask.
    asked: u8,
    asked_to: u32,
}

/// What this device holds of a channel's chains, from all its writers.
#[derive(Default)]
pub(super) struct Holds {
    chains: HashMap<(Id, u32), Held>,
    /// `(owner, older)`: the chain whose link opens that one.
    above: HashMap<(Id, u32), u32>,
    /// Bucket keys opened, at `(owner, bucket, version)`.
    bucket_keys: HashMap<(Id, u64, u32), Key>,
    /// `(owner, asked)`: a run of links too long for one answer goes on at this chain, after
    /// this many hops.
    walks: HashMap<(Id, u32), (u32, u32)>,
    /// gk chains' seals by `(owner, chain)`; and `(owner, 0010 chain)` where a chain asked
    /// for was none (`gk_range`): every entry there is the 0010 chain's.
    gk: HashMap<(Id, u32), GkChainKey>,
    not_gk: HashSet<(Id, u32)>,
}

/// What reading gk chains waits on (part 4): the seals asked of the relay, and the past
/// epochs whose keys the host asks `GroupKeying` for.
#[derive(Default)]
pub(super) struct GkReads {
    /// Each `EpochChainKeys` not answered yet, in order, with what it named.
    asked: VecDeque<(String, Vec<(Id, u32)>)>,
    /// `(group, gen, epoch)` for the host (`take_gk_past`).
    new: Vec<(String, Id, u32)>,
    /// Handed to the host and not answered: ticks since, and times asked.
    waiting: HashMap<(String, Id, u32), (u32, u32)>,
    /// In, and answered with nothing.
    have: HashMap<(String, Id, u32), GkEpoch>,
    none: HashSet<(String, Id, u32)>,
}

impl GkReads {
    /// Past epochs asked of the relay or of the host and not answered yet.
    pub(super) fn busy(&self) -> bool {
        !self.asked.is_empty() || !self.new.is_empty() || !self.waiting.is_empty()
    }

    /// The seals asked for count as lost: the reads they were for go again.
    pub(super) fn lost(&mut self) {
        self.asked.clear();
    }
}

/// Where an entry stands that may be on a gk chain.
enum GkPlace {
    /// Its chain's seal is to be asked for.
    Ask(u32),
    /// The past epoch its seal is under is asked of the host.
    Wait,
    /// Read at `(chain, index)`: by the seal's state, or by a sharer's rows.
    At(u32, u32),
}

/// What opening an entry still takes.
enum Need {
    Have,
    Ask(ChainAsk),
    /// Nothing there will open it.
    No,
}

/// One `WrapsPage` not answered yet.
pub(super) struct WrapsAsked {
    conv: String,
    /// `(ask, the chain the entry is on, its index)`
    asks: Vec<(ChainAsk, u32, u32)>,
    /// The writer reading itself back, not a read.
    writer: bool,
}

/// A frame of an answer to joiners, on a finished chain. `last`: it ends their wait.
fn rows_frame(conv: &str, epoch: u32, wraps: Vec<ChainRow>, last: bool) -> AccountRequest {
    AccountRequest::ChainPut {
        conv: conv.to_string(),
        epoch,
        self_wrap: None,
        step: None,
        link: None,
        wraps,
        buckets: Vec::new(),
        seals: Vec::new(),
        last,
    }
}

/// What a writer's frame is asked and answered as.
fn frame_name(frame: &AccountRequest) -> &'static str {
    match frame {
        AccountRequest::EpochPut { .. } => "EpochPut",
        AccountRequest::EpochChainStart { .. } => "EpochChainStart",
        _ => "ChainPut",
    }
}

/// Entries that will not open, for the quiet line at the end of the read.
fn add_unopened(map: &mut HashMap<String, u32>, conv: &str, n: u32) {
    if n > 0 {
        *map.entry(conv.to_string()).or_default() += n;
    }
}

impl AccountSync {
    pub(super) fn on_chains(&self, conv: &str) -> bool {
        self.chains && conv.starts_with("c:")
    }

    /// Our secret with `who`, once per connection, if their log key is in.
    fn static_key(&mut self, who: &Id) -> Option<Arc<StaticKey>> {
        let logkey = self.peers.get(who).map(|p| p.logkey.clone())?;
        if let Some((known, key)) = self.statics.get(who) {
            if *known == logkey {
                return Some(key.clone());
            }
        }
        let key = Arc::new(StaticKey::new(&self.logkey, &logkey)?);
        self.statics.insert(*who, (logkey, key.clone()));
        Some(key)
    }

    /// The start of our own `chain` out of its self-wrap: a gk chain's under the kept key
    /// (`log::KeptKeys`), a 0010 one's under the log key. The log key's private half is a
    /// function of its public one, which the relay holds, to whoever breaks X25519.
    fn own_start(&self, conv: &str, chain: u32, row: &[u8]) -> Option<Key> {
        let epoch = chain_at(chain, 0)?;
        if is_gk(chain) {
            self.kept_keys()?
                .open_state(row, conv, &self.me, epoch)
                .ok()
        } else {
            self_open_state(&self.logkey, row, conv, &self.me, epoch).ok()
        }
    }

    fn own_ask(
        &mut self,
        conv: &str,
        w: &mut Writer,
        what: &'static str,
        request: AccountRequest,
    ) -> ClientMessage {
        self.writer_asks.push_back((what, conv.to_string()));
        w.out = Some(what);
        w.idle = 0;
        ask(request)
    }

    /// A writer's ask got its answer.
    fn own_answered(&mut self, conv: &str, what: &str, w: &mut Writer) {
        if let Some(at) = self
            .writer_asks
            .iter()
            .position(|(asked, c)| *asked == what && c == conv)
        {
            self.writer_asks.remove(at);
        }
        if w.out == Some(what) {
            w.out = None;
        }
        w.idle = 0;
    }
}

/// Whether our gk chain takes a post under `ep` now.
fn gk_takes(w: &Writer, ep: &GkEpoch, now: u64) -> bool {
    w.gk.as_ref().is_some_and(|s| {
        (s.gen, s.epoch) == (ep.gen, ep.epoch) && now < s.made.saturating_add(GK_CHAIN_SECS)
    })
}
