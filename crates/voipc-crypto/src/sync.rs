//! Everything a signed-in account keeps up with after its sign-in, as a state
//! machine without I/O that the desktop client and the browser both drive:
//! the vault items it writes back (pinned identities, preferences, the log
//! key, who it blocked), and the stored-message log (`log`) — publishing its log key, sealing
//! what it sends, and fetching and opening what was kept for it.
//!
//! A log is a conversation: a direct one (`d:`, its two parties) or a
//! channel's (`c:`, the accounts that asked to keep it). Each writer seals
//! under its own epoch key, wrapped to every member. Who joins a channel's log
//! waits for each writer's answer: their older keys too when that writer
//! shares history with joiners, or only a new key when not. Who leaves makes
//! every writer start a new key (the relay refuses entries under a key that
//! still reaches them).
//!
//! On a relay at protocol 21 a channel's log goes on chains and buckets instead:
//! the `chains` module below. Direct conversations stay as above everywhere. And
//! there the pins go in pages outside the sign-in frame: the `pins` module.
//!
//! The host feeds every `AccountReply` to `on_reply` and sends whatever comes
//! back; stored messages come out as `Event::Message` / `Event::ChannelMessage`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use libsignal_protocol::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use voipc_protocol::conv::{dm_conv, dm_parties};
use voipc_protocol::messages::{
    AccountReply, AccountRequest, ClientMessage, KeptKemInfo, LogEntry, LogKeyInfo, WrapIn,
};
use voipc_protocol::types::VaultBlob;
use zeroize::Zeroizing;

use crate::account::{Item, PinCheck, Pins, SignedIn, Vault, VaultError, ITEM_PINS};
use crate::group_key::timers::OLD_KEYS_SECS;
use crate::group_key::{Floor, NamesFloor, PinThen, SeatKeys, Seen, ITEM_SEAT_KEM};
use crate::group_state::seat_keys;
use crate::group_state::{GkEpoch, GkPins, Reseal, VaultFloor};
use crate::log::{
    endorsed, epoch_key, kem_endorsed, open_entry, seal_entry, self_unwrap, self_wrap, unwrap,
    wrap, KemKey, KeptKeys, LogKey, StaticKey, KEM_PUBLIC_BYTES,
};

mod chains;
mod gk;
mod gk_floors;
mod log_refused;
mod peers;
mod pins;
mod reading;
mod receive;
mod send;
mod vault;

pub use gk_floors::{
    higher as higher_floor, higher_counter, Counter, FloorPair, GkIndex, KeptGkFloors, Pending,
    COUNTER_PAGES, FLOOR_PAGES, ITEM_GK_FLOORS,
};
pub use pins::KeptPins;

pub const ITEM_LOGKEY: &str = "item.logkey";
/// The account's kept keys (`log::KeptKeys`): what keeps a gk chain's start post-quantum.
pub const ITEM_KEPT: &str = "item.kept";
pub const ITEM_PREFS: &str = "item.prefs";
pub const ITEM_BLOCKS: &str = "item.blocks";

/// The most people one account's blocked list holds.
pub const BLOCKS_MAX: usize = 200;
/// The characters kept of a blocked person's name: only a label, and a relay's to choose.
const BLOCK_NAME_MAX: usize = 64;
/// What the blocked list's payload is padded to a multiple of: the relay sees
/// an item's size, and must not read how many people are on it from that.
const BLOCKS_BUCKET: usize = 1024;

/// Most accounts one `LogKeys` asks about (the relay's own bound).
const KEYS_PER_ASK: usize = 64;
/// Rekeys in a row for one log before giving up on what waits for it.
const MAX_REKEYS: u32 = 2;
/// A first read starts this many entries back (`LogFetch`): what a client holds
/// of a conversation (`MAX_MESSAGES` in chat-rules.ts). A browser reads its
/// conversations back after every reload.
const READ_BACK: i64 = 500;
/// `AccountSync::tick`s without an answer before a read counts as lost.
const LOST_AFTER_TICKS: u32 = 3;
/// Ticks of about two seconds a sign-in past the old seat keys' 7 days waits for its
/// re-seal to end before they go anyway (5 min).
const OLD_WAIT_TICKS: u32 = 150;
/// Posts `send_channel_gk` remembers as kept: more than a writer sends in the minute a
/// resend reaches back (`HOLD_MS`).
const GK_FILED_MOST: usize = 1024;
/// And before what went out to be kept counts as lost, at about 30 s. Sent again it would
/// be kept twice if only the answer was lost, so this waits longer than a read does.
const APPEND_LOST_AFTER_TICKS: u32 = 15;
/// Joiners waiting for our answer, across every log, at most; and those seen before that set
/// starts over, which only says whether one is new.
const MOST_PENDING: usize = 65_536;

/// How the relay says its budget ran out for now (`accounts.rs`).
const SLOW_DOWN: &str = "slow down";
/// How the relay refuses a gk chain start under an epoch it no longer starts one under: the
/// head, or the one before for `HOLD_MS` after the head opened (accounts/log.rs).
const GK_GONE: &str = "epoch's key is gone here";
/// A copy whose gk chain start was refused so waits this long to be filed again under a newer
/// head (`group_state::Copies` offers it at its next tick), else it is told lost.
const GK_GONE_WAIT_MS: u64 = crate::group_key::timers::HOLD_MS;
/// The protocol from which a relay may keep channel entries on gk chains (part 4): read by
/// their seals, whether the relay's group key is on or off now.
const GROUP_KEY_SINCE: u32 = 26;

/// What the person chose about their account, kept in its vault so every
/// device follows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prefs {
    /// Keep an encrypted copy of my messages on the relay (opt-in).
    pub cloud: bool,
    /// Whether the first-connect setup asked this already.
    pub asked: bool,
}

/// Who the person blocked here, kept sealed in the vault so every device
/// follows it. Its own item, never a field of `Prefs`: that one is positional,
/// and a new field makes every saved copy unreadable.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocks {
    /// By account, with the name it went by.
    accounts: BTreeMap<[u8; 16], String>,
    /// Guests, who have only a name, as it was written.
    guests: BTreeSet<String>,
}

impl Blocks {
    fn len(&self) -> usize {
        self.accounts.len() + self.guests.len()
    }

    /// As the front end keys them (`block-rules.ts`): `a:<hex>` and
    /// `g:<lowercase name>`, each with what to call them.
    fn entries(&self) -> Vec<(String, String)> {
        let accounts = self
            .accounts
            .iter()
            .map(|(a, name)| (format!("a:{}", voipc_protocol::conv::hex(a)), name.clone()));
        let guests = self
            .guests
            .iter()
            .map(|name| (format!("g:{}", name.to_lowercase()), name.clone()));
        accounts.chain(guests).collect()
    }

    /// Blocks or unblocks the person `key` names: whether that changed anything.
    fn set(&mut self, key: &str, label: &str, on: bool) -> Result<bool, String> {
        let name: String = label.chars().take(BLOCK_NAME_MAX).collect();
        let full = on && self.len() >= BLOCKS_MAX;
        let refused = || format!("You can block at most {BLOCKS_MAX} people here.");
        if let Some(hex) = key.strip_prefix("a:") {
            let account = voipc_protocol::conv::unhex16(hex).ok_or("not an account id")?;
            if !on {
                return Ok(self.accounts.remove(&account).is_some());
            }
            if self.accounts.get(&account) == Some(&name) {
                return Ok(false);
            }
            if full && !self.accounts.contains_key(&account) {
                return Err(refused());
            }
            self.accounts.insert(account, name);
            return Ok(true);
        }
        let guest = key.strip_prefix("g:").ok_or("not a person to block")?;
        let same = |g: &String| g.to_lowercase() == guest;
        if !on {
            let had = self.guests.len();
            self.guests.retain(|g| !same(g));
            return Ok(self.guests.len() != had);
        }
        if name.to_lowercase() != guest {
            return Err("not a person to block".into());
        }
        if self.guests.iter().any(same) {
            return Ok(false);
        }
        if full {
            return Err(refused());
        }
        self.guests.insert(name);
        Ok(true)
    }

    /// Another device's list as well: a lost unblock stays blocked, the safe
    /// way round. Past the cap the guests go first: an account is the surer name.
    fn join(&mut self, theirs: Blocks) {
        self.accounts.extend(theirs.accounts);
        self.guests.extend(theirs.guests);
        self.trim();
    }

    fn trim(&mut self) {
        while self.len() > BLOCKS_MAX {
            if self.guests.pop_last().is_none() {
                self.accounts.pop_last();
            }
        }
    }

    /// Padded to a whole bucket: postcard reads what it needs and leaves the rest.
    fn to_padded(&self) -> Vec<u8> {
        let mut bytes = postcard::to_allocvec(self).expect("blocks encode");
        bytes.resize(
            bytes.len().div_ceil(BLOCKS_BUCKET).max(1) * BLOCKS_BUCKET,
            0,
        );
        bytes
    }

    /// What the vault holds, or `None` for something else.
    fn from_bytes(bytes: &[u8]) -> Option<Blocks> {
        let mut blocks: Blocks = postcard::from_bytes(bytes).ok()?;
        blocks.trim();
        Some(blocks)
    }
}

/// What a device remembers of the log between runs; the host keeps it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogMemory {
    /// Newest entry read per conversation.
    pub cursors: HashMap<String, i64>,
    /// Per channel log, the accounts this device has told its user can read
    /// what they write there (`Event::Readers`).
    #[serde(default)]
    pub readers: HashMap<String, Vec<[u8; 16]>>,
    /// Per vault item, the newest generation this device has seen: an older
    /// one, or none, from the relay later is a rollback.
    #[serde(default)]
    pub vault_gens: HashMap<String, u64>,
    /// Per channel log, the bucket lists this device has named to its user, by digest
    /// (`log::Bucket::seal_list`): what it may seal to without reading the list again.
    #[serde(default)]
    pub named: HashMap<String, Vec<[u8; 32]>>,
}

/// What comes out besides messages to send.
#[derive(Debug)]
pub enum Event {
    /// A stored direct message, opened and its sender proven: the other party
    /// of the conversation (`peer`, by account) and whether we wrote it.
    Message {
        conv: String,
        peer: [u8; 16],
        peer_name: String,
        from_me: bool,
        envelope: Vec<u8>,
        sent_at: u64,
        server_at: u64,
        seq: i64,
    },
    /// A stored channel message, opened and its writer proven.
    ChannelMessage {
        conv: String,
        sender: [u8; 16],
        sender_name: String,
        from_me: bool,
        envelope: Vec<u8>,
        sent_at: u64,
        server_at: u64,
        seq: i64,
    },
    /// `account` (going by `name`) has another identity than the one pinned,
    /// or the name belonged to another account: told once.
    /// `replaced`: the name was another account's (`PinCheck::Replaced`).
    IdentityChanged {
        account: [u8; 16],
        name: String,
        replaced: bool,
    },
    /// A message we sent is kept for its recipient (`id` from its envelope).
    Kept { conv: String, seq: i64 },
    /// The relay refused to keep something (over quota, no storage).
    NotKept { reason: String },
    /// A conversation could not be read from the log, other than for now.
    NotRead { reason: String },
    /// These accounts can read what we write in channel log `conv` from now
    /// on (`history`: what we wrote there before, too). Shown to the user, so
    /// nobody — a member the relay made up included — gets our keys unseen.
    Readers {
        conv: String,
        accounts: Vec<([u8; 16], String)>,
        history: bool,
    },
    /// A vault item this device cannot use as the relay holds it ("missing",
    /// "older" than one seen before, "newer" VoIPC, "unreadable", or "hidden" in
    /// pages a relay this old cannot hand over): it is left alone this session,
    /// and the person is told. Or "replaced", for `item.seat_kem`: the relay holds
    /// seat keys of the account that the vault does not, which a holder of its
    /// identity key published; the person is told to change the password.
    VaultProblem {
        item: &'static str,
        problem: &'static str,
    },
    /// Who is blocked now, as another device's list joined ours.
    Blocks { entries: Vec<(String, String)> },
    /// Entries in this channel log could not be opened: written before we joined, or before
    /// many people left. Said quietly, once a read.
    Unopened { conv: String },
    /// The relay no longer keeps what this device had not read of this channel log: it
    /// keeps the newest `window` entries.
    Clamped { conv: String, window: u32 },
}

impl Event {
    /// The front end's event for this, as both backends emit it: its name and
    /// payload, with the envelope opened and the moment a timer counts from —
    /// the earlier of the two stamps, so neither the sender nor the relay can
    /// make a message outlive its timer. `IdentityChanged` is the host's to
    /// word (it knows which user id the account is here); `None` for it.
    pub fn to_wire(&self) -> Option<(&'static str, serde_json::Value)> {
        use voipc_protocol::conv::hex;
        let opened = |envelope: &[u8], sent_at: u64, server_at: u64| {
            let m = crate::envelope::open_envelope(envelope);
            (m.id, m.text, m.ttl_secs, sent_at.min(server_at), m.extras)
        };
        // A tombstone: its writer's copies up to `before` go, wherever this
        // device keeps them. Never later than the relay filed it.
        let purge = |envelope: &[u8], server_at: u64| {
            crate::envelope::open_envelope(envelope)
                .purge_before
                .map(|b| b.min(server_at))
        };
        if let Event::Message {
            conv,
            peer,
            peer_name,
            from_me,
            envelope,
            server_at,
            ..
        } = self
        {
            if let Some(before) = purge(envelope, *server_at) {
                return Some((
                    "stored-purge",
                    serde_json::json!({ "conv": conv, "name": peer_name, "account": hex(peer), "from_me": from_me, "before": before }),
                ));
            }
        }
        if let Event::ChannelMessage {
            conv,
            sender,
            sender_name,
            from_me,
            envelope,
            server_at,
            ..
        } = self
        {
            if let Some(before) = purge(envelope, *server_at) {
                return Some((
                    "stored-purge",
                    serde_json::json!({ "conv": conv, "name": sender_name, "account": hex(sender), "from_me": from_me, "before": before }),
                ));
            }
        }
        // An edit, delete, reaction or pin: done to a message of the same
        // conversation by whoever sent it, named like a tombstone's writer
        // (the other party of a direct one, `from_me` for our own). Whether
        // they may is the front end's to check (`chat-rules.ts`).
        if let Event::Message {
            conv,
            peer: who,
            peer_name: name,
            from_me,
            envelope,
            sent_at,
            server_at,
            seq,
        }
        | Event::ChannelMessage {
            conv,
            sender: who,
            sender_name: name,
            from_me,
            envelope,
            sent_at,
            server_at,
            seq,
        } = self
        {
            let (id, text, ttl, at, extras) = opened(envelope, *sent_at, *server_at);
            if let Some(event) = extras.event {
                return Some((
                    "stored-event",
                    serde_json::json!({
                        "conv": conv, "seq": seq, "name": name, "account": hex(who), "from_me": from_me,
                        "message_id": id, "content": text, "ttl_secs": ttl, "timestamp": at, "event": event,
                    }),
                ));
            }
        }
        Some(match self {
            Event::Message {
                conv,
                peer,
                peer_name,
                from_me,
                envelope,
                sent_at,
                server_at,
                seq,
            } => {
                let (id, text, ttl, at, extras) = opened(envelope, *sent_at, *server_at);
                let payload = serde_json::json!({
                    "conv": conv, "seq": seq, "peer_account": hex(peer), "peer_name": peer_name, "from_me": from_me,
                    "message_id": id, "content": text, "ttl_secs": ttl, "timestamp": at, "server_at": server_at,
                    "reply_to": extras.reply, "thread": extras.thread, "file": extras.file, "fwd": extras.fwd,
                });
                ("stored-dm", payload)
            }
            Event::ChannelMessage {
                conv,
                sender,
                sender_name,
                from_me,
                envelope,
                sent_at,
                server_at,
                seq,
            } => {
                let (id, text, ttl, at, extras) = opened(envelope, *sent_at, *server_at);
                let payload = serde_json::json!({
                    "conv": conv, "seq": seq, "sender_account": hex(sender), "sender_name": sender_name, "from_me": from_me,
                    "message_id": id, "content": text, "ttl_secs": ttl, "timestamp": at, "server_at": server_at,
                    "reply_to": extras.reply, "thread": extras.thread, "file": extras.file, "fwd": extras.fwd,
                });
                ("stored-channel-message", payload)
            }
            Event::Readers {
                conv,
                accounts,
                history,
            } => {
                let names: Vec<&str> = accounts.iter().map(|(_, n)| n.as_str()).collect();
                (
                    "log-readers",
                    serde_json::json!({ "conv": conv, "names": names, "history": history }),
                )
            }
            Event::Kept { conv, seq } => {
                ("dm-kept", serde_json::json!({ "conv": conv, "seq": seq }))
            }
            Event::NotKept { reason } => {
                ("stored-not-kept", serde_json::json!({ "reason": reason }))
            }
            Event::NotRead { reason } => {
                ("stored-not-read", serde_json::json!({ "reason": reason }))
            }
            Event::VaultProblem { item, problem } => (
                "vault-problem",
                serde_json::json!({ "item": item, "problem": problem }),
            ),
            Event::Blocks { entries } => {
                ("account-blocks", serde_json::json!({ "blocks": entries }))
            }
            Event::Unopened { conv } => ("stored-unopened", serde_json::json!({ "conv": conv })),
            Event::Clamped { conv, window } => (
                "stored-clamped",
                serde_json::json!({ "conv": conv, "window": window }),
            ),
            Event::IdentityChanged { .. } => return None,
        })
    }

    /// Whether it moved this device's read cursors (they are saved after it).
    pub fn reads(&self) -> bool {
        matches!(
            self,
            Event::Message { .. }
                | Event::ChannelMessage { .. }
                | Event::Readers { .. }
                | Event::Unopened { .. }
        )
    }
}

/// A message waiting for what sealing it needs (the members' log keys, our
/// epoch for the conversation).
struct Outgoing {
    conv: String,
    /// The other party of a direct conversation; `None` for a channel.
    peer: Option<[u8; 16]>,
    envelope: Vec<u8>,
    sent_at: u64,
    ttl_secs: Option<u32>,
    /// A channel post the group key let out, under this epoch: kept on a gk chain (part 4).
    gk: Option<GkEpoch>,
}

/// One of the other accounts, as far as the log is concerned.
struct Peer {
    name: String,
    logkey: Vec<u8>,
    /// Its Kyber1024 kept key, endorsed by the identity its log key is: what a row of a gk
    /// chain's start to it is sealed to. `None`: the relay had none for it.
    kem: Option<KemKey>,
}

/// How far a conversation's fetch has come.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Fetch {
    /// Asked for the wraps.
    Wraps,
    /// Asked for the other party's log key.
    Keys,
    /// Paging through the entries.
    Entries,
}

fn is_channel(conv: &str) -> bool {
    conv.starts_with("c:")
}

pub struct AccountSync {
    me: [u8; 16],
    name: String,
    identity: IdentityKeyPair,
    vault: Vault,
    pins: Pins,
    pins_version: i64,
    prefs: Prefs,
    prefs_version: i64,
    blocks: Blocks,
    blocks_version: i64,
    /// Our older keys go to whoever joins a channel's log (the same consent
    /// as handing history over in person).
    share: bool,
    /// One write per item at a time; `dirty` says another is due after it.
    saving: HashSet<&'static str>,
    dirty: HashSet<&'static str>,
    /// Items the relay's copy of which we cannot use: never saved over.
    read_only: HashSet<&'static str>,
    /// Those of them that are only older than this device saw, and are the person's own
    /// choice: told of that, they may change it, and the change goes over the older copy. The seat
    /// keys too, once told of (`on_vault`), though ours go over them at once.
    older: HashSet<&'static str>,
    /// `LogMemory::vault_gens`, and the generation each write in flight carries.
    gens: HashMap<String, u64>,
    writing_gen: HashMap<&'static str, u64>,
    /// `gens` moved since the host last kept the memory.
    memory_changed: bool,
    /// And of what it kept, `readers` or `named`.
    named_changed: bool,
    logkey: LogKey,
    logkey_version: i64,
    /// A log key made this run: published only once the vault keeps it, and
    /// nothing is sealed or signed with it before that (another device's may
    /// win the vault, and a key the relay hands out must be the one we keep).
    logkey_unsettled: bool,
    /// `item.kept`: `None` only when the vault holds one this device cannot use.
    kept: Option<KeptKeys>,
    kept_version: i64,
    /// Made this run: no gk chain is started under it before the vault keeps it, as with the
    /// log key, and it is published only then.
    kept_unsettled: bool,
    /// Its public half is still to go to the relay (`KeptKemPublish`), on a relay at 26.
    kem_due: bool,
    /// The relay said to slow down: it goes again at the next tick, not in answer to that.
    kem_later: bool,
    /// What `KeptKems` brought for accounts asked about, until their `LogKeysFound` is read.
    kems_heard: HashMap<[u8; 16], (Vec<u8>, Vec<u8>)>,
    /// Joiners a sharer found without a kept key and asked about once more.
    kem_misses: HashSet<[u8; 16]>,
    peers: HashMap<[u8; 16], Peer>,
    /// Accounts whose keys do not check out; nothing of theirs is trusted.
    distrusted: HashSet<[u8; 16]>,
    asked_keys: HashSet<[u8; 16]>,
    /// Each `LogKeys` not answered yet, in order: an account the relay has
    /// no key for is judged by the answer to the request that named it.
    key_asks: VecDeque<Vec<[u8; 16]>>,
    /// Those an empty `LogKeysFound` left without a key once, and asked for again.
    key_misses: HashSet<[u8; 16]>,
    /// Our own current epoch per conversation.
    own_epochs: HashMap<String, (u32, Zeroizing<[u8; 32]>)>,
    /// Every epoch key we hold: (conversation, owner, epoch).
    keys: HashMap<(String, [u8; 16], u32), Zeroizing<[u8; 32]>>,
    wraps_known: HashSet<String>,
    outbox: Vec<Outgoing>,
    /// Appends the relay has not answered yet, in order: the log, the epoch
    /// it went under, and the message, to send again on a rekey.
    in_flight: VecDeque<(String, u32, Option<Outgoing>)>,
    /// `tick`s since one of those last got an answer.
    append_idle: u32,
    rekeys: HashMap<String, u32>,
    /// A channel log's members with trusted keys (us included), as last asked.
    members: HashMap<String, Vec<[u8; 16]>>,
    asked_members: HashSet<String>,
    /// Channel logs this session asked to keep.
    joined: HashSet<String>,
    /// Who joined a channel's log and waits for our answer.
    joiners: HashMap<String, HashSet<[u8; 16]>>,
    /// Writers who still owe us their answer, per channel log.
    owed: HashMap<String, HashSet<[u8; 16]>>,
    readers: HashMap<String, HashSet<[u8; 16]>>,
    cursors: HashMap<String, i64>,
    /// The newest entry fetched this run, per conversation.
    fetched: HashMap<String, i64>,
    fetching: HashMap<String, Fetch>,
    /// Conversations whose entries are to be fetched once their keys are in.
    target: HashSet<String>,
    /// Conversations waiting their turn: one read at a time, so a sign-in with
    /// many of them stays within the relay's budget.
    queue: VecDeque<String>,
    /// The read from `queue` now running.
    reading: Option<String>,
    /// Each `WrapsFetch` and `LogFetch` not answered yet, in order: a refusal
    /// names no conversation, so this says whose it is.
    fetch_asks: VecDeque<String>,
    /// News of a conversation being read: read it again when that ends.
    again: HashSet<String>,
    /// Refused for now: the queue waits for the next `tick`.
    held: bool,
    /// `tick`s since a read last got an answer.
    idle: u32,
    /// `LogIndex` asked and not answered yet, and asked again at the next `tick`.
    index_asked: bool,
    index_due: bool,
    /// The relay refused to keep the last copy we sent.
    copy_refused: bool,
    /// Entries waiting for a key (a wrap or a log key not yet in).
    waiting: Vec<(String, LogEntry)>,
    /// Entries opened this run: a fetch again (a key came in) hands them over once.
    opened: HashSet<(String, i64)>,
    /// Events from a send, handed out with the next reply.
    later: Vec<Event>,
    /// Our pins in pages, on a relay that keeps them so (`sync::pins`).
    book: pins::PinBook,
    /// `LogPendingMore`: another `LogIndex` once what it brought is answered. Only while one
    /// brings someone new: a joiner nobody can answer stays at the front of every page.
    pending_more: bool,
    pending_seen: HashSet<(String, [u8; 16])>,
    pending_new: bool,
    /// Channel logs with a gate: who is met there keeps the half of the pins' room open
    /// channels cannot fill.
    gated_logs: HashSet<String>,
    /// The relay keeps channel logs on chains and buckets (`sync::chains`).
    chains: bool,
    /// And it may keep their entries on gk chains, read by their seals (`GROUP_KEY_SINCE`).
    gk_chains: bool,
    gk_reads: chains::GkReads,
    /// The posts last kept by `send_channel_gk`, by their envelope's digest: one the group
    /// key lets out again (a resend after `OLD_EPOCH` or `RATE`) is kept once.
    gk_filed: VecDeque<[u8; 32]>,
    /// Posts whose gk chain start the relay refused as gone (`GK_GONE`), by digest, until when
    /// (ms) they wait to be filed again under a newer head, and the relay's words.
    gk_gone: VecDeque<([u8; 32], u64, String)>,
    /// Posts filed again after that: a second such refusal is told at once.
    gk_again: VecDeque<[u8; 32]>,
    /// Per channel log, our chains and buckets as far as they were read back.
    writers: HashMap<String, chains::Writer>,
    /// The asks of `writers` not answered yet, in order, each with its request's name: a
    /// refusal names no conversation.
    writer_asks: VecDeque<(&'static str, String)>,
    /// Each `WrapsPage` not answered yet, in order.
    wraps_asked: VecDeque<chains::WrapsAsked>,
    /// Per channel log, what this device holds of every writer's chains.
    holds: HashMap<String, chains::Holds>,
    /// One X25519 per peer per connection: with the log key it was made from.
    statics: HashMap<[u8; 16], (Vec<u8>, Arc<StaticKey>)>,
    /// `LogMemory::named`.
    named: HashMap<String, HashSet<[u8; 32]>>,
    /// The `BucketLists` out, per channel log.
    lists_asked: HashMap<String, Vec<(u64, u32)>>,
    /// Whether the `ChainPage` being worked through says there is more, and where the last
    /// ask for one started.
    page_more: HashMap<String, bool>,
    page_after: HashMap<String, i64>,
    /// Entries of a read in progress that could not be opened.
    unopened: HashMap<String, u32>,
    /// Each `LogJoin` and `LogJoinMany` not answered yet, in order: a refusal names no
    /// conversation. And what to ask again at the next tick.
    join_asks: VecDeque<String>,
    join_many_asks: VecDeque<Vec<String>>,
    join_many_due: Vec<String>,
    /// The group key's floors and counters in the vault (`sync::gk_floors`), and the seat keys.
    gk: GkSeat,
}

/// What an account keeps of the group key: its floors and counters (`GkFloors`) and its
/// seat keys, `item.seat_kem` (§5.11, plan 3e).
struct GkSeat {
    floors: gk_floors::GkFloors,
    /// The relay uses the group key (`gk_on`); the floor pages are read once the pins are in.
    on: bool,
    /// Every pin was timed this connection (`GkFloors::pins_held`).
    pins_timed: bool,
    /// Pins were merged in since: timed again (a pin already timed is left as it is).
    pins_moved: bool,
    /// The pages came in and the host has not heard, or another device raised a floor.
    news: bool,
    handed: bool,
    keys: Option<SeatKeys>,
    version: i64,
    /// Made or rotated this run and not yet in the vault: published only once it is.
    unsettled: bool,
    /// Settled keys the host has not handed to `GroupKeying` yet.
    handover: bool,
    /// When the last rotation was made (unix seconds), while the old keys are kept.
    rotated_at: Option<u64>,
    /// Ticks this connection waited, past the old keys' 7 days, for its re-seal to end.
    old_wait: u32,
    /// The relay said every group is re-seated at the current counter.
    reseated: bool,
    /// The kept history's rows are sealed again under the new self key: false while a
    /// rotation's `Reseal` runs (§5.11 step 2).
    resealed: bool,
    reseal: Option<Reseal>,
    /// Its ask out, and the ticks it has been (or that copies were waited for).
    reseal_out: bool,
    reseal_idle: u32,
    /// Times the ask out went: one sent again (it seemed lost) is answered by its first
    /// reply, and the copies' replies, which come next, are dropped (`reseal_drain`) before
    /// the next ask goes.
    reseal_copies: u32,
    reseal_drain: u32,
    /// A rotation waits for the old keys to go (`SeatKeys::rotate` would drop them at once).
    rotate_due: bool,
    /// The relay's clock less this device's at `GroupKeys` (seconds; `gk_begin`): the seat
    /// keys' times are read against both (`seat_clocks`).
    relay_offset: i64,
    /// `SeatKeysPublish` refused for now: again at the next tick.
    publish_due: bool,
    /// The relay holds other seat keys of this account at this counter, at or above ours,
    /// endorsed by its identity (`SeatKeysBehind`). Checked against the vault: if they are
    /// not the account's there, a holder of its identity key published them, the person is
    /// told and ours go above them (`seat_keys_above`, RV q8-q11).
    behind: Option<u32>,
    /// The highest such counter the person was told of.
    told: Option<u32>,
    /// Self-rows to keep (`SelfRowPut`), and the batch out.
    rows: VecDeque<voipc_protocol::gk::SelfRowIn>,
    rows_out: bool,
    rows_sent: Vec<voipc_protocol::gk::SelfRowIn>,
    /// A batch was refused for good, or stored short, since the rotation: the old keys
    /// wait their 7 days.
    rows_failed: bool,
    /// What a pin taken on a group key's word sent (`GkPins::pin_new`).
    send: Vec<ClientMessage>,
}

fn ask(r: AccountRequest) -> ClientMessage {
    ClientMessage::Account(r)
}

impl AccountSync {
    /// Starts after a sign-in: loads the vault items (making the log key if
    /// the account has none yet), publishes the log key, and asks which
    /// conversations kept something. `memory` is what this device kept last
    /// time; `share` is whether joiners get our older keys.
    pub fn start(
        signed: &SignedIn,
        me: [u8; 16],
        memory: LogMemory,
        share: bool,
    ) -> (AccountSync, Vec<ClientMessage>) {
        let blobs = &signed.blobs;
        let version = |k: &str| blobs.iter().find(|b| b.k == k).map_or(0, |b| b.version);
        let mut out = Vec::new();
        // A vault this sign-in made has no past: what is remembered is of another one, of an
        // account that had the name before
        let mut gens = match signed.recovery {
            Some(_) => HashMap::new(),
            None => memory.vault_gens,
        };
        let mut read_only = HashSet::new();
        let mut problems = Vec::new();
        // An item this device cannot use as the relay holds it is told about
        // and left alone: saving over it would let a relay (or an older
        // VoIPC) wipe it for every device of the account.
        let mut load = |k: &'static str, usable: &dyn Fn(&[u8]) -> bool| -> Option<Vec<u8>> {
            let seen = gens.get(k).copied().unwrap_or(0);
            let problem = match signed.vault.open_item(blobs, k) {
                Ok(item) if !usable(&item.payload) => "unreadable",
                Ok(item) if item.gen < seen => {
                    read_only.insert(k);
                    problems.push(Event::VaultProblem {
                        item: k,
                        problem: "older",
                    });
                    return Some(item.payload);
                }
                Ok(item) => {
                    gens.insert(k.to_string(), item.gen);
                    return Some(item.payload);
                }
                Err(VaultError::Missing) if seen == 0 => return None,
                Err(VaultError::Missing) => "missing",
                Err(VaultError::Newer) => "newer",
                Err(_) => "unreadable",
            };
            read_only.insert(k);
            problems.push(Event::VaultProblem { item: k, problem });
            None
        };
        // `item.pins` is the old single item or, as its format says, the index of pages
        let paged = matches!(signed.vault.open_item(blobs, ITEM_PINS), Ok(i) if i.format == pins::PIN_INDEX_FORMAT);
        let held = load(ITEM_PINS, &|b| {
            if paged {
                pins::PinIndex::from_bytes(b).is_some()
            } else {
                Pins::from_bytes(b).is_some()
            }
        });
        let (pins, index) = if paged {
            (
                Pins::default(),
                held.and_then(|b| pins::PinIndex::from_bytes(&b)),
            )
        } else {
            (
                held.and_then(|b| Pins::from_bytes(&b)).unwrap_or_default(),
                None,
            )
        };
        let prefs = load(ITEM_PREFS, &|b| postcard::from_bytes::<Prefs>(b).is_ok())
            .and_then(|b| postcard::from_bytes(&b).ok())
            .unwrap_or_default();
        let blocks = load(ITEM_BLOCKS, &|b| Blocks::from_bytes(b).is_some())
            .and_then(|b| Blocks::from_bytes(&b))
            .unwrap_or_default();
        let seat = load(ITEM_SEAT_KEM, &|b| SeatKeys::from_bytes(b).is_some())
            .and_then(|b| SeatKeys::from_bytes(&Zeroizing::new(b)));
        let (logkey, logkey_version, fresh) =
            match load(ITEM_LOGKEY, &|b| LogKey::from_bytes(b).is_some())
                .and_then(|b| LogKey::from_bytes(&b))
            {
                Some(k) => (k, version(ITEM_LOGKEY), false),
                None => (LogKey::generate(), 0, true),
            };
        let kept = load(ITEM_KEPT, &|b| KeptKeys::from_bytes(b).is_some())
            .and_then(|b| KeptKeys::from_bytes(&Zeroizing::new(b)));
        // One the vault holds and this device cannot use is left alone: no gk chain starts here
        let (kept, kept_fresh) = match kept {
            Some(k) => (Some(k), false),
            None if read_only.contains(ITEM_KEPT) => (None, false),
            None => (Some(KeptKeys::generate()), true),
        };
        // How the vault's copy of an item fell behind, if it did: a relay put back from a backup
        let behind = |k: &str| {
            problems.iter().find_map(|p| match p {
                Event::VaultProblem { item, problem } if *item == k => Some(*problem),
                _ => None,
            })
        };
        // Seat keys left as they came back would never be written again, and this device would
        // have no seat for good. They rotate past every counter the lost writes can have used,
        // within the 4 steps the relay takes at once (`seat_keys_above`)
        let seat_above = matches!(behind(ITEM_SEAT_KEM), Some("older" | "missing")).then(|| {
            read_only.remove(ITEM_SEAT_KEM);
            let at = signed.vault.open_item(blobs, ITEM_SEAT_KEM);
            let lost = gens.get(ITEM_SEAT_KEM).copied().unwrap_or(0) - at.map_or(0, |i| i.gen);
            let n = seat.as_ref().map_or(0, |k| k.n);
            n.saturating_add(lost.min(3) as u32)
        });
        let older = [ITEM_BLOCKS, ITEM_PREFS]
            .into_iter()
            .filter(|k| behind(k) == Some("older"))
            .collect();
        let floors = gk_floors::GkFloors::start(&signed.vault, blobs, &mut gens);
        let mut s = AccountSync {
            me,
            name: signed.name.clone(),
            identity: signed.identity,
            vault: Vault::from_dek(signed.relay_id, &signed.name, signed.vault.dek()),
            pins,
            pins_version: version(ITEM_PINS),
            prefs,
            prefs_version: version(ITEM_PREFS),
            blocks,
            blocks_version: version(ITEM_BLOCKS),
            share,
            saving: HashSet::new(),
            dirty: HashSet::new(),
            read_only,
            older,
            gens,
            writing_gen: HashMap::new(),
            memory_changed: true,
            named_changed: false,
            logkey,
            logkey_version,
            logkey_unsettled: fresh,
            kem_due: kept.is_some() && !kept_fresh,
            kem_later: false,
            kept,
            kept_version: if kept_fresh { 0 } else { version(ITEM_KEPT) },
            kept_unsettled: kept_fresh,
            kems_heard: HashMap::new(),
            kem_misses: HashSet::new(),
            peers: HashMap::new(),
            distrusted: HashSet::new(),
            asked_keys: HashSet::new(),
            key_asks: VecDeque::new(),
            key_misses: HashSet::new(),
            own_epochs: HashMap::new(),
            keys: HashMap::new(),
            wraps_known: HashSet::new(),
            outbox: Vec::new(),
            in_flight: VecDeque::new(),
            append_idle: 0,
            rekeys: HashMap::new(),
            members: HashMap::new(),
            asked_members: HashSet::new(),
            joined: HashSet::new(),
            joiners: HashMap::new(),
            owed: HashMap::new(),
            readers: memory
                .readers
                .into_iter()
                .map(|(c, r)| (c, r.into_iter().collect()))
                .collect(),
            cursors: memory.cursors,
            fetched: HashMap::new(),
            fetching: HashMap::new(),
            target: HashSet::new(),
            queue: VecDeque::new(),
            reading: None,
            fetch_asks: VecDeque::new(),
            again: HashSet::new(),
            held: false,
            idle: 0,
            index_asked: true,
            index_due: false,
            copy_refused: false,
            waiting: Vec::new(),
            opened: HashSet::new(),
            later: problems,
            book: pins::PinBook::reading(index),
            pending_more: false,
            pending_seen: HashSet::new(),
            pending_new: false,
            gated_logs: HashSet::new(),
            chains: false,
            gk_chains: false,
            gk_reads: Default::default(),
            gk_filed: VecDeque::new(),
            gk_gone: VecDeque::new(),
            gk_again: VecDeque::new(),
            writers: HashMap::new(),
            writer_asks: VecDeque::new(),
            wraps_asked: VecDeque::new(),
            holds: HashMap::new(),
            statics: HashMap::new(),
            named: memory
                .named
                .into_iter()
                .map(|(c, d)| (c, d.into_iter().collect()))
                .collect(),
            lists_asked: HashMap::new(),
            page_more: HashMap::new(),
            page_after: HashMap::new(),
            unopened: HashMap::new(),
            join_asks: VecDeque::new(),
            join_many_asks: VecDeque::new(),
            join_many_due: Vec::new(),
            gk: GkSeat {
                floors,
                on: false,
                pins_timed: false,
                pins_moved: false,
                news: false,
                handed: false,
                keys: seat,
                version: version(ITEM_SEAT_KEM),
                unsettled: false,
                handover: false,
                rotated_at: None,
                old_wait: 0,
                reseated: false,
                resealed: true,
                reseal: None,
                reseal_out: false,
                reseal_idle: 0,
                reseal_copies: 0,
                reseal_drain: 0,
                rotate_due: false,
                relay_offset: 0,
                publish_due: false,
                // Told of the item already
                behind: seat_above,
                told: seat_above,
                rows: VecDeque::new(),
                rows_out: false,
                rows_sent: Vec::new(),
                rows_failed: false,
                send: Vec::new(),
            },
        };
        s.later.extend(s.gk.floors.take_events());
        if fresh {
            out.extend(s.save(ITEM_LOGKEY));
        } else {
            out.push(s.publish());
        }
        if kept_fresh {
            out.extend(s.save(ITEM_KEPT));
        }
        out.push(ask(AccountRequest::LogIndex));
        (s, out)
    }

    /// The account's identity, for what only it signs (`AccountSession`'s login key).
    pub(crate) fn identity(&self) -> &IdentityKeyPair {
        &self.identity
    }

    /// Our log key, for the relay to hand to the others, with our identity's
    /// endorsement.
    fn publish(&self) -> ClientMessage {
        ask(AccountRequest::LogKeyPublish {
            logkey: self.logkey.public(),
            sig: self.logkey.endorse(&self.identity),
        })
    }

    /// Our kept key's public half with our identity's endorsement, once the vault keeps it,
    /// and only to a relay at 26: an older one has no such request. Sent once a sign-in, as
    /// the log key is.
    fn publish_kem(&mut self) -> Option<ClientMessage> {
        if !self.kem_due || self.kem_later || !self.gk_chains || self.kept_unsettled {
            return None;
        }
        let kept = self.kept.as_ref()?;
        self.kem_due = false;
        Some(ask(AccountRequest::KeptKemPublish {
            kem: kept.kem_public(),
            sig: kept.endorse(&self.identity, &self.me),
        }))
    }

    /// The kept key's publish at the start of a sign-in, once the host has told the relay's
    /// protocol (`set_protocol`): before any `LogJoin`, so a sharer answering this account's
    /// joining finds it. One made this run goes once the vault keeps it.
    pub fn kem_first(&mut self) -> Option<ClientMessage> {
        self.publish_kem()
    }

    /// The kept keys, once the vault keeps them: what a gk chain's start is wrapped under
    /// for our other devices, and what opens a sharer's row of one to us.
    pub(super) fn kept_keys(&self) -> Option<&KeptKeys> {
        self.kept.as_ref().filter(|_| !self.kept_unsettled)
    }

    pub fn prefs(&self) -> Prefs {
        self.prefs
    }

    pub fn set_prefs(&mut self, prefs: Prefs) -> Vec<ClientMessage> {
        self.over_older(ITEM_PREFS);
        self.prefs = prefs;
        self.save(ITEM_PREFS)
    }

    /// The person changes an item whose copy came back older, and was told: theirs counts now.
    fn over_older(&mut self, k: &'static str) {
        if self.older.remove(k) {
            self.read_only.remove(k);
        }
    }

    /// Who is blocked, as the front end keys them (`Blocks::entries`).
    pub fn blocks(&self) -> Vec<(String, String)> {
        self.blocks.entries()
    }

    /// Blocks or unblocks the person `key` names (`a:<hex>`, `g:<lowercase
    /// name>`), under `label`. What goes to the relay is this one sealed item
    /// and nothing about anybody; nothing goes to the person. Refused where
    /// the list could not be kept: at the cap, or an item this device must not
    /// save over.
    pub fn set_block(
        &mut self,
        key: &str,
        label: &str,
        on: bool,
    ) -> Result<Vec<ClientMessage>, String> {
        self.over_older(ITEM_BLOCKS);
        if self.read_only.contains(ITEM_BLOCKS) {
            return Err(
                "Your blocked list could not be read here, so it cannot be changed now.".into(),
            );
        }
        Ok(if self.blocks.set(key, label, on)? {
            self.save(ITEM_BLOCKS)
        } else {
            Vec::new()
        })
    }

    pub fn set_share(&mut self, share: bool) {
        self.share = share;
    }

    /// The relay's protocol: from `KEPT_CHAINS_SINCE` channel logs go on chains and buckets,
    /// and from `GROUP_KEY_SINCE` their entries may be on gk chains, with the switch on or
    /// off: whether a chain is one is asked (`EpochChainKeys`), and a post goes on one only
    /// by `send_channel_gk`.
    pub fn set_protocol(&mut self, proto: u32) {
        self.chains = proto >= voipc_protocol::types::KEPT_CHAINS_SINCE;
        self.gk_chains = proto >= GROUP_KEY_SINCE;
        self.pins_on_protocol(proto);
    }

    /// A channel log that has a gate (`TextJoined`).
    pub fn note_gated_log(&mut self, conv: &str) {
        self.gated_logs.insert(conv.to_string());
    }

    /// What the host keeps for next time.
    pub fn memory(&self) -> LogMemory {
        LogMemory {
            cursors: self.cursors.clone(),
            readers: self
                .readers
                .iter()
                .map(|(c, r)| (c.clone(), r.iter().copied().collect()))
                .collect(),
            vault_gens: self.gens.clone(),
            named: self
                .named
                .iter()
                .map(|(c, d)| (c.clone(), d.iter().copied().collect()))
                .collect(),
        }
    }

    /// Whether what `memory` returns moved in a way not tied to reading (a
    /// vault item's generation): the host keeps it again. Clears the flag.
    pub fn take_memory_changed(&mut self) -> bool {
        std::mem::take(&mut self.memory_changed)
    }

    /// Whether who it names as readers moved since this was last asked: thousands of ids a
    /// channel, which a host may keep apart. Clears the flag.
    pub fn take_named_changed(&mut self) -> bool {
        std::mem::take(&mut self.named_changed)
    }

    /// Whether `name` was first met as an account (a guest using it now is a
    /// warning: `AccountSession::note_roster`).
    pub fn knows_name(&self, name: &str) -> bool {
        self.pins.knows_name(name)
    }

    /// The relay refused to keep the last copy we sent (over quota, or
    /// written under a pseudonym): nobody is to be told it was kept.
    pub fn copy_refused(&self) -> bool {
        self.copy_refused
    }

    /// The key pinned for `account`, if any (for safety numbers).
    pub fn pinned(&self, account: &[u8; 16]) -> Option<&[u8]> {
        self.pins.get(account)
    }

    /// Every couple of seconds while connected, from the host: goes on after
    /// the relay asked us to wait, and after an answer that never came (the
    /// relay drops a reply on a full queue). Nothing else ever would.
    pub fn tick(&mut self) -> (Vec<ClientMessage>, Vec<Event>) {
        self.held = false;
        self.kem_later = false;
        let again = self.vault_again();
        let kem = self.publish_kem();
        // What it would go on with waits for the pages, and is no answer lost
        if !self.pins_in() {
            let mut out = self.pins_wait_tick();
            out.extend(again);
            out.extend(kem);
            return (out, std::mem::take(&mut self.later));
        }
        if self.pending_more && self.joiners.is_empty() {
            self.pending_more = false;
            self.index_due = true;
        }
        self.tick_appends();
        let waiting = !self.fetch_asks.is_empty() || !self.key_asks.is_empty() || self.index_asked;
        self.idle = if waiting { self.idle + 1 } else { 0 };
        if self.idle >= LOST_AFTER_TICKS {
            self.idle = 0;
            for conv in std::mem::take(&mut self.fetch_asks) {
                self.ask_again(&conv);
            }
            self.wraps_asked.retain(chains::WrapsAsked::is_writer);
            self.gk_reads.lost();
            for a in std::mem::take(&mut self.key_asks).into_iter().flatten() {
                self.asked_keys.remove(&a);
            }
            self.index_due |= std::mem::take(&mut self.index_asked);
        }
        let mut out = again;
        out.extend(kem);
        if std::mem::take(&mut self.index_due) {
            self.index_asked = true;
            out.push(ask(AccountRequest::LogIndex));
        }
        // The keys conversations wait for, if that ask was refused or lost
        let want: Vec<[u8; 16]> = self
            .fetching
            .iter()
            .filter(|(_, f)| **f == Fetch::Keys)
            .filter_map(|(c, _)| self.other_party(c))
            .collect();
        out.extend(self.ask_keys(want));
        // Their writers' on chains: `chain_read` asks again, once `keys_in` gets there
        // Nothing asked, because they came in some other way meanwhile
        if self.key_asks.is_empty() {
            out.extend(self.keys_in());
        }
        out.extend(self.next_read());
        let mut events = Vec::new();
        self.drain(&mut out, &mut events);
        out.extend(self.tick_writers());
        out.extend(self.gk_past_tick());
        out.extend(self.flush());
        out.extend(self.answer());
        out.extend(self.pins_tick(crate::time::now_millis()));
        out.extend(self.gk_tick(crate::time::now_millis() / 1000));
        self.gk_gone_tick(crate::time::now_millis());
        let mut all = std::mem::take(&mut self.later);
        all.extend(events);
        (out, all)
    }

    /// One `AccountReply`: what to send, and what happened. Replies this does
    /// not handle (codes, the device key) come back as `None` for the host.
    pub fn on_reply(&mut self, reply: &AccountReply) -> Option<(Vec<ClientMessage>, Vec<Event>)> {
        let mut out = Vec::new();
        let mut events = Vec::new();
        if self.holds_for_pages(reply) {
            return Some((out, std::mem::take(&mut self.later)));
        }
        // Pins merged in from another device's page or write are timed again (P3)
        if let AccountReply::VaultPageFound { k, .. } | AccountReply::VaultConflict { k, .. } =
            reply
        {
            self.gk.pins_moved |= k == ITEM_PINS || k.starts_with("pins.");
        }
        match reply {
            AccountReply::VaultStored { k, version } if gk_floors::GkFloors::is_ours(k) => {
                let io = gk_floors::Io {
                    vault: &self.vault,
                    gens: &mut self.gens,
                };
                out.extend(self.gk.floors.on_stored(io, k, *version));
            }
            AccountReply::VaultConflict { k, blob } if gk_floors::GkFloors::is_ours(k) => {
                let io = gk_floors::Io {
                    vault: &self.vault,
                    gens: &mut self.gens,
                };
                out.extend(self.gk.floors.on_conflict(io, k, blob.as_ref()));
                self.gk.news = true;
            }
            AccountReply::VaultPageFound { k, blob } if gk_floors::GkFloors::is_ours(k) => {
                let io = gk_floors::Io {
                    vault: &self.vault,
                    gens: &mut self.gens,
                };
                out.extend(self.gk.floors.on_page(io, k, blob.as_ref()));
                self.gk.news = true;
            }
            AccountReply::Error { request, reason }
                if request == "VaultPage" && self.gk.floors.asking() =>
            {
                let io = gk_floors::Io {
                    vault: &self.vault,
                    gens: &mut self.gens,
                };
                out.extend(self.gk.floors.on_read_refused(io, reason));
            }
            // Ours are held at or above the keys the relay held over them
            AccountReply::SeatKeysStored { n } if self.gk.behind.is_some_and(|b| b <= *n) => {
                self.gk.publish_due = false;
                self.gk.behind = None;
            }
            AccountReply::SeatKeysBehind { held } => {
                self.gk.publish_due = false;
                out.extend(self.seat_keys_behind(held));
            }
            AccountReply::SeatKeysStored { .. } => self.gk.publish_due = false,
            AccountReply::KeptKemStored => {}
            AccountReply::Error { request, reason } if request == "KeptKemPublish" => {
                // For now: again at the next tick, not in answer to this, which cost the relay
                // no token and would loop
                self.kem_due = reason.contains(SLOW_DOWN);
                self.kem_later = self.kem_due;
                if !self.kem_due {
                    tracing::warn!(%reason, "the relay refused this account's kept key");
                }
            }
            AccountReply::KeptKems { keys } => self.kems_in(keys),
            AccountReply::Error { request, reason } if request == "SeatKeysPublish" => {
                self.gk.publish_due = reason.contains(SLOW_DOWN);
                if !self.gk.publish_due {
                    tracing::warn!(%reason, "the relay refused this account's seat keys");
                }
            }
            AccountReply::SelfRowsStored { count } => self.on_self_rows_stored(count, &mut out),
            AccountReply::Error { request, reason } if request == "SelfRowPut" => {
                self.on_self_row_put_refused(reason)
            }
            AccountReply::SelfRows { rows, next } => {
                out.extend(self.reseal_in(true, |r, k, me| r.rows_in(k, me, rows, next.clone())))
            }
            AccountReply::RowMakers { makers, next } => out
                .extend(self.reseal_in(false, |r, k, me| r.makers_in(k, me, makers, next.clone()))),
            AccountReply::Error { request, reason }
                if request == "SelfRowsList" || request == "RowMakers" =>
            {
                self.on_self_rows_list_refused(request, reason, &mut out)
            }
            AccountReply::EpochChainKeys { conv, keys } if self.on_chains(conv) => {
                out.extend(self.on_gk_chain_keys(conv, keys));
                self.drain(&mut out, &mut events);
            }
            AccountReply::VaultStored { k, version } if k.starts_with("pins.") => {
                out.extend(self.on_page_stored(k, *version))
            }
            AccountReply::VaultConflict { k, blob } if k.starts_with("pins.") => {
                out.extend(self.on_page_conflict(k, blob.as_ref()))
            }
            AccountReply::VaultPageFound { k, blob } => {
                self.on_pin_page(k, blob.as_ref(), &mut out, &mut events)
            }
            AccountReply::Error { request, reason } if request == "VaultPage" => {
                self.on_page_refused(reason, &mut out, &mut events)
            }
            AccountReply::LogPendingMore => {
                self.pending_more = std::mem::take(&mut self.pending_new);
            }
            AccountReply::VaultStored { k, version } => {
                out.extend(self.on_vault(Self::which(k)?, Some(*version), None))
            }
            AccountReply::VaultConflict { k, blob } => {
                out.extend(self.on_vault(Self::which(k)?, None, blob.as_ref()))
            }
            AccountReply::Error { request, reason } if request == "VaultPut" => {
                self.on_vault_put_refused(reason, &mut events)
            }
            AccountReply::Error { request, reason }
                if request.starts_with("Log")
                    || request.starts_with("Epoch")
                    || request.starts_with("Wraps")
                    || request.starts_with("Chain")
                    || request.starts_with("Own")
                    || request == "BucketLists" =>
            {
                self.on_log_refused(request, reason, &mut out, &mut events)
            }
            AccountReply::EpochStored { conv, .. } if self.on_chains(conv) => {
                self.on_chain_stored(conv, false, "EpochPut", &mut out, &mut events);
                out.extend(self.advance(conv));
                out.extend(self.flush());
                out.extend(self.answer());
            }
            AccountReply::LogKeyStored
            | AccountReply::EpochStored { .. }
            | AccountReply::LogLeft { .. } => {}
            // Our entries there are gone, and the keys we handed out with
            // them: the next post starts a new one. The front end hears of it
            // too (`account-reply`).
            AccountReply::LogPurged { conv, .. } => {
                match conv {
                    Some(c) => {
                        self.own_epochs.remove(c);
                    }
                    None => self.own_epochs.clear(),
                }
                self.purged(conv.as_deref());
                return None;
            }
            AccountReply::LogConvs { convs } => self.on_log_convs(convs, &mut out),
            AccountReply::LogJoined { conv } => {
                if let Some(at) = self.join_asks.iter().position(|c| c == conv) {
                    self.join_asks.remove(at);
                }
                out.extend(self.fetch(conv))
            }
            AccountReply::LogJoinedMany { joined, refused } => {
                out.extend(self.on_joined_many(joined, refused))
            }
            AccountReply::ChainPage {
                conv,
                entries,
                more,
                owed,
                skipped,
                upto,
                floor,
                window,
            } if self.on_chains(conv) => {
                out.extend(
                    self.on_chain_page(
                        conv, entries, *more, owed, *skipped, *upto, *floor, *window,
                    ),
                );
                out.extend(self.flush());
            }
            AccountReply::WrapsPage { conv, keys, served } if self.on_chains(conv) => {
                out.extend(self.on_wraps_page(conv, keys, *served));
                out.extend(self.advance(conv));
                self.drain(&mut out, &mut events);
                out.extend(self.flush());
                out.extend(self.answer());
            }
            AccountReply::ChainStored { conv, behind, .. } if self.on_chains(conv) => {
                // A gk chain's one frame, or a `ChainPut`: one ask of a writer is out at once
                let gk = self.writers.get(conv).map(|w| w.out()) == Some(Some("EpochChainStart"));
                let what = if gk { "EpochChainStart" } else { "ChainPut" };
                self.on_chain_stored(conv, *behind, what, &mut out, &mut events);
                out.extend(self.advance(conv));
                out.extend(self.flush());
                out.extend(self.answer());
            }
            AccountReply::ChainRekey {
                conv,
                new_chain,
                missing,
                gone,
            } if self.on_chains(conv) => {
                self.on_chain_rekey(conv, *new_chain, missing, gone, &mut events);
                out.extend(self.advance(conv));
                out.extend(self.flush());
            }
            AccountReply::LogMemberIdsFound { conv, ids, more } if self.on_chains(conv) => {
                self.on_member_ids(conv, ids, *more);
                out.extend(self.advance(conv));
            }
            AccountReply::OwnChains {
                conv,
                newest,
                chains,
                more,
            } if self.on_chains(conv) => {
                self.on_own_chains(conv, *newest, chains, *more);
                out.extend(self.advance(conv));
                out.extend(self.flush());
                out.extend(self.answer());
            }
            AccountReply::OwnBuckets {
                conv,
                buckets,
                more,
            } if self.on_chains(conv) => {
                self.on_own_buckets(conv, buckets, *more);
                out.extend(self.advance(conv));
            }
            AccountReply::BucketLists { conv, lists } if self.on_chains(conv) => {
                self.on_bucket_lists(conv, lists);
                out.extend(self.advance(conv));
            }
            AccountReply::OwnChainRows {
                conv,
                chain,
                seals,
                direct,
                links,
                more,
            } if self.on_chains(conv) => {
                self.on_own_rows(conv, *chain, seals, direct, links, *more);
                out.extend(self.advance(conv));
            }
            AccountReply::Wraps { conv, wraps } => {
                self.on_wraps(conv, wraps, &mut out, &mut events)
            }
            AccountReply::LogKeysFound { keys } => {
                self.on_log_keys_found(keys, &mut out, &mut events)
            }
            AccountReply::LogPage {
                conv,
                entries,
                more,
                owed,
            } => self.on_log_page(conv, entries, more, owed, &mut out, &mut events),
            AccountReply::LogAppended { conv, seq, .. } => {
                self.on_log_appended(conv, seq, &mut out, &mut events)
            }
            AccountReply::LogRekey { conv } => self.on_log_rekey(conv, &mut out, &mut events),
            AccountReply::LogMembersFound { conv, members } => {
                let mut list = self.learn(members, &mut out, &mut events);
                list.push(self.me);
                self.members.insert(conv.clone(), list);
                self.asked_members.remove(conv);
                out.extend(self.flush());
                out.extend(self.answer());
            }
            AccountReply::LogPending { conv, joiners } => {
                self.on_log_pending(conv, joiners, &mut out)
            }
            AccountReply::LogNews { conv } => out.extend(self.read_news(conv)),
            _ => return None,
        }
        out.extend(self.publish_kem());
        out.extend(self.gk_go_on());
        let mut all = std::mem::take(&mut self.later);
        all.extend(events);
        Some((out, all))
    }
}

/// An account's book for `GroupKeying` (3d): its pins, when it first saw each, and the
/// counters, from the vault pages. Nothing is answered before the pins and pages are in.
impl GkPins for AccountSync {
    fn ready(&self) -> bool {
        self.pins_in() && self.gk.floors.pages_in() && self.gk.pins_timed
    }

    /// This account's own is its identity, never a pin (`learn` takes none for it): a writer
    /// blob, a joiner or a candidate for it under another key is not taken on its word.
    fn pin(&self, account: &[u8; 16]) -> Option<[u8; 32]> {
        if *account == self.me {
            return self
                .identity
                .public_key()
                .public_key_bytes()
                .try_into()
                .ok();
        }
        self.stored_pin(account)
    }

    /// The book's pins with their times; this account's own only where the book holds its
    /// identity (an rc of 1.14 pinned whatever key came first), as its identity alone has no
    /// time from which it stood.
    fn pin_then(&self, account: &[u8; 16], time: u64) -> PinThen {
        let pin = self
            .stored_pin(account)
            .filter(|p| *account != self.me || Some(*p) == self.pin(account));
        self.gk
            .floors
            .pin_then(account, pin.as_ref(), time)
            .unwrap_or(PinThen::Unknown)
    }

    fn seen(&self, account: &[u8; 16]) -> Option<Seen> {
        self.gk.floors.seen(account).ok().flatten()
    }

    fn pin_new(&mut self, account: [u8; 16], ik: [u8; 32], _now: u64) {
        if account == self.me || self.pins.get(&account).is_some() {
            return;
        }
        let Some(key) = crate::group_state::ik_serialized(&ik) else {
            return;
        };
        let (_, out) = self.check_peer(&account, "", &key);
        self.gk.send.extend(out);
    }

    fn raise(&mut self, account: [u8; 16], seen: Seen, rotation: bool) {
        self.gk.floors.raise_counter(account, seen, rotation);
    }
}

#[cfg(test)]
mod tests;
