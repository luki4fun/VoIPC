use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use bytes::Bytes;
use dashmap::DashMap;
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, RwLock};
use tracing::warn;
use zeroize::Zeroizing;

use voipc_crypto::group_key::GroupKind;
use voipc_protocol::messages::ServerMessage;
use voipc_protocol::types::*;

use crate::channels::{ChannelEntry, MAX_SLOW_MODE_SECS};
use crate::config::ServerConfig;
use crate::gk::group::cause as gk_cause;
use crate::settings::ServerSettings;
use voipc_relay_control::ControlTx;
use voipc_relay_rate::RateLimiter;

mod camera;
mod channels;
mod gk_hooks;
mod invites;
mod kicks;
mod names;
mod password_turns;
mod permissions;
mod roster;
mod share;
mod text;
mod user_session;
mod voice;
pub(crate) use self::camera::CAMERA_TOP_KBPS;
pub(crate) use self::camera::{
    CameraFormat, CameraNews, CAMERAS_SWITCHED_OFF, CAMERA_NOW_HELD, CAMERA_NOW_LISTEN_ONLY,
};
#[cfg(test)]
pub(crate) use self::camera::{
    CAMERAS_FULL, CAMERAS_OFF, CAMERA_HELD, CAMERA_LISTEN_ONLY, CAMERA_NOT_HERE,
};
pub(crate) use self::channels::{slow_mode_wait, Channel};
pub(crate) use self::kicks::SPARED_UNNAMED;
pub(crate) use self::names::{account_shown, channel_seen_as, is_pseudonym, pick_name};
use self::names::{alias_anywhere, mint_pseudonym};
use self::permissions::check_admission;
pub(crate) use self::roster::{
    cut_rows, list_is_public, masked, masked_flags, row_bytes, PAGE_BYTES,
};
use self::share::{end_share, shares_anywhere};
pub(crate) use self::share::{video_egress_kbps, Fan, ScreenShareSession, ShareFormat};
#[cfg(test)]
pub(crate) use self::share::{LinkCounts, ShareNews, SHARE_FULL, VIDEO_FULL};
pub(crate) use self::text::{Follow, PostStamp, Poster};
#[cfg(test)]
use self::user_session::KEY_RELAY_PRUNE_AT;
pub(crate) use self::user_session::{AccountSession, UserSession, MAX_ASKED};

/// The shared server state, designed for concurrent access.
/// Wrong admin or game tokens an address may present: 10, then one per 90 s.
/// One budget per door (`TokenDoor`) and address (IPv4) or /64 (IPv6): a session
/// count reset by reconnecting, or none at all on the HTTP door, let a weak
/// token be guessed at line rate (1.0 audit H1-09).
pub const TOKEN_GUESSES: f64 = 10.0;
/// Where a token is presented. Wrong ones at one door do not shut the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenDoor {
    Admin,
    Game,
}
pub const TOKEN_GUESS_REFILL: f64 = 1.0 / 90.0;
/// The shortest admin or game token a server starts with.
pub const MIN_TOKEN_LEN: usize = 16;

pub struct ServerState {
    /// Wrong-token budgets (`TOKEN_GUESSES`), by `ConnLimits` key.
    pub token_failures: DashMap<(TokenDoor, IpAddr), RateLimiter>,
    /// When `token_failures` was last swept.
    pub(crate) token_sweep: Mutex<Instant>,
    /// What waits in all connections' control queues together.
    pub control_room: Arc<voipc_relay_control::Room>,
    /// The connection slots (`ConnLimits`): authentication moves a session
    /// into the main pool, its cleanup back.
    pub limits: Arc<crate::ConnLimits>,
    /// All active sessions, keyed by session_id — which is the user's
    /// user_id too (session.rs `authenticate`), so a user's session is
    /// `sessions.get(&user_id)`.
    pub sessions: DashMap<SessionId, UserSession>,
    /// Atomic username reservation: lowercase username -> session_id.
    pub username_to_session: DashMap<String, SessionId>,
    /// All channels, keyed by channel_id.
    pub channels: RwLock<HashMap<ChannelId, Channel>>,
    /// Where persistent channels sit (`crate::layout`).
    pub layout: RwLock<crate::layout::Layout>,
    /// Maximum concurrent users.
    pub max_users: u32,
    /// How many channels can exist here at once: the lobby, every channel from
    /// `channels.json`, and the user-created ones `max_channels` allows.
    ///
    /// Not a limit anybody is refused by — it is what the per-session budgets
    /// are sized from. A client may subscribe to every text channel on the
    /// server, so the budgets that pay for joining them, for handing each one a
    /// sender key and for asking each one's members for its history all have to
    /// be able to cover doing it once, on a server of any size.
    pub channel_budget: AtomicU32,
    /// Runtime settings.
    pub settings: ServerSettings,
    /// Admin token (from config, or generated at startup).
    pub admin_token: String,
    /// Argon2 runs for channel passwords (`channel_password_attempt`): each takes 19 MiB, so a
    /// flood of wrong ones waits instead.
    pub(crate) password_turns: password_turns::PasswordTurns,
    /// Held while a channel's gate is changed (`gates::set`).
    pub(crate) gate_turn: tokio::sync::Mutex<()>,
    /// Held while a ban is made or lifted, or the list is read again (`crate::bans`): what one of
    /// them has read would undo what another did meanwhile.
    pub(crate) ban_turn: tokio::sync::Mutex<()>,
    /// Bans in force (`crate::bans`), as kept in the database or `bans.json`.
    pub bans: DashMap<crate::bans::Key, crate::bans::Ban>,
    /// Restrictions in force (`crate::restrict`), as kept in the database, or
    /// here alone on a relay without accounts.
    pub restrictions: DashMap<crate::bans::Key, crate::restrict::Held>,
    /// When a guest at each address (`limit_key`) was first and last seen, while the
    /// wait for new members is on.
    pub guest_clocks: DashMap<IpAddr, crate::restrict::GuestClock>,
    /// Writers to tell on the next tick that someone they keyed is out of these channels
    /// (`session::send_exits`).
    pub prune_asks: crate::gates::PruneAsks,
    pub exits_due: DashMap<UserId, HashSet<ChannelId>>,
    /// Every account holding a privilege (`accounts::read_chat_mods`), as clients
    /// were last told. Stays empty on a relay without accounts.
    pub chat_mods: RwLock<Vec<voipc_protocol::types::ChatMod>>,
    /// Held by one `accounts::refresh_chat_mods` at a time, across its reads, so that two at
    /// once cannot end with the older one's answer; `chat_mods` only for the swap (W2-2).
    pub chat_mods_reading: tokio::sync::Mutex<()>,
    /// How often that list was read, for the tests.
    #[cfg(test)]
    pub chat_mods_reads: std::sync::atomic::AtomicUsize,
    /// Address bans' hash key on a relay without accounts (made at start).
    pub ban_salt: [u8; 32],
    /// `bans.json`, on a relay without accounts; None keeps bans in memory.
    pub bans_file: Option<std::path::PathBuf>,
    /// The channels.json this relay started from; None without one: what is changed in the app
    /// on its channels is written back into it (`layout::keep_through`).
    pub channels_file: Option<crate::channels::keep::ChannelsFile>,
    /// One writer of `bans.json` at a time.
    pub bans_writer: std::sync::Mutex<()>,
    /// When the server's certificate ends (`tls.rs`); None where that cannot be read.
    pub(crate) cert_end: Option<crate::tls::CertEnd>,
    /// Next user_id counter (session_id is always equal to user_id).
    next_user_id: AtomicU32,
    /// Next channel_id counter (0 is reserved for General).
    next_channel_id: AtomicU32,
    /// Who may hear whom, in channels whose `routed` flag is on. Empty on
    /// every other server, and that is the default.
    pub routing: crate::routing::Routing,
    /// Opt-in accounts; `None` when `[accounts] mode = "off"`.
    pub accounts: Option<Arc<crate::accounts::Relay>>,
    /// The importer's run in progress (`accounts::import`).
    pub import: tokio::sync::Mutex<Option<crate::accounts::import::ActiveRun>>,
    /// The live session of each signed-in account: a new sign-in replaces it.
    pub account_sessions: DashMap<[u8; 16], SessionId>,
    /// When each member last wrote in each slow-mode channel (`post_rules`).
    /// Here rather than on the channel, so leaving and coming back does not
    /// reset the clock; an account's goes across its connections.
    pub post_marks: DashMap<(ChannelId, Poster, PostStamp), Instant>,
    /// Who online may call on everybody (`accounts::holds_mention_power`), kept as it
    /// changes so a connect is not a walk of every session to find out.
    pub mention_holders: dashmap::DashSet<UserId>,
    /// The lobby's pages, watchers and size for live news (`lobby`, protocol v25).
    pub lobby: crate::lobby::Lobby,
    /// What screen shares may cost (`[media]`).
    pub media: crate::config::MediaConfig,
    /// The UDP port, whose socket's drops the Load view reads (`web::udp_drops`).
    pub udp_port: u16,
    /// Accounts on SQLite, which a very big relay outgrows (the Load view says so).
    pub sqlite_accounts: bool,
    /// `tcp_fallback`: whether `GET /voipc` is served (`tunnel::serve`).
    pub tcp_fallback: bool,
    /// The encrypted file cache; `None` with `[files] enabled = false`, and
    /// until main.rs has opened its directory (`files::FileStore::open`).
    pub files: Option<Arc<crate::files::FileStore>>,
    /// The server's emotes; `None` with `[emotes] enabled = false`, and until
    /// main.rs has opened their directory (`emotes::EmoteStore::open`).
    pub emotes: Option<Arc<crate::emotes::EmoteStore>>,
    /// Where each screen share's packets go, by sharer (`Fan`). The video path reads this
    /// and never `channels`.
    pub share_fans: DashMap<UserId, Fan>,
    /// Where each camera's packets go, by its sender (`camera`, protocol 28). The video path
    /// reads this and never `channels`.
    pub camera_fans: DashMap<UserId, Fan<CameraNews>>,
    /// The share video this relay drops, by why and by share (`video_drops`): counted where
    /// it drops, told each minute and when a share ends.
    pub video_drops: crate::video_drops::VideoDrops,
    /// The talkers who sent voice this second: each hears its `VoiceLossSummary` at the
    /// next tick (`voice_loss`).
    pub voice_on_air: crate::voice_loss::OnAir,
    /// When this state was made: the clock of `uptime_ms`.
    pub started: Instant,
    /// The media edges of `[pool]`; `None` without any.
    pub pool: Option<Arc<crate::pool::Pool>>,
    /// The group epoch key (`group_key`), and this start's run.
    pub gk: Arc<crate::gk::Groups>,
}

impl ServerState {
    /// Take one token from one of a session's limiters: false when it is empty,
    /// or the session is gone.
    pub fn spend(
        &self,
        session_id: SessionId,
        limiter: impl FnOnce(&mut UserSession) -> &mut RateLimiter,
    ) -> bool {
        self.sessions
            .get_mut(&session_id)
            .is_some_and(|mut s| limiter(&mut s).try_consume())
    }

    /// Whether `from` may send `target` these `bytes` of talk (`UserSession::takes_from`).
    /// Somebody who is not here takes them: the message's own path says so.
    pub fn may_send_to(&self, from: SessionId, target: SessionId, bytes: usize) -> bool {
        self.may_send(from, target, false, bytes)
    }

    /// The same for a key.
    pub fn may_send_key_to(&self, from: SessionId, target: SessionId, bytes: usize) -> bool {
        self.may_send(from, target, true, bytes)
    }

    fn may_send(&self, from: SessionId, target: SessionId, key: bool, bytes: usize) -> bool {
        let Some(ip) = self.sessions.get(&from).map(|s| s.peer_ip) else {
            return false;
        };
        self.sessions
            .get_mut(&target)
            .is_none_or(|mut s| s.takes_from(ip, from, key, bytes))
    }

    /// Whether `ip` may present a token at all: it has wrong guesses left.
    pub fn token_guess_allowed(&self, door: TokenDoor, ip: IpAddr) -> bool {
        self.token_failures
            .get_mut(&(door, voipc_relay_rate::limit_key(ip)))
            .is_none_or(|mut b| b.has_token())
    }

    /// One wrong token from `ip`.
    pub fn token_guess_failed(&self, door: TokenDoor, ip: IpAddr) {
        // Bounded like the connect-rate table, and on its timer: addresses whose
        // budget is whole again say nothing a new entry would not
        if self.token_failures.len() > crate::ConnLimits::MAX_RATE_ENTRIES
            && crate::admission::sweep_due(&self.token_sweep)
        {
            self.token_failures.retain(|_, b| !b.is_full());
        }
        self.token_failures
            .entry((door, voipc_relay_rate::limit_key(ip)))
            .or_insert_with(|| RateLimiter::new(TOKEN_GUESSES, TOKEN_GUESS_REFILL))
            .try_consume();
    }

    /// Create a new server state from the given configuration.
    pub fn new(
        config: &ServerConfig,
        settings: ServerSettings,
        persistent_channels: Vec<ChannelEntry>,
        admin_token: String,
    ) -> Self {
        let mut channels = HashMap::new();
        channels.insert(
            0,
            Channel {
                info: ChannelInfo {
                    channel_id: 0,
                    name: "General".into(),
                    description: "Lobby — no voice".into(),
                    ..Default::default()
                },
                members: HashSet::new(),
                password: None,
                delete_timer: None,
                invited_users: HashSet::new(),
                summons: HashMap::new(),
                screen_shares: HashMap::new(),
                cameras: HashMap::new(),
                persistent: false,
                pseudonyms: HashMap::new(),
                log_conv: String::new(),
                gate: ChannelGate::default(),
                gate_key: String::new(),
                kept: false,
                follow: Follow::default(),
            },
        );

        // A channel's stored-message log exists where accounts and storage
        // are on; `Channel::refresh_log` decides whether it is offered.
        let logs =
            config.accounts.mode != crate::config::AccountsMode::Off && config.accounts.cloud;

        // Insert persistent channels from channels.json with IDs starting at 1
        let mut next_id: u32 = 1;
        for entry in &persistent_channels {
            let channel_id = next_id;
            next_id += 1;

            channels.insert(
                channel_id,
                Channel::from_entry(entry, channel_id, logs, settings.proximity_enabled),
            );
            if let Some(ch) = channels.get_mut(&channel_id) {
                ch.refresh_log();
            }
        }

        Self {
            sessions: DashMap::new(),
            username_to_session: DashMap::new(),
            channels: RwLock::new(channels),
            layout: RwLock::default(),
            limits: Arc::new(crate::ConnLimits::from_config(config)),
            control_room: voipc_relay_control::Room::for_users(config.max_users),
            token_failures: DashMap::new(),
            token_sweep: Mutex::new(Instant::now()),
            max_users: config.max_users,
            channel_budget: AtomicU32::new(
                settings
                    .max_channels
                    .saturating_add(persistent_channels.len() as u32)
                    .saturating_add(1),
            ),
            settings,
            admin_token,
            password_turns: Default::default(),
            gate_turn: Default::default(),
            ban_turn: Default::default(),
            bans: DashMap::new(),
            restrictions: DashMap::new(),
            guest_clocks: DashMap::new(),
            prune_asks: Default::default(),
            exits_due: DashMap::new(),
            chat_mods: RwLock::new(Vec::new()),
            chat_mods_reading: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            chat_mods_reads: Default::default(),
            ban_salt: rand::random(),
            bans_file: None,
            channels_file: None,
            bans_writer: std::sync::Mutex::new(()),
            cert_end: None,
            next_user_id: AtomicU32::new(1),
            next_channel_id: AtomicU32::new(next_id),
            routing: crate::routing::Routing::default(),
            accounts: None,
            import: tokio::sync::Mutex::new(None),
            account_sessions: DashMap::new(),
            post_marks: DashMap::new(),
            mention_holders: dashmap::DashSet::new(),
            lobby: crate::lobby::Lobby::new(config.live_lobby),
            media: config.media.clone(),
            udp_port: config.udp_port,
            sqlite_accounts: config.accounts.mode != crate::config::AccountsMode::Off
                && config.accounts.database.starts_with("sqlite"),
            tcp_fallback: config.tcp_fallback,
            files: None,
            emotes: None,
            share_fans: DashMap::new(),
            camera_fans: DashMap::new(),
            video_drops: Default::default(),
            voice_on_air: Default::default(),
            started: Instant::now(),
            pool: crate::pool::Pool::new(&config.pool).map(Arc::new),
            gk: Arc::new(crate::gk::Groups::new(config.group_key)),
        }
    }

    /// Milliseconds since this state was made, on a clock no change of the wall clock moves.
    pub fn uptime_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// A state for tests, with the default settings.
    #[cfg(test)]
    pub fn for_tests() -> ServerState {
        ServerState::new(
            &crate::config::ServerConfig::default(),
            crate::settings::ServerSettings::default(),
            Vec::new(),
            "test-admin-token".into(),
        )
    }

    /// Allocate a new unique user ID.
    ///
    /// The session ID is always identical to the user ID (one counter): the
    /// client keys per-user volume and speaking indicators by the session_id
    /// carried in voice packets, while the UI only knows user_ids.
    pub fn next_user_id(&self) -> UserId {
        self.next_user_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Allocate a new unique channel ID.
    pub fn next_channel_id(&self) -> ChannelId {
        self.next_channel_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Get the total number of connected users.
    pub fn user_count(&self) -> usize {
        self.sessions.len()
    }

    // ── Moderation ─────────────────────────────────────────────────────

    /// Broadcast a raw serialized message to all connected sessions.
    pub async fn broadcast_raw_to_all(&self, data: &[u8]) {
        let data = bytes::Bytes::copy_from_slice(data);
        for entry in self.sessions.iter() {
            let _ = entry.value().control_tx.try_send(data.clone());
        }
    }

    /// Remove a user session entirely (on disconnect).
    pub async fn remove_session(&self, session_id: SessionId) -> Option<UserSession> {
        let (_, session) = self.sessions.remove(&session_id)?;

        self.routing.clear_session(session_id);
        // Out of every group it followed, its volunteering and its commit lane with it
        self.gk.on_session_end(session_id);
        // Only if it is still ours: an account signing in again elsewhere
        // took the name over, and this cleanup runs after that.
        self.username_to_session
            .remove_if(&session.username.to_lowercase(), |_, sid| {
                *sid == session_id
            });
        if let Some(a) = &session.account {
            self.account_sessions
                .remove_if(&a.user.id.0, |_, sid| *sid == session_id);
        }
        self.mention_holders.remove(&session.user_id);
        self.lobby.watchers.remove(&session.user_id);
        // A guest's slow-mode clock goes with its connection; an account's stays.
        self.post_marks
            .retain(|(_, p, _), _| *p != Poster::Session(session_id));

        // Remove from channel
        let mut channels = self.channels.write().await;
        if let Some(channel) = channels.get_mut(&session.channel_id) {
            if channel.members.remove(&session.user_id) {
                self.gk_room_leave(channel, session.user_id, gk_cause::DISCONNECT);
            }
            channel.info.user_count = channel.members.len() as u32;
        }
        // Unanswered invites would otherwise pin the user_id in every
        // channel's invite set forever (ids are never reused) and fill the cap.
        for channel in channels.values_mut() {
            channel.end_invite(session.user_id);
        }
        // The fans hold media queues themselves, so this one comes out of any it is still in
        // (the share cleanup takes it out of `viewers` first, on every path that has one).
        // Out of the share too, or an edge would keep its seat and its ticket. A share of its
        // own sends nothing more: its packets came on this connection.
        self.share_fans.remove(&session.user_id);
        for (&channel_id, channel) in channels.iter_mut() {
            for share in channel.screen_shares.values_mut() {
                if share.drop_viewer(session.user_id, self.pool.as_deref()) {
                    self.refan(channel_id, share);
                }
            }
        }
        // Its camera and its watching of others' too, as for a share
        self.cameras_session_gone(&mut channels, session.user_id);
        // Not swept from everybody else's `key_relay_rate` and `session_asked` here: a walk
        // of every session under this lock stalled every voice packet at each disconnect.
        // Those prune themselves (`may_relay_key_to`, `MAX_ASKED`).
        Some(session)
    }

    // ── Screen share methods ───────────────────────────────────────────
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::config::ServerConfig;
    use crate::settings::ServerSettings;

    pub(crate) fn make_state() -> ServerState {
        make_state_with(ServerSettings::default())
    }

    pub(crate) fn make_state_with(settings: ServerSettings) -> ServerState {
        ServerState::new(
            &ServerConfig::default(),
            settings,
            Vec::new(),
            "test-admin-token".into(),
        )
    }

    /// Registers a user with dummy control/media queues.
    pub(crate) fn add_user(state: &ServerState, username: &str) -> (UserId, SessionId) {
        let (user_id, session_id, _media) = add_user_with_media(state, username);
        (user_id, session_id)
    }

    /// Registers a user and hands back the media queue so a test can watch
    /// what the relay fans out to them.
    pub(crate) fn add_user_with_media(
        state: &ServerState,
        username: &str,
    ) -> (UserId, SessionId, mpsc::Receiver<Bytes>) {
        let user_id = state.next_user_id();
        let session_id = user_id;
        let tx = ControlTx::placeholder();
        let (media_tx, media_rx) = mpsc::channel(16);
        let session = UserSession::new(
            user_id,
            username.into(),
            tx,
            media_tx,
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            state.max_users,
            state
                .channel_budget
                .load(std::sync::atomic::Ordering::Relaxed),
        );
        state.sessions.insert(session_id, session);
        state
            .username_to_session
            .insert(username.to_lowercase(), session_id);
        (user_id, session_id, media_rx)
    }

    /// Puts `users` into `channel_id`, creating the channel if needed
    /// (bypasses join validation: no passwords, no notifications).
    pub(crate) async fn put_in_channel(
        state: &ServerState,
        channel_id: ChannelId,
        users: &[(UserId, SessionId)],
    ) {
        let mut channels = state.channels.write().await;
        let channel = channels.entry(channel_id).or_insert_with(|| Channel {
            info: ChannelInfo {
                channel_id,
                name: format!("test-{channel_id}"),
                ..Default::default()
            },
            members: HashSet::new(),
            password: None,
            delete_timer: None,
            invited_users: HashSet::new(),
            summons: HashMap::new(),
            screen_shares: HashMap::new(),
            cameras: HashMap::new(),
            persistent: false,
            pseudonyms: HashMap::new(),
            log_conv: String::new(),
            gate: ChannelGate::default(),
            gate_key: String::new(),
            kept: false,
            follow: Follow::default(),
        });
        for &(user_id, session_id) in users {
            channel.members.insert(user_id);
            if let Some(mut session) = state.sessions.get_mut(&session_id) {
                session.channel_id = channel_id;
            }
        }
        channel.info.user_count = channel.members.len() as u32;
    }
}

#[cfg(test)]
mod tests;
