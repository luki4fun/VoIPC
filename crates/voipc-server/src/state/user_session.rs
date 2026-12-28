//! One signed-in connection's state: who it is, where it stands, its account, and the
//! budgets that limit what it may ask for.

use super::*;

/// Per-user session state held by the server.
pub struct UserSession {
    pub user_id: UserId,
    pub username: String,
    pub channel_id: ChannelId,
    pub is_muted: bool,
    pub is_deafened: bool,
    /// Sender for pushing control messages to this user's writer task.
    pub control_tx: ControlTx,
    /// Media packets (voice, video, screen audio) queued for this user's
    /// QUIC session. A full queue drops the packet, like UDP would.
    pub media_tx: mpsc::Sender<Bytes>,
    /// The client's IP (bans).
    pub peer_ip: IpAddr,
    /// Logged in with the admin token, or (with accounts) holds `*`.
    pub is_admin: bool,
    /// Holds any privilege at all (1.7: any scope). Only `*` kicks or bans
    /// such a member. (`UserInfo::is_moderator` is `voipc:channels`.)
    pub is_moderator: bool,
    /// The privileges the account's scopes grant (`can`).
    pub powers: crate::accounts::Powers,
    /// Which read of the account's scopes is the latest one started (`refresh`),
    /// and which is the latest one written.
    pub scope_read: u64,
    pub scope_written: u64,
    /// The relay account this connection signed in with; `None` for a guest.
    pub account: Option<AccountSession>,
    /// Put out by a moderator or the server, not gone by itself: their disconnect is an
    /// exit, and whoever keyed them starts a new chain (`session::eject`).
    pub ejected: bool,
    /// Told to go (`session::force_disconnect`): its connection's loop handles nothing more.
    pub closing: bool,
    /// Writers who asked this follower to open a session (`OpenSessions`) and have had no
    /// hello: a `SessionHello` goes only to one of these, once.
    pub session_asked: HashSet<UserId>,
    /// This user answers requests for recent channel chat. Told to the server
    /// only so a member list can show who asking would reach; the server has
    /// always seen the requests themselves go past.
    pub shares_history: bool,
    /// Failed AdminLogin attempts; the third closes the connection.
    pub admin_login_failures: u8,
    /// Woken by an admin kick/ban: the connection loop exits and cleans up.
    pub close: std::sync::Arc<tokio::sync::Notify>,
    /// Rate limiter for channel history requests (each one makes a peer
    /// encrypt and send up to ~48 KiB). The burst covers a connect that
    /// auto-joins every text channel on the server and asks each channel's
    /// sharers — so it is sized from the channel budget, not a fixed number.
    pub history_request_rate: RateLimiter,
    /// Rate limiter for UDP voice packets (55 pkt/s — 50fps + margin).
    pub voice_rate: RateLimiter,
    /// Rate limiter for position beacons (12 pkt/s — senders coalesce to 10 Hz).
    /// Separate from voice so positions cannot eat the voice budget.
    pub position_rate: RateLimiter,
    /// What it may fan out as a sharer: share video per fragment, share sound on its own
    /// (`media::ShareBudget`).
    pub share_budget: crate::media::ShareBudget,
    /// What it may fan out of its camera (`media::FrameBudget::camera`), apart from its share.
    pub camera_budget: crate::media::FrameBudget,
    /// Global rate limiter for all TCP messages (50 msg/s burst).
    pub global_rate: RateLimiter,
    /// Rate limiter for channel password attempts (3 burst, 1/s refill).
    pub password_attempt_rate: RateLimiter,
    /// Rate limiter for chat messages (channel + DM).
    pub chat_rate: RateLimiter,
    /// Account requests (the database work behind kept messages and the
    /// vault): 10 a second, 30 at once.
    pub account_rate: RateLimiter,
    /// Reads of the stored log: a browser reads its conversations back after
    /// every reload, and that must not refuse the writes (or uploads) sharing
    /// `account_rate` meanwhile. Bounded queries, so a larger budget.
    pub log_read_rate: RateLimiter,
    /// Display names and pictures asked for. A member list asks for all it shows,
    /// and pictures are the larger part: its own budget, not `account_rate`.
    pub profile_rate: RateLimiter,
    /// Asking who takes a report: each ask reads the groups of a relay with
    /// accounts, and nobody reports twice a minute for long.
    pub report_rate: RateLimiter,
    /// Searching what came from Discord: each request reads rows for up to a fifth of a
    /// second, so it has its own small budget.
    pub archive_search_rate: RateLimiter,
    /// Rate limiter for keyframe requests relayed *to* this user as a sharer
    /// (each one forces an IDR); per share, so many viewers losing the same
    /// frames cannot storm the sharer.
    pub keyframe_relay_rate: RateLimiter,
    /// Rate limiter for this user's frame-loss reports as a viewer.
    pub loss_report_rate: RateLimiter,
    /// Keyframe requests relayed to this user as a camera's sender: per camera, as
    /// `keyframe_relay_rate` is per share.
    pub camera_key_rate: RateLimiter,
    /// This user's `CameraLossReport`s as a viewer: one per watched camera every 2 s.
    pub camera_loss_rate: RateLimiter,
    /// This user's `WatchScreenShare`: each takes the `channels` write lock, and may start the
    /// sharer's encoder. A stop spends nothing and is never refused.
    pub share_watch_rate: RateLimiter,
    /// This user's `WatchCameras`: each refans the cameras it changes. An app sends one as
    /// its tiles come on and off screen.
    pub camera_watch_rate: RateLimiter,
    /// Rate limiter for the flags a client sets about itself — muted,
    /// deafened, history sharing, its audio filter, its channel's options.
    /// None of them is expensive to store; every one of them makes the server
    /// announce something about this user to other people.
    pub state_change_rate: RateLimiter,
    /// Rate limiter for the audio filter a client sets in a routed channel.
    ///
    /// Its own, and not the "something about me changed" budget it used to
    /// share: this one announces nothing and stores one bounded set, but it is
    /// driven by a game and changes whenever who the player can hear changes —
    /// `docs/SDK.md` puts that at up to 20 times a second. At 2/s the surplus
    /// was dropped without a word, which leaves the relay culling by a filter
    /// the game has moved on from: somebody standing next to you that you
    /// cannot hear, and nothing on either screen to say why.
    pub audio_filter_rate: RateLimiter,
    /// Rate limiter for joining and leaving channels, of either kind.
    ///
    /// Every one of them is a broadcast over every session on the server —
    /// twice, for a voice channel, which is a leave and a join. A text
    /// subscription does not bound itself by being a move, and a voice join
    /// only looks as though it does: asking for the room you are already in
    /// changes nothing, but flapping between two rooms is two broadcasts a
    /// time for as long as you keep asking.
    pub join_rate: RateLimiter,
    /// Rate limiter for *answering* a history request: the budget of the
    /// member being asked. `history_request_rate` bounds one asker;
    /// this is what stops every member of a channel asking the same person at
    /// the same time, each request costing them an encrypt and up to ~48 KiB.
    pub history_serve_rate: RateLimiter,
    /// Rate limiters for sender-key and media-key distributions relayed on
    /// this user's behalf, **one per person they distribute to**.
    ///
    /// Each relayed key takes a slot in the target's 256-deep control queue,
    /// and a full queue drops whatever arrives next — so without a budget,
    /// whoever distributes fastest decides whose messages get through. But the
    /// cost lands on the *target*, and the shape of honest traffic is exactly
    /// the opposite of the attack: a client hands a key to every member of
    /// every channel it shares with them, which is a wide burst at many people
    /// and never a burst at one. A single budget could only be set wide enough
    /// for the first or tight enough for the second. Per target it is both.
    ///
    /// An entry appears only once the pair has passed the membership check, so
    /// the map is bounded by the people this user actually shares a channel
    /// with. Limiters that have refilled are pruned as it grows (`may_relay_key_to`):
    /// they say nothing a new one would not, and a departed user's refills too.
    /// What each address may still send this session, in bytes (`takes_from`).
    received: HashMap<(IpAddr, Budget), RateLimiter>,
    pub key_relay_rate: HashMap<UserId, RateLimiter>,
    /// The size at which `key_relay_rate` is next pruned: doubled each time, so a map of
    /// live limiters is not walked again at every new target.
    pub(crate) key_relay_prune_at: usize,
    /// The burst each of those limiters starts with: a sender key per channel
    /// this server can hold, plus the media key and room for a re-key or two.
    pub(crate) key_relay_burst: f64,
    /// Rate limiter for channel creation.
    pub create_channel_rate: RateLimiter,
    /// `KeyCheck`s: one before each post that needs one, and it can list everybody.
    pub key_check_rate: RateLimiter,
    /// Asking who is in a channel: each answer builds and sorts the list, and can be
    /// megabytes. One per channel in a burst, which a sweep takes, and more for long lists.
    pub roster_rate: RateLimiter,
    /// Bytes of text channel posts: a post goes to everyone online, whatever it weighs.
    pub post_bytes_rate: RateLimiter,
    /// `RenewSessionKeys`: stored, told to nobody, and one a key job at most from an honest
    /// app, whose old keys go a minute later, so an honest one must not hit this.
    pub renew_keys_rate: RateLimiter,
    /// Rate limiter for pre-key uploads.
    pub prekey_rate: RateLimiter,
    /// Rate limiter for pre-key bundle requests (each consumes a target's one-time key).
    pub prekey_bundle_rate: RateLimiter,
    /// Whether this user is currently screen sharing.
    pub is_screen_sharing: bool,
    /// The channels where this member may only listen and read: their gate
    /// names who speaks, and they are not one (`gates`). Set on every join
    /// and when a gate or their groups change, so voice checks no gate.
    pub listen_only: HashSet<ChannelId>,
    /// What keeps them from speaking anywhere on this server now (`restrict`).
    pub silence: crate::restrict::Silence,
    /// The user_id of the screenshare this user is currently watching (if any).
    pub watching_screenshare: Option<UserId>,
    /// The cameras this user watches (`WatchCameras`, at most `[media] cameras_watched`), in
    /// its channel.
    pub watching_cameras: HashSet<UserId>,
    /// This connection is the TCP tunnel (`tunnel.rs`): it reaches no edge, since what keeps
    /// it off UDP to the relay keeps it off UDP to an edge too, so it watches from here.
    pub tunnel: bool,
    /// What the relay counts of this session's voice, as a talker and as a listener, for
    /// the talker's `VoiceLossSummary` (protocol 27, `voice_loss`).
    pub voice_link: crate::voice_loss::VoiceLink,
    /// Its video link as a viewer (`video_link`): its transport's media pumps hold the same
    /// one from its authentication on (`carry_video_on`). Every keyframe asked for it goes
    /// through it. A fresh one until then, and for sessions without a transport (tests).
    pub video_link: std::sync::Arc<crate::video_link::ViewerLink>,
    /// `ClientMessage::EdgeFailed`: one in 2 s. The app sends one per 10 s of silence.
    pub edge_failed_rate: RateLimiter,
    /// The edges that failed this viewer lately, with when: none of them is picked for it
    /// again for `pool::AVOID_FOR`. At most `pool::MAX_AVOID`.
    pub edge_avoid: Vec<(String, Instant)>,
    /// The group key's asks (plan 1b), each refused `RATE` past its budget, which the app
    /// paces: `EpochFetch` 10/s after a burst of 50 (one token a frame, however many past
    /// epochs it names), `EpochBlobWanted` 20/s, `EpochNames` 1/s (a connect into a few
    /// gated channels asks each once).
    pub gk_fetch_rate: RateLimiter,
    pub gk_blob_rate: RateLimiter,
    pub gk_names_rate: RateLimiter,
    /// `EpochListsWanted` and `KeyringWanted`, a keyholder's: 20/s after a burst of 100. One
    /// that takes a large group over asks its lists 64 at a time, all at once.
    pub gk_keyholder_rate: RateLimiter,
    /// `EpochPost`s: `chat_rate`'s 5 a second, but 32 at once, since an app sends everything
    /// of the last `HOLD_MS` at once after `OLD_EPOCH` or `RATE`, and every post it held
    /// while it waited for its key (writer.rs `flush`); a post refused here is lost to it.
    pub gk_post_rate: RateLimiter,
    /// `KeyholdVolunteer{on}`: 1 a minute after a burst of 4 (plan 1b). A browser offers
    /// each time its page is shown or hidden or a call begins or ends (`BROWSER_BUSY`);
    /// past the budget its newest offer is held, not refused.
    pub gk_volunteer_rate: RateLimiter,
    /// The newest `KeyholdVolunteer{on}` past its budget: it goes at the first keepalive
    /// tick with a token (`gk_volunteer_late`), unless an `off` came after it. Refused, the
    /// app would think itself offered for good (a refusal names no group it could place).
    pub gk_volunteer_held: Option<voipc_protocol::messages::ClientMessage>,
    /// The last `KeyholdVolunteer` let through was `on`: an `off` changes nothing otherwise.
    pub gk_volunteered: bool,
    /// When an `EpochFloorAhead` went last, per group (plan 1b: 1 a minute a group).
    pub gk_ahead: HashMap<String, Instant>,
    /// This connection's last `EpochPost` still waiting on its group's task (a blob does):
    /// the next one waits behind it, so its posts keep their order while its other frames
    /// are read on (plan 2a: never a blocked session).
    pub gk_post_tail: Option<tokio::sync::oneshot::Receiver<()>>,
    /// An old key path was refused on this connection already (plan 2k): told once.
    pub gk_legacy_told: bool,

    // ── E2E Encryption fields ─────────────────────────────────────────
    /// Client's long-term identity public key (Curve25519). Opaque to server.
    pub identity_key: Option<Vec<u8>>,
    /// The pre-key bundle the client brought. Its `prekeys` is the pool of
    /// one-time keys: each bundle request takes one, `UploadPreKeys` refills it.
    pub bundle: Option<PreKeyBundleData>,
}

/// A connection's account: who, its l4f session (ended with the connection),
/// and what it may do now.
pub struct AccountSession {
    pub user: l4f_accounts::model::User,
    pub token: String,
    pub info: l4f_accounts::model::SessionInfo,
    pub scopes: Vec<String>,
    /// What the account was last told: a role of its waits for codes. A role
    /// given from the shell changes this and no scope (`accounts::revalidate`).
    pub needs_2fa: bool,
    /// A device-key enrolment challenge waiting for its signature, and the
    /// nonce it was issued against (kept here, never sent).
    pub device_challenge: Option<(String, [u8; 16])>,
    /// When the new-member wait starts for an account the move from Discord knows, 0 if
    /// it was served there (`placeholder::wait_start`). None: from `created_at`, as for
    /// anyone else, and always while no wait is set.
    pub wait_from: Option<i64>,
    /// Its groups and badges, read with the scopes.
    pub standing: crate::accounts::Standing,
    /// When a code last passed an admin step-up (`AdminReply::StepUp`).
    pub step_up_at: Option<std::time::Instant>,
    /// A provider's sign-in, and this connection's device then opened the vault
    /// (or made it), and when: as good as a password given then for remembering
    /// this device or turning codes on, and for nothing else. A provider alone
    /// never sets this, nor does a remembered device, so one stolen device stays
    /// what it was.
    pub vault_proven: Option<std::time::Instant>,
    /// This connection's TLS exporter (`voipc_crypto::bind`): what its proofs are bound to.
    pub binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
    /// A login-key challenge waiting for `KeyStepUp`, and its nonce (kept here, never sent).
    pub key_challenge: Option<(String, [u8; 16])>,
    /// When `KeyStepUp` last held: the password again, for the next request that wants it
    /// (`accounts::prove_recent` takes it, as it took a secret in the request).
    pub key_stepped: Option<std::time::Instant>,
    /// Signed in with the password's secret on this connection, or proved it again since
    /// (`accounts::confirm_again`), and not moved to the login key yet
    /// (`accounts::login_key_set`).
    pub by_secret: bool,
    /// Which device this is: the key it signed in with, or added since (`DeviceAdd`). None:
    /// the password or a provider, and no key yet. An app that comes back by itself takes the
    /// account over only from its own device (`accounts::in_use_elsewhere`).
    pub device: Option<Vec<u8>>,
}

impl UserSession {
    /// The video link its transport's media pumps use for it (`web::start_session`).
    pub fn carry_video_on(&mut self, link: std::sync::Arc<crate::video_link::ViewerLink>) {
        self.video_link = link;
    }

    /// The relay account this session signed in with, if any.
    pub fn account_id(&self) -> Option<[u8; 16]> {
        self.account.as_ref().map(|a| a.user.id.0)
    }

    /// The badges this member shows, where `account` (as `account_shown`
    /// gave it) shows too.
    pub fn badges_with(&self, account: Option<[u8; 16]>) -> Vec<String> {
        match (&self.account, account) {
            (Some(a), Some(_)) => a.standing.badges.clone(),
            _ => Vec::new(),
        }
    }

    /// Admin (`*`, or the admin token without accounts) or the privilege.
    pub fn can(&self, p: crate::accounts::Powers) -> bool {
        self.is_admin || self.powers.has(p)
    }

    /// The account's roles as `scopes` say: its powers, and the scopes kept
    /// to compare against later (`accounts::revalidate`). The one place they
    /// are set, at sign-in and after a change alike.
    pub fn set_scopes(&mut self, user: l4f_accounts::model::User, scopes: Vec<String>) {
        self.is_admin = crate::accounts::is_star(&scopes);
        self.is_moderator = crate::accounts::holds_power(&scopes);
        self.powers = crate::accounts::Powers::of(&scopes);
        if let Some(a) = self.account.as_mut() {
            a.user = user;
            a.scopes = scopes;
        }
    }

    /// Whether a moderator's kick or ban spares them: someone with privileges, also one whose
    /// privileges wait for two-factor codes (`is_moderator` is false until then).
    pub fn is_spared(&self) -> bool {
        self.is_admin || self.is_moderator || self.holds_role()
    }

    /// Whether their account holds a group with privileges, codes or not: an address ban
    /// lets them past.
    pub fn holds_role(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.needs_2fa || crate::accounts::holds_power(&a.scopes))
    }

    /// Put out: nothing they still have under way may use a privilege, and no read of the
    /// database that is late gives one back.
    pub fn strip_powers(&mut self) {
        self.is_admin = false;
        self.is_moderator = false;
        self.powers = Default::default();
        self.scope_written = u64::MAX;
        if let Some(a) = self.account.as_mut() {
            a.scopes.clear();
            a.step_up_at = None;
        }
    }

    /// A session with every budget at full, as a client that has just
    /// authenticated gets it.
    ///
    /// One place, because the numbers are an argument with each other — the
    /// control-message rate bounds all of them, and the per-message ones are
    /// sized against what an honest client does on a busy connect — and two
    /// copies of that argument drift.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        user_id: UserId,
        username: String,
        control_tx: ControlTx,
        media_tx: mpsc::Sender<Bytes>,
        peer_ip: IpAddr,
        max_users: u32,
        channel_budget: u32,
    ) -> Self {
        Self {
            user_id,
            username,
            channel_id: 0,
            is_muted: false,
            is_deafened: false,
            control_tx,
            media_tx,
            peer_ip,
            is_admin: false,
            is_moderator: false,
            powers: Default::default(),
            scope_read: 0,
            scope_written: 0,
            account: None,
            ejected: false,
            closing: false,
            session_asked: HashSet::new(),
            shares_history: false,
            admin_login_failures: 0,
            close: Default::default(),
            // Asking the members who share for a channel's recent chat. A
            // connect that lands in a voice channel and every auto-joined text
            // channel asks a few people in each, so the burst is the whole
            // connect and the refill is a person pressing the history button.
            // `HISTORY_SOURCES` members per channel, every channel this server
            // can hold: a client is not limited in how many text channels it
            // subscribes to, so neither is the budget that pays for them.
            history_request_rate: RateLimiter::new(
                voipc_crypto::HISTORY_SOURCES as f64 * (channel_budget as f64 + 1.0),
                2.0,
            ),
            voice_rate: RateLimiter::new(55.0, 55.0),
            // Position beacons: senders coalesce to 10 Hz, so 12/s with a
            // matching burst is plenty and keeps them off the voice budget.
            position_rate: RateLimiter::new(12.0, 12.0),
            // Its numbers and why, beside the rules that spend it
            share_budget: Default::default(),
            camera_budget: crate::media::FrameBudget::camera(),
            // The one budget both ends know about: clients pace themselves
            // just under it (codec.rs CONTROL_MSGS_PER_SEC).
            global_rate: RateLimiter::new(
                voipc_protocol::codec::CONTROL_MSGS_PER_SEC as f64,
                voipc_protocol::codec::CONTROL_MSGS_PER_SEC as f64,
            ),
            password_attempt_rate: RateLimiter::new(3.0, 1.0),
            chat_rate: RateLimiter::new(5.0, 5.0),
            account_rate: RateLimiter::new(30.0, 10.0),
            log_read_rate: RateLimiter::new(60.0, 20.0),
            profile_rate: RateLimiter::new(40.0, 10.0),
            report_rate: RateLimiter::new(4.0, 1.0 / 30.0),
            archive_search_rate: RateLimiter::new(10.0, 1.0),
            keyframe_relay_rate: RateLimiter::new(2.0, 1.0),
            loss_report_rate: RateLimiter::new(2.0, 1.0),
            camera_key_rate: RateLimiter::new(2.0, 1.0),
            // Nine cameras each every 2 s, with room to spare
            camera_loss_rate: RateLimiter::new(9.0, 6.0),
            // Faster than anyone clicks from one share to the next
            share_watch_rate: RateLimiter::new(10.0, 2.0),
            camera_watch_rate: RateLimiter::new(10.0, 4.0),
            // Everything a client says about itself — muted, deafened, sharing
            // history, its audio filter, its channel's options — is cheap to
            // store and expensive to announce. 8 in a burst covers a client
            // settling in on connect; 2/s is faster than anyone clicks.
            state_change_rate: RateLimiter::new(8.0, 2.0),
            // The SDK's documented ceiling is 20 updates a second and a real
            // mod sends 4–10, so this keeps up with the fastest of them while
            // still being a bound. Cheap to serve: a truncate, a sort and one
            // map write, no fan-out.
            audio_filter_rate: RateLimiter::new(20.0, 20.0),
            // Joins and leaves. The burst is every channel on the server plus
            // the voice room and a little slack, because a connect that
            // auto-joins them all does exactly that and a client refused here
            // is a text channel that silently never opens; 2/s afterwards is a
            // person changing their mind, not a client making us broadcast to
            // everybody twice a second.
            join_rate: RateLimiter::new(channel_budget as f64 + 4.0, 2.0),
            // Answering history requests, as the one being asked. 6 in a burst
            // covers a full channel arriving at once; the slow refill is the
            // point — a second wave of askers costs the same person another
            // ~48 KiB of encrypting each.
            history_serve_rate: RateLimiter::new(6.0, 0.5),
            received: HashMap::new(),
            key_relay_rate: HashMap::new(),
            key_relay_prune_at: KEY_RELAY_PRUNE_AT,
            key_relay_burst: channel_budget as f64 + 8.0,
            create_channel_rate: RateLimiter::new(1.0, 0.2),
            key_check_rate: RateLimiter::new(channel_budget as f64 + 8.0, 5.0),
            roster_rate: RateLimiter::new(channel_budget as f64 + 8.0, 5.0),
            post_bytes_rate: RateLimiter::new(64.0 * 1024.0, 4.0 * 1024.0),
            renew_keys_rate: RateLimiter::new(8.0, 1.0),
            prekey_rate: RateLimiter::new(1.0, 0.2),
            // One bundle per person on the server, in a burst, because that is
            // what arriving costs: a pairwise session with everybody, for DMs
            // and for the keys. Draining somebody's one-time pre-keys is not
            // what this guards — running out is answered with a bundle that
            // has none, which X3DH accepts. Past 10,000, though, what it guards is the
            // relay's egress: 1.7 KB a bundle, 32 guests an address.
            // shortcut: past 10,000 a newcomer reaches the rest at 10 a second; the group
            // key (scale plan Track C) ends the pairwise arrival this pays for.
            prekey_bundle_rate: RateLimiter::new(max_users.clamp(16, 10_000) as f64, 10.0),
            is_screen_sharing: false,
            listen_only: HashSet::new(),
            silence: Default::default(),
            watching_screenshare: None,
            watching_cameras: HashSet::new(),
            tunnel: false,
            voice_link: Default::default(),
            video_link: Default::default(),
            edge_failed_rate: RateLimiter::new(1.0, 0.5),
            edge_avoid: Vec::new(),
            gk_fetch_rate: RateLimiter::new(50.0, 10.0),
            gk_blob_rate: RateLimiter::new(20.0, 20.0),
            gk_names_rate: RateLimiter::new(4.0, 1.0),
            gk_keyholder_rate: RateLimiter::new(100.0, 20.0),
            gk_post_rate: RateLimiter::new(32.0, 5.0),
            gk_volunteer_rate: RateLimiter::new(4.0, 1.0 / 60.0),
            gk_volunteer_held: None,
            gk_volunteered: false,
            gk_ahead: HashMap::new(),
            gk_post_tail: None,
            gk_legacy_told: false,
            identity_key: None,
            bundle: None,
        }
    }

    /// This member as a row of `channel_id`'s list.
    pub(crate) fn row_in(
        &self,
        channel_id: ChannelId,
        username: String,
        account: Option<[u8; 16]>,
    ) -> UserInfo {
        UserInfo {
            user_id: self.user_id,
            username,
            // The channel being listed, not the one the member stands
            // in: for a text channel those differ, and handing out the
            // voice room would tie an anonymous channel's pseudonym to
            // a roster where the same person appears under their name.
            channel_id,
            is_muted: self.is_muted,
            is_deafened: self.is_deafened,
            is_screen_sharing: self.is_screen_sharing,
            is_admin: self.is_admin,
            shares_history: self.shares_history,
            account,
            is_moderator: self.powers.has(crate::accounts::Powers::CHANNELS),
            badges: self.badges_with(account),
        }
    }

    /// Whether `bytes` from `sender` at `ip` may go to this session (`RECEIVED_BURST`), a
    /// `key` or talk.
    pub fn takes_from(&mut self, ip: IpAddr, sender: SessionId, key: bool, bytes: usize) -> bool {
        if key && bytes <= SMALL_KEY {
            return self.spend_received(ip, Budget::Keys, 1.0, bytes);
        }
        self.spend_received(ip, Budget::One(sender), ONE_SENDER, bytes)
            && self.spend_received(ip, Budget::Talk, 1.0, bytes)
    }

    /// `bytes` off a budget of `share` of the whole.
    fn spend_received(&mut self, ip: IpAddr, budget: Budget, share: f64, bytes: usize) -> bool {
        let of = (voipc_relay_rate::limit_key(ip), budget);
        if self.received.len() >= RECEIVED_PRUNE_AT && !self.received.contains_key(&of) {
            self.received.retain(|_, budget| !budget.is_full());
        }
        self.received
            .entry(of)
            .or_insert_with(|| RateLimiter::new(share * RECEIVED_BURST, share * RECEIVED_REFILL))
            .try_consume_n(bytes as f64)
    }

    /// Spend one of this session's key-relay tokens for `target`.
    ///
    /// Call it only once the pair has passed the membership check: that is
    /// what keeps the map to people this user really shares a channel with.
    pub fn may_relay_key_to(&mut self, target: UserId) -> bool {
        if self.key_relay_rate.len() >= self.key_relay_prune_at
            && !self.key_relay_rate.contains_key(&target)
        {
            self.key_relay_rate.retain(|_, limiter| !limiter.is_full());
            self.key_relay_prune_at = KEY_RELAY_PRUNE_AT.max(2 * self.key_relay_rate.len());
        }
        let burst = self.key_relay_burst;
        self.key_relay_rate
            .entry(target)
            .or_insert_with(|| RateLimiter::new(burst, KEY_RELAY_REFILL))
            .try_consume()
    }
}

/// What the sessions of one address may send one person in direct messages, histories and
/// keys, in bytes: this much at once…
///
/// Each of those budgets counts messages, of up to 60 KiB, and each sender has its own. Many
/// guests of one address together filled somebody's link that way, and past what their queue
/// holds ended their connection. A burst takes the chat of every channel from a few members
/// behind one address, or some hundred keys.
const RECEIVED_BURST: f64 = 2.0 * 1024.0 * 1024.0;

/// …and this much a second after it.
const RECEIVED_REFILL: f64 = 64.0 * 1024.0;

/// Below this many budgets `received` is never pruned.
const RECEIVED_PRUNE_AT: usize = 256;

/// The most of its address's talk one sender may use up, so its neighbours still get through.
const ONE_SENDER: f64 = 0.75;

/// A key up to this size has a budget apart from talk: one that does not arrive is not sent
/// again, and its receiver cannot read or hear the sender. The largest real one, in a first
/// message with its Kyber part, is well under it; a larger "key" counts as talk.
const SMALL_KEY: usize = 4 * 1024;

/// What one address's bytes to a session are counted under.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Budget {
    Talk,
    Keys,
    One(SessionId),
}

/// How many key distributions one member may aim at one other member a second.
///
/// The *burst* is per session and sized from the channel budget
/// (`UserSession::key_relay_burst`): a sender key per channel the two might
/// share, the media key, and room for a re-key or two on top. This is what
/// follows it, and nothing honest sustains a rate to one person at all — a key
/// is handed over once per channel and then only when somebody leaves.
pub(super) const KEY_RELAY_REFILL: f64 = 2.0;

/// Below this many targets `key_relay_rate` is never pruned.
pub(super) const KEY_RELAY_PRUNE_AT: usize = 1024;

/// Writers a follower may have asked of it at once (`session_asked`). Past that the set is
/// emptied, departed writers' entries with the rest.
/// shortcut: a writer still waiting then has its hello refused and asks again; prune by who is
/// online instead if a relay ever sees this.
pub const MAX_ASKED: usize = 4096;
