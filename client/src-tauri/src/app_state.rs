use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8};
use std::sync::{Arc, PoisonError};

use ring::aead::LessSafeKey;
use tokio::sync::{mpsc, RwLock};

use l4f_audio::spatial::{Effect, Gains, Listener, Source};
use voipc_crypto::media_keys::MediaKeyRing;
use voipc_crypto::stores::SignalStores;
use voipc_crypto::ChannelKeying;
use voipc_protocol::types::*;

use crate::crypto::ChatArchive;

/// PTT key binding — stores the configured key/combination for push-to-talk.
/// Uses `std::sync::RwLock` (not tokio) so the global key listener thread can read it synchronously.
#[derive(Clone)]
pub struct PttBinding {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// JS `KeyboardEvent.code` of the main key, e.g. "Space", "KeyV", "ControlLeft".
    pub code: String,
}

impl Default for PttBinding {
    fn default() -> Self {
        Self {
            ctrl: false,
            alt: false,
            shift: false,
            code: crate::config::DEFAULT_PTT_KEY.into(),
        }
    }
}

/// Every open server connection, keyed by server id.
pub type Connections = HashMap<String, ActiveConnection>;

/// What a voice-scoped command answers when no server holds voice.
pub const NOT_IN_VOICE: &str = "Not in a voice channel";

/// Application state managed by Tauri.
pub struct AppState {
    /// Keyed by the exact `address` the front end passed to `connect`, never
    /// re-normalised: later commands name the server by that same string.
    pub connections: RwLock<Connections>,
    /// Held from a capture's start or stop until its thread has really
    /// finished — the microphone's and the screen's, one each. A stop waits up
    /// to 2 s for the device to close, and it waits on this, not on
    /// `connections`: under that lock the wait stalled every command, the SDK
    /// and the push-to-talk release behind it (H4-07). A start takes the same
    /// gate, so it never reopens a device whose old thread is still closing.
    /// Order: a gate first, then `connections`.
    pub mic_gate: tokio::sync::Mutex<()>,
    pub share_gate: tokio::sync::Mutex<()>,
    /// What the voice mixer plays, for the microphone's echo canceller.
    #[cfg(not(target_os = "android"))]
    pub echo_reference: Arc<l4f_audio::echo::EchoReference>,
    /// The server whose voice channel we are in, if any.
    ///
    /// Stored, not derived from which connection has a channel other than 0:
    /// while voice moves from one server to another, the one we are leaving
    /// keeps its channel id until its server confirms the leave, and for that
    /// round trip two connections would claim it. The latest confirmation wins
    /// — see `network::claim_voice`.
    pub voice_server: std::sync::Mutex<Option<String>>,
    /// One lock per server id, held for the whole of `connect_to_server` so
    /// concurrent connects to one server (reconnect loop vs. manual) run one
    /// after the other — and one server's ten-second timeout never holds up
    /// another's. ponytail: entries are never removed; one per server id this
    /// session ever connected to.
    pub connect_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Sessions with accounts between one connection and the next, by server and by the
    /// account signed in there (`voipc_crypto::KeptSessions`). Memory only.
    pub kept_sessions: std::sync::Mutex<HashMap<(String, [u8; 16]), voipc_crypto::KeptSessions>>,
    /// The same for their pins (`voipc_crypto::sync::KeptPins`): a reconnect reads again only
    /// the pages whose generation moved. Memory only.
    pub kept_pins: std::sync::Mutex<HashMap<(String, [u8; 16]), voipc_crypto::sync::KeptPins>>,
    /// The same for their group key floors (`voipc_crypto::sync::KeptGkFloors`). Memory only.
    pub kept_gk: std::sync::Mutex<HashMap<(String, [u8; 16]), voipc_crypto::sync::KeptGkFloors>>,
    /// `gk_local.bin`: what this device keeps of the group key, per relay and account.
    pub gk_local: crate::gk_local::Store,
    /// Accounts whose password was reset with the recovery key, by server and name: their
    /// seat keys rotate at the next sign-in that reaches the group key (plan 3e).
    pub gk_rotate: std::sync::Mutex<HashSet<(String, String)>>,
    /// On mobile data, as the front end last said (`commands::set_metered`).
    pub metered: AtomicBool,
    /// A move from Discord: a bot's token in RAM and the run it drives, by server id.
    #[cfg(not(target_os = "android"))]
    pub import: Arc<crate::import::ImportHub>,
    /// Sign-ins waiting for the person to type a code, by server id.
    pub totp_answers:
        std::sync::Mutex<HashMap<String, tokio::sync::oneshot::Sender<crate::account::TotpAnswer>>>,
    /// Sign-ins through a provider waiting for the person to choose, by server id.
    pub provider_answers: std::sync::Mutex<
        HashMap<String, tokio::sync::oneshot::Sender<crate::account::ProviderAnswer>>,
    >,
    pub chat: RwLock<ChatState>,
    // ── Settings every connection shares ──
    // One user, one microphone, one pair of ears: each connection holds a
    // clone of these (like `input_gain`), so a setter writes one place and
    // whichever connection has voice reads it.
    pub is_muted: Arc<AtomicBool>,
    pub is_deafened: Arc<AtomicBool>,
    /// Master output volume as f32 bits.
    pub master_volume: Arc<AtomicU32>,
    /// The volume of a watched share's sound as f32 bits (0.0-2.0, 1.0 = as sent; row 5.7):
    /// its own, never the sharer's voice volume. The page remembers it on this device and sets
    /// it (`network::mixer::set_share_volume`).
    pub share_volume: Arc<AtomicU32>,
    /// Where each share's sound stands as this device plays it (row 5.6,
    /// `network::mixer::share_sound_offset`).
    pub share_sound_clock: Arc<crate::network::mixer::ShareSoundClock>,
    /// 0 = PTT, 1 = VAD, 2 = Always On (see `VoiceMode`).
    pub voice_mode: Arc<AtomicU8>,
    /// VAD threshold in dB.
    pub vad_threshold_db: Arc<AtomicI32>,
    pub noise_suppression: Arc<AtomicBool>,
    /// PTT binding shared with the global key listener (std RwLock for sync access).
    pub ptt_binding: Arc<std::sync::RwLock<PttBinding>>,
    /// When true, for combo bindings (e.g. Ctrl+Space), PTT stays active as long as the
    /// modifier is held — releasing the trigger key alone doesn't stop PTT.
    /// When false, releasing the trigger key immediately stops PTT.
    pub ptt_hold_mode: Arc<AtomicBool>,
    /// Optional global hotkeys: toggle mute / toggle deafen (None = unbound).
    pub mute_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
    pub deafen_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
    /// Persistent user configuration (std Mutex — config saves are fast sync ops).
    pub config: std::sync::Mutex<crate::config::AppConfig>,
    /// The settings-panel mic test.
    pub mic_test: crate::device_tests::TestRun,
    /// The output test (first-run setup).
    pub output_test: crate::device_tests::TestRun,
    /// Capture-side mic gain as f32 bits (1.0 = unity), applied in the
    /// audio callback of both the voice capture and the mic test.
    pub input_gain: Arc<AtomicU32>,
    /// Our own microphone's lane, packed so the capture thread can read it
    /// without a lock: `effect | muffle << 8 | reverb << 16 | water << 24`.
    ///
    /// Independent of every incoming lane, exactly as an incoming lane is
    /// independent of the others. You can go out through a cave while hearing
    /// everyone dry, or the other way round.
    pub sender_lane: Arc<AtomicU32>,
    /// Who is holding the microphone open: the user's own push-to-talk, and a
    /// game pressing it for them because they pressed their in-game radio key.
    ///
    /// Two flags rather than one, because either one releasing must not cut
    /// the other off mid-word: a mod that sends `transmit: false` while the
    /// user is holding their key would otherwise be a way to silence them, and
    /// a user who lets go would otherwise cut their own radio transmission.
    /// Mute still beats both — that check lives in `start_capture`.
    pub ptt_user: Arc<AtomicBool>,
    pub ptt_sdk: Arc<AtomicBool>,
    /// The game currently driving positions over the SDK socket, by name.
    /// `get_sdk_status` reads it, so Settings opened after the game connected
    /// still shows it (the `sdk-status` event alone would have been missed).
    pub sdk_game: Arc<std::sync::Mutex<Option<String>>>,
    /// Fan-out to every open SDK socket. It lives here rather than on the
    /// connection because the listener outlives connections: a socket
    /// subscribes once and keeps receiving across a reconnect.
    pub sdk_events: tokio::sync::broadcast::Sender<SdkEvent>,
    /// Bumped by every voice move the user makes themselves (`join_channel`
    /// outside text). A game socket notes it at its `hello`; once it moved,
    /// that socket may no longer move the user back (docs/SDK.md, `player_left`).
    pub user_moved: AtomicU64,
    /// Where a game last placed the user (server, channel) and `user_moved` at
    /// that moment, from any socket's `hello`. Shared by every socket, so the
    /// user's own move binds a game's new socket too, not only the one that
    /// saw it (S-030).
    pub sdk_placed: std::sync::Mutex<Option<(u64, (String, u32))>>,
    /// The last game `hello` taken, from any socket: one a second for the
    /// whole app, so a game cannot get round the limit with more sockets
    /// (S-037).
    pub sdk_last_hello: std::sync::Mutex<Option<tokio::time::Instant>>,
    /// Why the SDK listener could not bind, for Settings; None while it listens.
    pub sdk_listen_error: Arc<std::sync::Mutex<Option<String>>>,
}

/// What the game SDK pushes to a connected mod, fanned out from wherever it
/// happens: the datagram receiver, the capture task, the mute toggles.
#[derive(Debug, Clone)]
pub enum SdkEvent {
    Talk {
        user_id: UserId,
        speaking: bool,
    },
    Muted {
        user_id: UserId,
        muted: bool,
    },
    Deafened {
        user_id: UserId,
        deafened: bool,
    },
    /// The server refused something (a channel join, most importantly), so a
    /// mod waiting for its `hello` to complete learns why. Names the server,
    /// because a refusal from any other connection is not about that join.
    ChannelError {
        server: String,
        reason: String,
    },
    /// How much of a placement the user will actually hear changed: the
    /// channel's mode, or their own *Hear people where they stand* setting.
    /// Sent as a partial `state` message, because it is the same field a
    /// `hello` reply carries and mods are told to read it there.
    Proximity {
        mode: ProximityMode,
    },
    /// No game drives this channel any more — the user moved, or the
    /// integration was switched off. Every socket drops the user id it was
    /// pushing edges against, so a mod cannot go on watching who speaks in a
    /// channel the user walked into without it.
    Detached,
    /// The user's channel changed while no game was driving it. A socket the
    /// user walked away from checks whether they are back (`returned`).
    Moved,
}

impl AppState {
    /// What accounts kept here goes: a person's leave, or a device forgotten.
    pub fn forget_kept(&self, server: &str) {
        self.kept_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(kept_on, _), _| kept_on != server);
        self.kept_pins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(kept_on, _), _| kept_on != server);
        self.kept_gk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(kept_on, _), _| kept_on != server);
    }

    pub fn new() -> Self {
        let state = Self {
            connections: RwLock::new(HashMap::new()),
            mic_gate: tokio::sync::Mutex::new(()),
            share_gate: tokio::sync::Mutex::new(()),
            #[cfg(not(target_os = "android"))]
            echo_reference: Arc::default(),
            voice_server: std::sync::Mutex::new(None),
            connect_locks: std::sync::Mutex::new(HashMap::new()),
            kept_sessions: std::sync::Mutex::new(HashMap::new()),
            kept_pins: std::sync::Mutex::new(HashMap::new()),
            kept_gk: std::sync::Mutex::new(HashMap::new()),
            gk_local: crate::gk_local::Store::new(None),
            gk_rotate: std::sync::Mutex::new(HashSet::new()),
            metered: AtomicBool::new(false),
            #[cfg(not(target_os = "android"))]
            import: Arc::default(),
            totp_answers: std::sync::Mutex::new(HashMap::new()),
            provider_answers: std::sync::Mutex::new(HashMap::new()),
            chat: RwLock::new(ChatState::default()),
            is_muted: Arc::new(AtomicBool::new(false)),
            is_deafened: Arc::new(AtomicBool::new(false)),
            master_volume: Arc::new(AtomicU32::new(0)),
            share_volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            share_sound_clock: Arc::default(),
            voice_mode: Arc::new(AtomicU8::new(0)),
            vad_threshold_db: Arc::new(AtomicI32::new(0)),
            noise_suppression: Arc::new(AtomicBool::new(false)),
            ptt_binding: Arc::new(std::sync::RwLock::new(PttBinding::default())),
            ptt_hold_mode: Arc::new(AtomicBool::new(true)),
            mute_binding: Arc::new(std::sync::RwLock::new(None)),
            deafen_binding: Arc::new(std::sync::RwLock::new(None)),
            config: std::sync::Mutex::new(crate::config::AppConfig::default()),
            mic_test: Default::default(),
            output_test: Default::default(),
            input_gain: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            sender_lane: Arc::new(AtomicU32::new(0)),
            ptt_user: Arc::new(AtomicBool::new(false)),
            ptt_sdk: Arc::new(AtomicBool::new(false)),
            sdk_game: Arc::new(std::sync::Mutex::new(None)),
            // Enough for a burst of talk edges; a lagging socket skips ahead
            sdk_events: tokio::sync::broadcast::channel(64).0,
            user_moved: AtomicU64::new(0),
            sdk_placed: std::sync::Mutex::new(None),
            sdk_last_hello: std::sync::Mutex::new(None),
            sdk_listen_error: Arc::new(std::sync::Mutex::new(None)),
        };
        state.seed_shared(&crate::config::AppConfig::default());
        state
    }

    /// Point the settings every connection shares at `s`: at startup from the
    /// config, and again when the user resets it. They used to be seeded per
    /// connect; nothing re-reads them there any more.
    pub fn seed_shared(&self, s: &crate::config::AppConfig) {
        use std::sync::atomic::Ordering::Relaxed;
        self.is_muted.store(s.muted, Relaxed);
        self.is_deafened.store(s.deafened, Relaxed);
        self.master_volume.store(s.volume.to_bits(), Relaxed);
        self.voice_mode
            .store(VoiceMode::from_str(&s.voice_mode) as u8, Relaxed);
        self.vad_threshold_db
            .store(s.vad_threshold_db as i32, Relaxed);
        self.noise_suppression.store(s.noise_suppression, Relaxed);
    }

    /// Publish to the SDK sockets. Nobody listening is the normal case.
    pub fn sdk_event(&self, event: SdkEvent) {
        let _ = self.sdk_events.send(event);
    }

    /// The server we are in voice on, if any.
    pub fn voice_id(&self) -> Option<String> {
        self.voice_server
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The persisted config, whoever poisoned the mutex.
    ///
    /// One panic anywhere under this lock makes every later `lock()` return
    /// `Err` — and this one is taken by every settings write, by the SDK
    /// listener once a second, and on every `hello`. Unwrapping there turns one
    /// panic into an app that can no longer save a setting or answer a mod.
    /// `AppConfig` is a plain struct with no invariant a panic could have left
    /// half-broken, so recovering is the right answer, and it is the one every
    /// other mutex in this crate already gives.
    pub fn config(&self) -> std::sync::MutexGuard<'_, crate::config::AppConfig> {
        self.config.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The connection to one server, for a command that names it.
pub fn conn<'a>(map: &'a Connections, server: &str) -> Result<&'a ActiveConnection, String> {
    map.get(server)
        .ok_or_else(|| format!("Not connected to {server}"))
}

/// The connection we are in voice on, for a command that acts on the call
/// rather than on a server.
pub fn voice<'a>(state: &AppState, map: &'a Connections) -> Result<&'a ActiveConnection, String> {
    state
        .voice_id()
        .and_then(|id| map.get(&id))
        .ok_or_else(|| NOT_IN_VOICE.to_string())
}

pub fn voice_mut<'a>(
    state: &AppState,
    map: &'a mut Connections,
) -> Result<&'a mut ActiveConnection, String> {
    state
        .voice_id()
        .and_then(|id| map.get_mut(&id))
        .ok_or_else(|| NOT_IN_VOICE.to_string())
}

/// A message waiting for encryption to become available.
pub struct PendingMessage {
    /// Channel message (channel_id) or direct message (target_user_id).
    pub target: PendingTarget,
    /// The id this message was shown under locally. Kept so the copy that
    /// eventually goes out carries the same one every receiver will file it by.
    /// Empty for a direct message, which needs no id (DMs are never shared).
    pub id: String,
    /// The plaintext message content.
    pub content: String,
    /// The destruction timer this message was written under, in seconds.
    ///
    /// Kept with the message rather than read again when the queue drains: the
    /// timer belongs to what the user wrote, and a channel whose policy changed
    /// while their message sat here must not silently rewrite it.
    pub ttl_secs: Option<u32>,
    /// What it answers and the thread it belongs to; kept for the same reason.
    pub extras: crate::crypto::Extras,
    /// When the message was queued (for timeout/cleanup).
    pub queued_at: std::time::Instant,
}

impl PendingMessage {
    /// A direct message or a poke for `user_id` that can still go.
    pub fn fresh_for(&self, user_id: u32) -> bool {
        let theirs = matches!(
            self.target,
            PendingTarget::Direct { target_user_id } | PendingTarget::Poke { target_user_id }
                if target_user_id == user_id
        );
        theirs && self.queued_at.elapsed().as_secs() < 60
    }
}

/// Target of a pending (queued) message.
pub enum PendingTarget {
    /// Channel message — waiting for sender key distribution.
    Channel { channel_id: u32 },
    /// Direct message — waiting for pairwise Signal session.
    Direct { target_user_id: u32 },
    /// A poke, the same: on the live path nothing opens a session with someone before
    /// there is something to say to them.
    Poke { target_user_id: u32 },
}

/// E2E encryption state using Signal Protocol.
#[derive(Default)]
pub struct SignalState {
    /// Signal Protocol stores (identity, pre-keys, sessions, sender keys).
    pub stores: Option<SignalStores>,
    /// Whether Signal state has been initialized.
    pub initialized: bool,
    /// Our own user_id (set after authentication).
    pub own_user_id: Option<u32>,
    /// Users we've requested prekey bundles for but haven't established sessions with yet.
    pub pending_sessions: HashSet<u32>,
    /// Users we have established pairwise Signal sessions with.
    pub established_sessions: HashSet<u32>,
    /// Messages queued while waiting for encryption to be established.
    pub pending_messages: Vec<PendingMessage>,
    /// Who is in which channel, and which of them hold which of our keys.
    ///
    /// Shared with the browser build rather than written twice: see
    /// `voipc_crypto::ChannelKeying`.
    pub channels: ChannelKeying,
    /// Wakes the live path's task: it has key frames to send (`network::live_task`).
    pub live_wake: Arc<tokio::sync::Notify>,
    /// The new-member wait holds our direct messages, so a sealed ask would be refused:
    /// history is asked by the plain frames meanwhile.
    pub direct_held: bool,
    /// A channel list too long for one frame, until its last.
    pub channel_parts: ChannelListParts<voipc_protocol::types::ChannelInfo>,
    /// The group epoch key (protocol 26): this connection's groups (`gk_net`).
    pub gk: crate::gk_net::GkNet,
}

/// The frames a list too long for one comes in, and at the last of them the list. A relay can
/// say "more" for ever: past this many frames, about 19,000 channels, the rest is not kept.
const CHANNEL_LIST_FRAMES_MOST: usize = 64;

pub struct ChannelListParts<T> {
    channels: Vec<T>,
    frames: usize,
}

impl<T> Default for ChannelListParts<T> {
    fn default() -> Self {
        ChannelListParts {
            channels: Vec::new(),
            frames: 0,
        }
    }
}

impl<T> ChannelListParts<T> {
    pub fn take(&mut self, channels: Vec<T>, more: bool) -> Option<Vec<T>> {
        if self.frames < CHANNEL_LIST_FRAMES_MOST {
            self.frames += 1;
            self.channels.extend(channels);
        }
        if more {
            return None;
        }
        self.frames = 0;
        Some(std::mem::take(&mut self.channels))
    }
}

impl SignalState {
    /// A session with `user_id` that both ends hold came up: direct messages may use it.
    pub fn session_up(&mut self, user_id: u32) {
        self.established_sessions.insert(user_id);
        self.pending_sessions.remove(&user_id);
        self.channels.live_session_up(user_id);
    }
}

/// The stores and the keying, under one lock, on a thread that may block: libsignal's work
/// takes a moment, and a key job's frame some milliseconds. None: not initialized.
pub fn with_keys<T>(
    signal: &std::sync::Mutex<SignalState>,
    f: impl FnOnce(&mut SignalStores, &mut ChannelKeying) -> T,
) -> Option<T> {
    tokio::task::block_in_place(|| {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let SignalState {
            stores, channels, ..
        } = &mut *sig;
        stores.as_mut().map(|stores| f(stores, channels))
    })
}

/// `plaintext` for `to` over our pairwise session, under one lock: the
/// ciphertext and its Signal message type. libsignal's stores are async, so
/// this blocks the worker thread it runs on.
pub fn encrypt_pairwise(
    signal: &std::sync::Mutex<SignalState>,
    to: UserId,
    plaintext: &[u8],
) -> Result<(Vec<u8>, u8), String> {
    tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| e.to_string())?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or("E2E encryption not initialized")?;
        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::encrypt_message(
                stores, to, plaintext,
            ))
            .map_err(|e| e.to_string())
    })
}

/// `plaintext` for `channel_id` under our sender key, the same way.
pub fn encrypt_group(
    signal: &std::sync::Mutex<SignalState>,
    own: UserId,
    channel_id: ChannelId,
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| e.to_string())?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or("E2E encryption not initialized")?;
        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::group::encrypt_group_message(
                stores, own, channel_id, plaintext,
            ))
            .map_err(|e| e.to_string())
    })
}

/// Encrypted chat history state.
pub struct ChatState {
    /// In-memory chat data (authoritative during session).
    pub archive: ChatArchive,
    /// Derived AES-256-GCM key (set after password entry).
    pub sealing_key: Option<LessSafeKey>,
    /// PBKDF2 salt (loaded from file or generated fresh).
    pub salt: [u8; 32],
    /// Path to the encrypted history file.
    pub file_path: PathBuf,
    /// Whether there are unsaved changes.
    pub dirty: bool,
    /// Log read cursors that moved past what the front end has saved, by `memory_key`, each
    /// with the read it came from. The archive takes one only when the front end saved up
    /// to that read (`commit_reads`): on disk ahead of the posts it read, a crash between
    /// the two lost those posts on this device for good (Round C).
    pub pending_reads: HashMap<String, (u64, voipc_crypto::sync::LogMemory)>,
    /// The last read numbered (`log-read-upto`).
    pub read_gen: u64,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            archive: ChatArchive::default(),
            sealing_key: None,
            salt: [0u8; 32],
            file_path: PathBuf::new(),
            dirty: false,
            pending_reads: HashMap::new(),
            read_gen: 0,
        }
    }
}

impl ChatState {
    /// A read moved `key`'s cursors: held until the front end has saved what it read.
    /// The number the front end passes back when it has (`log-read-upto`).
    pub fn read_moved(&mut self, key: String, memory: voipc_crypto::sync::LogMemory) -> u64 {
        self.read_gen += 1;
        self.pending_reads.insert(key, (self.read_gen, memory));
        self.read_gen
    }

    /// The front end has saved every post read up to read `upto`: their cursors go to the
    /// archive. Whether any did.
    pub fn commit_reads(&mut self, upto: u64) -> bool {
        let done: Vec<String> = self
            .pending_reads
            .iter()
            .filter(|(_, (gen, _))| *gen <= upto)
            .map(|(k, _)| k.clone())
            .collect();
        for key in &done {
            if let Some((_, memory)) = self.pending_reads.remove(key) {
                self.archive.cursors.insert(key.clone(), memory);
            }
        }
        !done.is_empty()
    }

    /// What a session under `key` goes on from: the newest, saved or not.
    pub fn log_memory(&self, key: &str) -> voipc_crypto::sync::LogMemory {
        self.pending_reads
            .get(key)
            .map(|(_, m)| m)
            .or_else(|| self.archive.cursors.get(key))
            .cloned()
            .unwrap_or_default()
    }
}

/// State of an active server connection.
pub struct ActiveConnection {
    pub user_id: UserId,
    pub username: String,
    /// The server id: the `host:port` we connected to, exactly as the front
    /// end passed it, and this connection's key in `AppState::connections`.
    /// The game SDK checks a mod's expectation against it before letting the
    /// game drive the mix.
    pub server_address: String,
    pub session_id: SessionId,
    /// Shared with `AppState` and every other connection.
    pub is_muted: Arc<AtomicBool>,
    pub is_deafened: Arc<AtomicBool>,
    /// This connection's E2E state. Per connection because every key in it is
    /// a per-server id: user 5 here and user 5 on another server are two
    /// people, and one store would pin the first one's identity on both.
    pub signal: Arc<std::sync::Mutex<SignalState>>,
    /// This is the voice connection (`AppState::voice_server`). The mixer
    /// reads it to decide whether to hold a playback stream at all.
    pub is_voice: Arc<AtomicBool>,
    /// When we last asked this server for a voice seat (epoch ms, 0 = never):
    /// a join, a voice channel's creation, an accepted invite, a game's
    /// `hello`. Only such an ask lets this server take voice (network.rs
    /// `take_voice_ask`).
    pub voice_asked_at: Arc<crate::network::VoiceAsks>,
    /// Sender for control messages (framed, onto the control stream).
    pub tcp_tx: crate::network::ControlTx,
    /// The relay account this connection signed in with; `None` for a guest.
    pub account: Option<Arc<crate::account::AccountLink>>,
    /// Whether a guest's switch counts here. An account's session keeps its own.
    pub guest_may_share: bool,
    /// This connection's file transfers (`files.rs`).
    pub files: Arc<crate::files::Files>,
    /// Sender for voice packets (QUIC datagrams, or the TCP fallback's datagram lane).
    pub voice_tx: mpsc::Sender<Vec<u8>>,
    /// Sender for video fragments (one QUIC stream per frame, or the TCP fallback).
    pub video_tx: mpsc::Sender<Vec<u8>>,
    /// Sender for screen share audio packets (like voice).
    pub screen_audio_tx: mpsc::Sender<Vec<u8>>,
    /// What carries the session (QUIC, or the TCP fallback); closed
    /// explicitly on disconnect.
    pub conn: crate::transport::Conn,
    /// Join handles for cleanup on disconnect.
    pub tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Flag to signal the capture+encode loop to stop.
    pub transmitting: Arc<AtomicBool>,
    /// Handle to the capture+encode task (only active while PTT held).
    pub capture_task: Option<tokio::task::JoinHandle<()>>,
    /// Voice packet sequence counter — persists across PTT presses so the
    /// AES-GCM nonce (session_id ‖ sequence) is never reused under the
    /// channel key and receivers never see a backwards jump.
    pub voice_sequence: Arc<AtomicU32>,
    /// Voice frames played / concealed (jitter-buffer loss) — for the quality indicator.
    pub voice_frames_played: Arc<AtomicU32>,
    pub voice_frames_lost: Arc<AtomicU32>,
    /// What the connection bars show: voice lanes' frames, concealed and lost.
    pub voice_quality: Arc<crate::network::VoiceQuality>,
    /// Output device override read by the mixer when rebuilding playback.
    pub output_device_live: Arc<std::sync::Mutex<Option<String>>>,
    /// Set to make the mixer (re)build the playback stream — by the cpal
    /// error callback on device failure, or after an output device change.
    pub playback_restart: Arc<AtomicBool>,
    // ── Screen share state ──
    /// Whether this client is currently screen sharing.
    pub is_screen_sharing: bool,
    /// Codec of our own share, taken from the config when it starts. Fixed for
    /// the share's life, so a source switch re-uses it and the viewers who were
    /// told this codec on watch stay correct.
    pub screen_share_codec: VideoCodec,
    /// Handle to the screen capture task (when sharing).
    pub screen_capture_task: Option<tokio::task::JoinHandle<()>>,
    /// Active capture session (keeps screen capture alive while sharing).
    pub capture_session: Option<crate::screenshare::CaptureSession>,
    /// The screen share's handles every task of this connection shares (`ShareHandles`).
    pub screen: ShareHandles,
    /// The cameras we watch on this connection (`network/camera_view.rs`).
    pub cameras: Arc<crate::network::camera_view::CameraView>,
    /// Our own camera on this connection (`network/camera.rs`).
    pub camera: Arc<crate::network::camera::OwnCamera>,
    /// Current channel's media encryption key (shared with capture/receive tasks).
    /// Updated when the user joins a channel or receives a new media key.
    pub current_media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    /// Current channel ID — tracked for AAD construction in media encryption.
    pub current_channel_id: Arc<AtomicU32>,
    // ── Voice activation state ──
    /// Voice mode: 0 = PTT, 1 = VAD, 2 = Always On. Shared with capture task
    /// and with `AppState`.
    pub voice_mode: Arc<AtomicU8>,
    /// VAD threshold in dB, stored as i32 (e.g. -40). Shared with capture task
    /// and with `AppState`.
    pub vad_threshold_db: Arc<AtomicI32>,
    /// Current audio input level in dB × 100 (fixed-point). Updated by capture task.
    pub current_audio_level: Arc<AtomicI32>,
    // ── Noise suppression ──
    /// Whether noise suppression is enabled. Shared with capture task and
    /// with `AppState`.
    pub noise_suppression: Arc<AtomicBool>,
    // ── Per-user volume ──
    /// Per-user volume multiplier (0.0 = muted, 1.0 = default, 2.0 = max).
    pub user_volumes: Arc<std::sync::Mutex<HashMap<u32, f32>>>,
    // ── Per-user effect the *listener* chose ──
    /// How we hear one other user: the same four controls our own microphone
    /// has. Keyed like `user_volumes`, and — like it — per connection and never
    /// persisted, because a user id is a session id and the next connection
    /// hands it to somebody else.
    ///
    /// Deliberately not stored in `spatial.sources`: the game SDK replaces
    /// that map wholesale on every update, and clearing a room would wipe it.
    pub user_fx: Arc<std::sync::Mutex<HashMap<u32, LaneFx>>>,
    /// Each source's level last frame, for the mixer's meters. Rebuilt every
    /// frame rather than updated in place, so a source that goes away cannot
    /// leave its meter lit.
    pub source_levels: Arc<std::sync::Mutex<HashMap<u32, f32>>>,
    // ── Proximity chat ──
    /// Where everyone stands, and how the mixer should render them.
    pub spatial: Arc<std::sync::Mutex<SpatialState>>,
    /// The channel list as last received, so the backend can resolve a
    /// channel's proximity mode (and, for the game SDK, a channel by name)
    /// without asking the UI.
    pub channels: Arc<std::sync::Mutex<Vec<ChannelInfo>>>,
}

impl ActiveConnection {
    /// Whether the switch to share history counts on this connection.
    pub fn may_share(&self) -> bool {
        self.account
            .as_ref()
            .map_or(self.guest_may_share, |link| link.session().may_share())
    }
}

pub use voipc_game::{Motion, MAX_GLIDE, MIN_GLIDE};

/// The audio engine's copy of a channel's proximity mode.
fn audio_mode(mode: ProximityMode) -> l4f_audio::spatial::Mode {
    match mode {
        ProximityMode::Off => l4f_audio::spatial::Mode::Off,
        ProximityMode::TwoD => l4f_audio::spatial::Mode::TwoD,
        ProximityMode::ThreeD => l4f_audio::spatial::Mode::ThreeD,
    }
}

/// Everything the mixer needs to render voices positionally.
///
/// Positions are local state: the room UI and the game SDK both write here,
/// and only the room's "sync my position" puts anything on the wire.
pub struct SpatialState {
    /// The current channel's mode. Off disables everything below.
    pub mode: ProximityMode,
    /// User setting: spatial audio may be switched off per client.
    pub enabled: bool,
    /// User setting: does a screen share's audio follow its sharer's position
    /// or stay centred?
    pub screen_audio_spatial: bool,
    /// The room a game says the listener is standing in, 0–10 each. While it
    /// drives, every incoming lane is rendered through this instead of through
    /// its own reverb and water.
    pub sdk_reverb: u8,
    pub sdk_underwater: u8,
    /// A game is driving positions. Members it does not list are silent
    /// (distance culling), and the room view stops accepting drags.
    pub sdk_active: bool,
    /// The channel the game said hello for. Leaving it must disarm the SDK:
    /// its player ids belong to that room, and culling by them everywhere else
    /// would silence the whole channel we moved to.
    pub sdk_channel: Option<ChannelId>,
    /// Broadcasting our own position, and accepting the other members'.
    pub sync: bool,
    /// A game is feeding us only our *own* position, and we are beaconing it
    /// to the channel — the mode for games whose client cannot see where the
    /// other players are. It turns `sync` on, which is the one thing here that
    /// puts anything on the wire, so it is refused unless the user allowed it.
    pub beacon: bool,
    /// What the user's own *Sync my position* switch said before a game turned
    /// beaconing on, so closing the game hands their setting straight back
    /// rather than leaving them broadcasting.
    pub user_sync: bool,
    /// Our position moved since the last beacon. The beacon task sends at most
    /// ten times a second, so a drag cannot outrun the server's budget.
    pub dirty: bool,
    /// Our own pose.
    pub listener: Listener,
    /// Where each other user is, keyed by user_id (== session_id, the id the
    /// media packets carry), like `user_volumes`.
    pub sources: HashMap<u32, Source>,
    /// Extra renders of the same voice, keyed the same way: one person heard
    /// more than once at the same moment. Somebody on the phone to you *and*
    /// standing across the room is two renders of one Opus stream — the phone
    /// in one ear, their actual voice where they are standing.
    ///
    /// A sibling map rather than a field on `Source`, so the three other
    /// writers of `sources` (the room view's drags, position beacons, a user
    /// leaving) stay exactly as they were: only a game ever sets these.
    pub layers: HashMap<u32, Vec<Source>>,
    /// The settings panel's spatial test, while it runs.
    pub test: Option<SpatialTest>,
    /// Glides for the SDK's placements, keyed like `sources`. A source without
    /// one renders where `sources` says it is.
    pub motion: HashMap<u32, Motion>,
    pub listener_motion: Option<Motion>,
    /// When the last SDK update arrived, for the observed update rate.
    pub last_update: Option<std::time::Instant>,
}

/// A synthetic voice orbiting the listener, mixed by `voice_mixer_task` like
/// any other source, so what the user hears is what proximity chat does.
///
/// It carries its own mode (the button they pressed), runs in any channel, and
/// is always rendered relative to the default listener — the test is about the
/// headphones, not about where they dragged themselves in the room.
impl SpatialTest {
    /// What the mixer applies to this frame: the stereo gains it ramps to, and
    /// the low-pass coefficient. Always relative to the default listener, and
    /// flat when the user has spatial audio switched off, so toggling it while
    /// the test runs is the A/B comparison.
    pub fn frame_target(
        &self,
        spatial_enabled: bool,
        master: f32,
        elapsed_secs: f32,
    ) -> ((f32, f32), f32) {
        let source = l4f_audio::spatial::test_source(audio_mode(self.mode), elapsed_secs);
        let g = if spatial_enabled {
            l4f_audio::spatial::gains(audio_mode(self.mode), &Listener::default(), Some(&source))
        } else {
            l4f_audio::spatial::FLAT
        };
        // Stopping: one frame ramped to silence, then the test is dropped
        let target = if self.stopping {
            (0.0, 0.0)
        } else {
            (g.l * master, g.r * master)
        };
        (target, g.lp_a)
    }
}

pub struct SpatialTest {
    pub mode: ProximityMode,
    pub started: std::time::Instant,
    /// Samples rendered so far: the generator's phase. Survives a mode switch,
    /// so switching 2D↔3D does not click.
    pub sample: u64,
    /// Stopping: the mixer ramps this source to silence over one frame, then
    /// drops it. A hard cut would click.
    pub stopping: bool,
    pub mix: l4f_audio::mixer::SourceMixState,
}

impl Default for SpatialState {
    fn default() -> Self {
        Self {
            mode: ProximityMode::Off,
            enabled: true,
            screen_audio_spatial: true,
            sdk_reverb: 0,
            sdk_underwater: 0,
            sdk_active: false,
            sdk_channel: None,
            sync: false,
            beacon: false,
            user_sync: false,
            dirty: false,
            listener: Listener::default(),
            sources: HashMap::new(),
            layers: HashMap::new(),
            test: None,
            motion: HashMap::new(),
            listener_motion: None,
            last_update: None,
        }
    }
}

impl SpatialState {
    /// Whether any spatial rendering happens at all right now.
    pub fn active(&self) -> bool {
        self.mode != ProximityMode::Off && self.enabled
    }

    /// Gains for one mixer source key (voice or screen audio), as of `now`.
    ///
    /// The single place a glide is read: the SDK's targets stay in `sources`
    /// and `listener`, so every other writer (room drags, position beacons)
    /// keeps snapping the way it always did.
    pub fn gains_for(&self, key: u32, screen_audio: bool, now: std::time::Instant) -> Gains {
        // A viewer who wants a share centred gets it centred, whatever else is
        // going on. This one really is a placement preference and nothing else.
        if screen_audio && !self.screen_audio_spatial {
            return l4f_audio::spatial::FLAT;
        }
        match self.sources.get(&key) {
            Some(src) => {
                // Only the base render glides: a layer is not a claim about a
                // place in the world, and the mixer ramps its gains across the
                // frame anyway. bernd: give layers their own motion map if
                // a mod ever moves one fast enough to hear it step.
                let placed = match self.motion.get(&key) {
                    // A direct source has no position to interpolate
                    Some(m) if !src.direct => Source {
                        pos: m.pos_at(now),
                        ..*src
                    },
                    _ => *src,
                };
                self.render_gains(&placed, now)
            }
            // A game lists everyone who should be audible; anyone else is out
            // of range. Without a game, an unplaced user just sounds flat.
            None if self.sdk_active => l4f_audio::spatial::SILENT,
            None => l4f_audio::spatial::FLAT,
        }
    }

    /// The extra renders a game asked for on one voice, if any.
    pub fn layers_for(&self, key: u32) -> &[Source] {
        self.layers.get(&key).map_or(&[], |v| v.as_slice())
    }

    /// Gains for one placement, wherever it came from: the base render or a
    /// layer. The listener's own glide is read here, the source's by the
    /// caller.
    pub fn render_gains(&self, src: &Source, now: std::time::Instant) -> Gains {
        let g = if self.active() {
            let listener = match &self.listener_motion {
                Some(m) => Listener {
                    pos: m.pos_at(now),
                    fwd: m.fwd_at(now),
                },
                None => self.listener,
            };
            l4f_audio::spatial::gains(audio_mode(self.mode), &listener, Some(src))
        } else if src.direct {
            // Exactly what `gains` does for a direct source, minus nothing:
            // a radio is not coming from a place, so a wall is not in its way.
            Gains {
                l: src.volume,
                r: src.volume,
                lp_a: 1.0,
            }
        } else {
            // No geometry — the channel is not positional, or the user turned
            // placement off. That takes away *direction and distance*, which
            // is what those two settings are about. It must not take away the
            // game's own judgements: `volume`, `muffle`, and above all "this
            // player is not in earshot", which a game states by leaving them
            // out (handled by the caller). Returning FLAT for everyone made
            // unticking a checkbox in Settings a way to hear the whole map
            // through every wall, while `effect_for` went on playing radios.
            let level = src.volume * l4f_audio::spatial::muffle_cut(src.muffle);
            Gains {
                l: level,
                r: level,
                lp_a: l4f_audio::spatial::muffle_lp_a(src.muffle),
            }
        };
        l4f_audio::spatial::pan_gains(g, src.pan)
    }

    /// What a game is told in the `proximity` field: the channel's mode, or
    /// `Off` when the user has switched placement off for themselves. One
    /// definition, because the `hello` reply and the pushed update must not be
    /// able to disagree about it.
    pub fn proximity_for_sdk(&self) -> ProximityMode {
        if self.enabled {
            self.mode
        } else {
            ProximityMode::Off
        }
    }

    /// The effect chain a source is rendered through. Not gated on `active()`:
    /// a radio is a radio whether or not the channel is positional.
    pub fn effect_for(&self, key: u32) -> Effect {
        self.sources.get(&key).map_or(Effect::None, |s| s.fx)
    }

    /// The room a game has put the listener in, if one is driving. `None`
    /// leaves every lane to its own reverb and water. Deliberately not gated on
    /// [`active`](Self::active) — a cave is a cave whether or not the channel
    /// is positional.
    pub fn sdk_room(&self) -> Option<(u8, u8)> {
        if self.sdk_active {
            Some((self.sdk_underwater, self.sdk_reverb))
        } else {
            None
        }
    }

    /// Forget every placement (channel change, room reset, game disconnect).
    /// The settings panel's test is not a placement and keeps running.
    pub fn clear_positions(&mut self) {
        // A game that was beaconing for us stops beaconing: the user's own
        // switch decides again, exactly as it did before the game arrived.
        if self.beacon {
            self.beacon = false;
            self.sync = self.user_sync;
        }
        self.sources.clear();
        self.layers.clear();
        self.sdk_channel = None;
        self.listener = Listener::default();
        self.motion.clear();
        self.listener_motion = None;
        self.last_update = None;
        // Only the game's room, never the user's: a game that disconnected
        // underwater must not leave the mix filtered forever, and a channel
        // change must not throw away what the user set for themselves.
        self.sdk_reverb = 0;
        self.sdk_underwater = 0;
    }
}

/// One stream's share handles on a connection: every flag and counter its tasks share about
/// our share and the one we watch. Made once in `connect_to_server` and cloned whole into the
/// connection, its control reader (`ConnCtx`) and the tasks that take a handle of it, so no
/// task can hold a copy of its own (CLAUDE.md rule 7). A further stream kind gets its own set.
#[derive(Clone)]
pub struct ShareHandles {
    // ── Our share ──
    /// Flag to signal the capture task to stop.
    pub active: Arc<AtomicBool>,
    /// Keyframe requests (a viewer's, the relay's) the capture loop has not taken yet
    /// (`voipc_share::keys::Keys`, which tells the start's own apart).
    pub keyframe_requests: Arc<AtomicU32>,
    /// Epoch ms of the last frame-loss signal for our screen share (a
    /// viewer's report, our own path stats or local send backpressure); the
    /// encoder steps its bitrate/fps down while these keep coming. 0 = none.
    pub loss_ms: Arc<AtomicU64>,
    /// Recent viewer loss reports; only a majority of viewers steps the share
    /// down, so one flaky (or hostile) viewer cannot degrade it for everyone.
    pub loss_tally: Arc<std::sync::Mutex<LossTally>>,
    /// Epoch ms of the relay's last `ShareLinkSummary` that counted a viewer of our share
    /// dropped for or behind (protocol 28), 0 = none: one viewer's report steps the share
    /// down only with it (network/send.rs `reports_step_down`).
    pub link_ms: Arc<AtomicU64>,
    /// Our video frames written into the connection and not yet delivered: the bottom rung's
    /// yield to voice waits for them (row 4.3, `network::VideoInFlight`).
    pub video_in_flight: Arc<crate::network::VideoInFlight>,
    /// How many people watch our share, as the server last said. Capture can
    /// run with none (the sharer's own preview); nothing is encoded or sent then.
    pub viewers: Arc<AtomicU32>,
    /// The sharer's own preview is on screen: the capture task renders to it.
    pub preview: Arc<AtomicBool>,
    /// How wide the page shows that preview, in device pixels (0: not said): it is drawn no
    /// wider (`voipc_share::size::preview_size`).
    pub preview_width: Arc<AtomicU32>,
    /// Whether screen share audio is enabled (toggle for the sharer).
    pub audio_enabled: Arc<AtomicBool>,
    /// Counter of screen audio packets sent (for activity indicator).
    pub audio_send_count: Arc<AtomicU32>,
    /// Epoch ms of the last viewer report of loss on our share, 0 = none: any one viewer's,
    /// not the ladder's majority. The share's sound goes out twice, one frame apart, for a
    /// while after it (row 5.4, `screenshare::SOUND_COPIES_MS`).
    pub sound_loss_ms: Arc<AtomicU64>,
    /// Channels our share's sound goes out in: 2 towards a relay on protocol 28 or later, 1 to
    /// an older one (row 5.3, `screenshare::sound_channels`), fixed for the connection.
    pub sound_channels: usize,
    /// Total video frames successfully encoded and sent (sender side).
    pub video_frames_sent: Arc<AtomicU32>,
    /// Total bytes sent as video fragments (sender side, for bitrate calc).
    pub video_bytes_sent: Arc<AtomicU64>,
    /// The level, size and frame rate our last frame went out at (the sharer's stats, row 6.1).
    pub video_going_out: Arc<voipc_share::stats::GoingOut>,
    // ── The share we watch ──
    /// Whose share we watch, as the relay confirmed it (0 = none).
    pub watching_user_id: Arc<AtomicU32>,
    /// We asked for a watch and did not stop since: one the relay confirms without it is
    /// stopped (`network/share.rs`).
    pub watch_wanted: Arc<AtomicBool>,
    /// Whose share we asked to watch, until it is refused or over (0 = nobody's): its frames may
    /// come before the relay's confirmation (`network::share::WatchedIds`).
    pub watch_asked: Arc<AtomicU32>,
    /// How many of our watches ended: the video receiver starts over at each
    /// (`network/receive.rs`).
    pub watches_ended: Arc<AtomicU32>,
    /// Codec of the share we are watching (VideoCodec as u8), set from
    /// WatchingScreenShare before its first frame arrives.
    pub watching_codec: Arc<AtomicU8>,
    /// Render suppression flag — set by the decode task while its reference chain
    /// is broken; the stream receiver re-requests a keyframe while it is set.
    pub needs_keyframe: Arc<AtomicBool>,
    /// Counter of screen audio packets received (for activity indicator).
    pub audio_recv_count: Arc<AtomicU32>,
    /// What the watched share's sound lost and concealed, as the mixer counts it (row 6.1).
    pub share_sound: Arc<crate::network::ShareSoundCounts>,
    /// Total video frames assembled from fragments (receiver side).
    pub video_frames_received: Arc<AtomicU32>,
    /// Video frames dropped because decode channel was full (receiver side).
    pub video_frames_dropped: Arc<AtomicU32>,
    /// Total bytes received as video fragments (receiver side, for bitrate calc).
    pub video_bytes_received: Arc<AtomicU64>,
    /// Resolution of the screen share: packed as (width << 16) | height (receiver side).
    pub video_resolution: Arc<AtomicU32>,
}

impl ShareHandles {
    /// A connection's set before anything was shared or watched: share sound on (mono until
    /// the connection says its relay's protocol), the watched codec H.264, everything else zero.
    pub fn new() -> Self {
        ShareHandles {
            active: Arc::new(AtomicBool::new(false)),
            keyframe_requests: Arc::new(AtomicU32::new(0)),
            loss_ms: Arc::new(AtomicU64::new(0)),
            loss_tally: Arc::new(std::sync::Mutex::new(LossTally::default())),
            link_ms: Arc::new(AtomicU64::new(0)),
            video_in_flight: Arc::default(),
            viewers: Arc::new(AtomicU32::new(0)),
            preview: Arc::new(AtomicBool::new(false)),
            preview_width: Arc::new(AtomicU32::new(0)),
            audio_enabled: Arc::new(AtomicBool::new(crate::screenshare::SHARE_SOUND_DEFAULT)),
            audio_send_count: Arc::new(AtomicU32::new(0)),
            sound_loss_ms: Arc::new(AtomicU64::new(0)),
            sound_channels: 1,
            video_frames_sent: Arc::new(AtomicU32::new(0)),
            video_bytes_sent: Arc::new(AtomicU64::new(0)),
            video_going_out: Arc::default(),
            watching_user_id: Arc::new(AtomicU32::new(0)),
            watch_wanted: Arc::new(AtomicBool::new(false)),
            watch_asked: Arc::new(AtomicU32::new(0)),
            watches_ended: Arc::new(AtomicU32::new(0)),
            watching_codec: Arc::new(AtomicU8::new(VideoCodec::H264 as u8)),
            needs_keyframe: Arc::new(AtomicBool::new(false)),
            audio_recv_count: Arc::new(AtomicU32::new(0)),
            share_sound: Arc::default(),
            video_frames_received: Arc::new(AtomicU32::new(0)),
            video_frames_dropped: Arc::new(AtomicU32::new(0)),
            video_bytes_received: Arc::new(AtomicU64::new(0)),
            video_resolution: Arc::new(AtomicU32::new(0)),
        }
    }
}

/// Who reported frame loss on our screen share; compared against
/// `ShareHandles::viewers`. See `network::send::reports_step_down`.
#[derive(Default)]
pub struct LossTally {
    /// Viewer user id → epoch ms of its last report of dropped frames.
    pub reports: HashMap<UserId, u64>,
}

/// Voice activation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VoiceMode {
    Ptt = 0,
    Vad = 1,
    AlwaysOn = 2,
}

impl VoiceMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Vad,
            2 => Self::AlwaysOn,
            _ => Self::Ptt,
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "vad" => Self::Vad,
            "always_on" => Self::AlwaysOn,
            _ => Self::Ptt,
        }
    }
}

/// Config string → codec for our own screen share. Anything unknown is H.264,
/// the codec every viewer can decode. Sharing is desktop-only.
#[cfg(not(target_os = "android"))]
pub fn share_codec_from_str(s: &str) -> VideoCodec {
    match s {
        "h265" => VideoCodec::H265,
        _ => VideoCodec::H264,
    }
}

/// What one lane sounds like: our own microphone on the way out, or one other
/// person on the way in. The same four controls either way — that symmetry is
/// the whole point, so neither side grows a concept the other does not have.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LaneFx {
    pub effect: Effect,
    /// All three are 0–10, and 0 is off.
    pub muffle: u8,
    pub reverb: u8,
    pub water: u8,
}

impl LaneFx {
    /// Nothing switched on, so the lane can be dropped from the map entirely.
    pub fn is_plain(&self) -> bool {
        self.effect == Effect::None && self.muffle == 0 && self.reverb == 0 && self.water == 0
    }
}

/// One user's placement, updated field by field.
///
/// A caller that only knows where somebody stands (the room view dragging an
/// avatar) must not silently reset the range, the muffle or the direct flag
/// somebody else set through the game SDK — so an omitted argument keeps what
/// was there, and only a first placement falls back to the defaults.
pub fn merge_source(
    prev: Option<Source>,
    pos: [f32; 3],
    range: Option<f32>,
    volume: Option<f32>,
    muffle: Option<u8>,
    direct: Option<bool>,
) -> Source {
    let old = prev.unwrap_or_default();
    Source {
        pos,
        range: range
            .unwrap_or(if prev.is_some() {
                old.range
            } else {
                l4f_audio::spatial::DEFAULT_RANGE
            })
            .max(0.01),
        volume: volume.unwrap_or(old.volume).clamp(0.0, 2.0),
        muffle: muffle
            .unwrap_or(old.muffle)
            .min(l4f_audio::spatial::MAX_MUFFLE),
        direct: direct.unwrap_or(old.direct),
        // The room view and the panel place people, never radios: an effect
        // the listener chose lives in `user_fx`, where the SDK cannot wipe it.
        fx: Effect::None,
        // Nor does either of them put a voice in one ear or hold it back; both
        // exist for a game, which builds its `Source` from scratch each tick.
        pan: 0.0,
        delay_frames: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A read's cursors reach the archive only once the front end saved what that read filed:
    /// ahead of the posts, a crash between lost them on this device for good (Round C).
    #[test]
    fn a_reads_cursors_wait_for_the_save_of_what_it_read() {
        let memory = |at: i64| voipc_crypto::sync::LogMemory {
            cursors: [("d:x".to_string(), at)].into_iter().collect(),
            ..Default::default()
        };
        let mut chat = ChatState::default();
        chat.archive.cursors.insert("r|luki".into(), memory(3));
        let first = chat.read_moved("r|luki".into(), memory(5));
        let second = chat.read_moved("r|luki".into(), memory(9));
        let other = chat.read_moved("r|ann".into(), memory(4));
        assert!(first < second && second < other);
        // Nothing saved yet: the archive keeps what it had, a new session goes on from the newest
        assert_eq!(chat.archive.cursors["r|luki"].cursors["d:x"], 3);
        assert_eq!(chat.log_memory("r|luki").cursors["d:x"], 9);
        // A save that took the stores after the first read only: the second read is
        // later than it, so none of luki's moves yet
        assert!(!chat.commit_reads(first));
        assert_eq!(chat.archive.cursors["r|luki"].cursors["d:x"], 3);
        // After the second
        assert!(chat.commit_reads(second));
        assert_eq!(chat.archive.cursors["r|luki"].cursors["d:x"], 9);
        assert!(!chat.archive.cursors.contains_key("r|ann"));
        assert!(chat.commit_reads(other));
        assert_eq!(chat.archive.cursors["r|ann"].cursors["d:x"], 4);
        assert!(chat.pending_reads.is_empty());
        assert_eq!(chat.log_memory("r|nobody").cursors.len(), 0);
    }

    #[test]
    fn a_channel_list_past_one_frame_is_told_whole_at_its_last_frame() {
        let mut parts = ChannelListParts::default();
        assert_eq!(
            parts.take(vec![1, 2], true),
            None,
            "the first frame says nothing yet"
        );
        assert_eq!(parts.take(vec![3], true), None);
        assert_eq!(parts.take(vec![4], false), Some(vec![1, 2, 3, 4]));
        assert_eq!(
            parts.take(vec![5], false),
            Some(vec![5]),
            "the next list starts over"
        );
    }

    #[test]
    fn a_relay_that_says_more_for_ever_stops_being_kept() {
        let mut parts = ChannelListParts::default();
        for i in 0..1000 {
            assert_eq!(parts.take(vec![i], true), None);
        }
        let whole = parts.take(vec![1000], false).unwrap();
        assert_eq!(whole.len(), CHANNEL_LIST_FRAMES_MOST);
        assert_eq!(whole[..2], [0, 1]);
    }

    use l4f_audio::spatial::{Source, FLAT, MAX_MUFFLE};
    use voipc_game::TELEPORT_M;

    fn test_state(mode: ProximityMode, stopping: bool) -> SpatialTest {
        SpatialTest {
            mode,
            started: std::time::Instant::now(),
            sample: 0,
            stopping,
            mix: Default::default(),
        }
    }

    #[test]
    fn the_spatial_test_pans_and_follows_the_master_volume() {
        let test = test_state(ProximityMode::TwoD, false);
        // A quarter into the orbit the voice is on the right
        let ((l, r), lp_a) = test.frame_target(true, 1.0, 2.0);
        assert!(r > l * 5.0, "l = {l}, r = {r}");
        assert_eq!(lp_a, 1.0, "the test is never muffled");
        // Master volume scales it like any other source
        let ((half_l, half_r), _) = test.frame_target(true, 0.5, 2.0);
        assert!((half_l - l * 0.5).abs() < 1e-6 && (half_r - r * 0.5).abs() < 1e-6);
    }

    #[test]
    fn switching_spatial_audio_off_centres_the_test() {
        let test = test_state(ProximityMode::ThreeD, false);
        let ((l, r), _) = test.frame_target(false, 1.0, 2.0);
        assert_eq!((l, r), (FLAT.l, FLAT.r));
    }

    #[test]
    fn stopping_ramps_the_test_to_silence() {
        let test = test_state(ProximityMode::TwoD, true);
        assert_eq!(test.frame_target(true, 1.0, 2.0).0, (0.0, 0.0));
    }

    #[test]
    fn an_unplaced_user_is_flat_unless_a_game_is_culling() {
        let mut state = SpatialState {
            mode: ProximityMode::TwoD,
            ..Default::default()
        };
        assert_eq!(state.gains_for(7, false, Instant::now()), FLAT);
        // A game lists everyone audible, so anyone missing is out of range
        state.sdk_active = true;
        assert_eq!(state.gains_for(7, false, Instant::now()).l, 0.0);
    }

    #[test]
    fn screen_audio_follows_the_sharer_only_when_the_viewer_wants_it() {
        let mut state = SpatialState {
            mode: ProximityMode::TwoD,
            ..Default::default()
        };
        state.sources.insert(
            7,
            Source {
                pos: [5.0, 0.0, 0.0],
                ..Source::default()
            },
        );
        let voice = state.gains_for(7, false, Instant::now());
        assert!(voice.r > voice.l * 5.0);
        assert_eq!(
            state.gains_for(7, true, Instant::now()),
            voice,
            "the share follows its sharer"
        );
        state.screen_audio_spatial = false;
        assert_eq!(
            state.gains_for(7, true, Instant::now()),
            FLAT,
            "…until the viewer centres it"
        );
        assert_eq!(
            state.gains_for(7, false, Instant::now()),
            voice,
            "which leaves the voice alone"
        );

        // And that stays true with the placement switched off, where the voice
        // now keeps the game's volume and muffle: a centred share is centred,
        // at unity, whatever the game said about the person sharing it.
        state.enabled = false;
        state.sdk_active = true;
        state.sources.insert(
            7,
            Source {
                volume: 0.5,
                muffle: 5,
                ..Source::default()
            },
        );
        assert_eq!(
            state.gains_for(7, true, Instant::now()),
            FLAT,
            "the share stopped being flat"
        );
        let voice = state.gains_for(7, false, Instant::now());
        assert!(
            voice.l < 0.5 && voice.lp_a < 1.0,
            "the voice lost its muffle: {voice:?}"
        );
    }

    #[test]
    fn a_game_that_beacons_hands_the_users_own_switch_back() {
        // Beacon mode is the one thing a game can ask for that puts something
        // on the wire, so when the game goes the user's own setting decides
        // again — never whatever the game left behind.
        let mut state = SpatialState {
            user_sync: false,
            ..Default::default()
        };
        state.beacon = true;
        state.sync = true;
        state.clear_positions();
        assert!(!state.sync, "the game left the user broadcasting");
        assert!(!state.beacon);

        // And a user who was already sharing keeps sharing
        let mut state = SpatialState {
            sync: true,
            user_sync: true,
            ..Default::default()
        };
        state.beacon = true;
        state.clear_positions();
        assert!(
            state.sync,
            "the user's own sharing was switched off for them"
        );
    }

    #[test]
    fn turning_placement_off_is_not_a_way_to_hear_through_walls() {
        // Unticking *Hear people where they stand*, or sitting in a channel
        // that is not positional, takes away direction and distance — that is
        // what those settings are about. It must not take away the game's own
        // judgements: how loud somebody is, how much wall is in the way, and
        // above all that they are not in earshot at all, which a game says by
        // leaving them out. Returning FLAT for everyone here turned a checkbox
        // in Settings into a way to hear the whole map through every wall,
        // while `effect_for` went on playing their radio chain.
        let mut state = SpatialState {
            mode: ProximityMode::ThreeD,
            enabled: false,
            sdk_active: true,
            ..Default::default()
        };
        state.sources.insert(
            7,
            Source {
                pos: [50.0, 0.0, 0.0],
                volume: 0.5,
                muffle: 10,
                ..Source::default()
            },
        );

        let heard = state.gains_for(7, false, Instant::now());
        assert_eq!(heard.l, heard.r, "there is no direction without placement");
        // volume 0.5 and a full muffle's level cut, and the filter with it
        let want = 0.5 * l4f_audio::spatial::muffle_cut(10);
        assert!((heard.l - want).abs() < 1e-6, "{heard:?} is not {want}");
        assert!(
            heard.lp_a < 0.1,
            "a full muffle must still be filtered: {heard:?}"
        );

        // Someone the game did not list is out of earshot, here as anywhere
        assert_eq!(
            state.gains_for(9, false, Instant::now()),
            l4f_audio::spatial::SILENT
        );
        // …but with no game driving, an unplaced user is just a user
        state.sdk_active = false;
        assert_eq!(state.gains_for(9, false, Instant::now()), FLAT);
    }

    // ── Glides between SDK updates ──────────────────────────────────────

    #[test]
    fn a_glide_is_linear_and_stops_at_the_target() {
        let t0 = Instant::now();
        let m = Motion {
            from: [0.0; 3],
            to: [10.0, 0.0, 0.0],
            fwd: None,
            at: t0,
            over: Duration::from_millis(100),
        };
        assert_eq!(m.pos_at(t0)[0], 0.0);
        assert!((m.pos_at(t0 + Duration::from_millis(50))[0] - 5.0).abs() < 1e-3);
        assert_eq!(m.pos_at(t0 + Duration::from_millis(100))[0], 10.0);
        // A late update does not overshoot: the source waits at the target
        assert_eq!(m.pos_at(t0 + Duration::from_secs(1))[0], 10.0);
    }

    #[test]
    fn a_new_update_glides_on_from_mid_flight() {
        let t0 = Instant::now();
        let first = Motion {
            from: [0.0; 3],
            to: [10.0, 0.0, 0.0],
            fwd: None,
            at: t0,
            over: Duration::from_millis(100),
        };
        let halfway = t0 + Duration::from_millis(50);
        let second = Motion::glide(&first, [0.0; 3], Duration::from_millis(100), halfway);
        assert!(
            (second.from[0] - 5.0).abs() < 1e-3,
            "jumped back to {}",
            second.from[0]
        );
    }

    #[test]
    fn a_teleport_snaps_instead_of_gliding() {
        let t0 = Instant::now();
        let here = Motion::snap([0.0; 3], t0);
        // A respawn across the map: sliding through it would sweep the pan
        let jump = Motion::glide(&here, [0.0, TELEPORT_M + 10.0, 0.0], MAX_GLIDE, t0);
        assert_eq!(jump.from, jump.to);
        assert!(jump.over.is_zero());
        // A normal step still glides
        let step = Motion::glide(&here, [0.0, 2.0, 0.0], MAX_GLIDE, t0);
        assert_ne!(step.from, step.to);
    }

    #[test]
    fn facing_interpolates_and_survives_a_u_turn() {
        let t0 = Instant::now();
        // A snap has no duration, so it is already at its target
        let snapped = Motion {
            fwd: Some(([0.0, 1.0], [1.0, 0.0])),
            ..Motion::snap([0.0; 3], t0)
        };
        assert_eq!(snapped.fwd_at(t0), [1.0, 0.0]);
        // Without a facing at all, straight ahead
        assert_eq!(Motion::snap([0.0; 3], t0).fwd_at(t0), [0.0, 1.0]);

        let quarter = Motion {
            at: t0,
            over: Duration::from_millis(100),
            fwd: Some(([0.0, 1.0], [1.0, 0.0])),
            ..Motion::snap([0.0; 3], t0)
        };
        let mid = quarter.fwd_at(t0 + Duration::from_millis(50));
        assert!(
            (mid[0].hypot(mid[1]) - 1.0).abs() < 1e-3,
            "not a unit vector: {mid:?}"
        );
        assert!((mid[0] - mid[1]).abs() < 1e-3, "not 45 degrees: {mid:?}");

        // An exact about-turn passes through zero length, which has no
        // direction: face the new way rather than something arbitrary
        let about = Motion {
            at: t0,
            over: Duration::from_millis(100),
            fwd: Some(([0.0, 1.0], [0.0, -1.0])),
            ..Motion::snap([0.0; 3], t0)
        };
        assert_eq!(about.fwd_at(t0 + Duration::from_millis(50)), [0.0, -1.0]);
    }

    #[test]
    fn the_mixer_reads_the_glide_and_direct_sources_ignore_it() {
        let t0 = Instant::now();
        let over = Duration::from_millis(100);
        let mut state = SpatialState {
            mode: ProximityMode::TwoD,
            ..Default::default()
        };
        state.sources.insert(
            7,
            Source {
                pos: [5.0, 0.0, 0.0],
                ..Source::default()
            },
        );
        state.motion.insert(
            7,
            Motion {
                from: [-5.0, 0.0, 0.0],
                to: [5.0, 0.0, 0.0],
                fwd: None,
                at: t0,
                over,
            },
        );

        // At the start of the glide the voice is still on the left
        let start = state.gains_for(7, false, t0);
        assert!(start.l > start.r * 5.0, "{start:?}");
        // At the end it has arrived on the right
        let end = state.gains_for(7, false, t0 + over);
        assert!(end.r > end.l * 5.0, "{end:?}");

        // A radio has no position to glide along
        state.sources.get_mut(&7).unwrap().direct = true;
        let direct = state.gains_for(7, false, t0);
        assert!((direct.l - direct.r).abs() < 1e-6, "{direct:?}");
    }

    #[test]
    fn clearing_placements_drops_the_glides() {
        let mut state = SpatialState::default();
        state
            .motion
            .insert(7, Motion::snap([1.0, 2.0, 3.0], Instant::now()));
        state.listener_motion = Some(Motion::snap([0.0; 3], Instant::now()));
        state.last_update = Some(Instant::now());
        state.clear_positions();
        assert!(state.motion.is_empty());
        assert!(state.listener_motion.is_none());
        assert!(state.last_update.is_none());
    }

    #[test]
    fn the_effect_follows_the_source() {
        let mut state = SpatialState::default();
        assert_eq!(state.effect_for(7), Effect::None);
        state.sources.insert(
            7,
            Source {
                fx: Effect::Radio,
                direct: true,
                ..Source::default()
            },
        );
        // Not gated on the channel being positional: a radio is a radio
        assert_eq!(state.effect_for(7), Effect::Radio);
        assert_eq!(state.effect_for(9), Effect::None);
    }

    #[test]
    fn a_game_owns_the_room_until_it_leaves() {
        // Nothing driving: every lane keeps its own reverb and water.
        let mut state = SpatialState::default();
        assert_eq!(state.sdk_room(), None);

        // A game saying "the listener is in a cave" puts every lane in it
        state.sdk_active = true;
        state.sdk_reverb = 10;
        state.sdk_underwater = 3;
        assert_eq!(
            state.sdk_room(),
            Some((3, 10)),
            "the game did not take over"
        );

        // It leaves: the lanes go back to their own settings
        state.sdk_active = false;
        state.clear_positions();
        assert_eq!(state.sdk_room(), None);
        assert_eq!((state.sdk_reverb, state.sdk_underwater), (0, 0));
    }

    #[test]
    fn a_lane_with_nothing_on_is_plain() {
        assert!(LaneFx::default().is_plain());
        for lane in [
            LaneFx {
                effect: Effect::Radio,
                ..Default::default()
            },
            LaneFx {
                muffle: 1,
                ..Default::default()
            },
            LaneFx {
                reverb: 1,
                ..Default::default()
            },
            LaneFx {
                water: 1,
                ..Default::default()
            },
        ] {
            assert!(!lane.is_plain(), "{lane:?} should not count as plain");
        }
    }

    #[test]
    fn a_placement_keeps_what_the_caller_left_out() {
        let placed = merge_source(None, [1.0, 2.0, 0.0], Some(40.0), None, Some(5), Some(true));
        assert_eq!(
            (placed.range, placed.volume, placed.muffle, placed.direct),
            (40.0, 1.0, 5, true)
        );

        // A room drag knows only the position: everything else survives
        let dragged = merge_source(Some(placed), [3.0, 4.0, 0.0], None, None, None, None);
        assert_eq!(dragged.pos, [3.0, 4.0, 0.0]);
        assert_eq!(
            (dragged.range, dragged.muffle, dragged.direct),
            (40.0, 5, true)
        );

        // A first placement takes the documented defaults, and clamps
        let fresh = merge_source(None, [0.0; 3], None, None, None, None);
        assert_eq!(fresh.range, l4f_audio::spatial::DEFAULT_RANGE);
        assert_eq!((fresh.volume, fresh.muffle, fresh.direct), (1.0, 0, false));
        let wild = merge_source(None, [0.0; 3], Some(0.0), Some(9.0), Some(250), None);
        assert_eq!(wild.range, 0.01);
        assert_eq!(
            (wild.volume, wild.muffle),
            (2.0, l4f_audio::spatial::MAX_MUFFLE)
        );
    }

    #[test]
    fn clearing_placements_leaves_the_test_running() {
        let mut state = SpatialState {
            mode: ProximityMode::TwoD,
            test: Some(test_state(ProximityMode::TwoD, false)),
            ..Default::default()
        };
        state.sources.insert(
            7,
            Source {
                muffle: MAX_MUFFLE,
                ..Source::default()
            },
        );
        state.clear_positions();
        assert!(state.sources.is_empty());
        assert!(
            state.test.is_some(),
            "the settings-panel test is not a placement"
        );
    }
}
