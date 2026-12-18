//! A note on `#[serde(default)]` in the wire types: it only helps JSON
//! callers (the browser builds messages as JS objects and may leave a field
//! out). On the wire, postcard is positional, so it never lets an older and a
//! newer layout read each other: every layout change is a protocol bump, which
//! `tests/golden.rs` enforces.

use serde::{Deserialize, Serialize};

use crate::gk::{
    CommitPiece, DuePiece, EndorsedPair, EpochRef, FloorRef, GkChainKey, GkMember, GkWriter,
    HeaderIn, InPiece, KeyringPiece, ListIn, NamesPiece, NamesRef, RowMaker, SeedWelcomeOut,
    SelfRowIn, VoiceSeatsPiece, WalkLinkIn,
};
use crate::types::*;

/// Messages sent from client to server over the control stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMessage {
    /// Initial authentication. First message on the control stream.
    Authenticate {
        username: String,
        /// Protocol version for forward compatibility.
        protocol_version: u32,
        /// Application version (e.g. "0.1.0"). Must match server version.
        #[serde(default)]
        app_version: String,
        /// Client's long-term identity public key (32-byte Curve25519).
        #[serde(default)]
        identity_key: Option<Vec<u8>>,
        /// Initial pre-key bundle for other users to establish sessions.
        #[serde(default)]
        prekey_bundle: Option<PreKeyBundleData>,
        /// Sign in to a relay account (protocol v11); `None` is a guest. An
        /// account's keys come later, in `AuthContinue::Keys`: a new device
        /// only has its identity once it has opened the vault.
        #[serde(default)]
        account: Option<AccountStart>,
    },

    /// Request to join a specific channel (with optional password).
    ///
    /// A voice channel is a move: the user leaves the one they were in. A text
    /// channel is a subscription, added to whatever they are already in.
    JoinChannel {
        channel_id: ChannelId,
        password: Option<String>,
    },

    /// Unsubscribe from a text channel (protocol v9). Leaving a voice channel
    /// is still `JoinChannel { channel_id: 0 }`; this is refused for one.
    LeaveChannel { channel_id: ChannelId },

    /// Create a new channel.
    CreateChannel {
        name: String,
        password: Option<String>,
        /// Positional audio mode. A server with proximity chat disabled
        /// refuses anything but Off with a ChannelError.
        #[serde(default)]
        proximity: ProximityMode,
        /// Members see each other under random pseudonyms (protocol v7).
        #[serde(default)]
        anonymous: bool,
        /// A text channel rather than a voice room (protocol v9).
        #[serde(default)]
        text: bool,
    },

    /// Client is disconnecting gracefully.
    Disconnect,

    /// Client toggled their mute state (informational for other users).
    SetMuted { muted: bool },

    /// Client toggled their deafen state (informational for other users).
    SetDeafened { deafened: bool },

    /// Client will (or will no longer) answer requests for recent channel chat
    /// (protocol v9). Sent once after authenticating and on every change, the
    /// same way mute and deafen are.
    SetHistorySharing { enabled: bool },

    /// Request the full channel list.
    RequestChannelList,

    /// Ping for latency measurement.
    Ping { timestamp: u64 },

    /// Change the password of a channel (creator only).
    SetChannelPassword {
        channel_id: ChannelId,
        password: Option<String>,
    },

    /// Change the positional audio mode of a channel (creator or admin;
    /// persistent channels admin only). Answered with ChannelUpdated or
    /// ChannelError.
    SetChannelProximity {
        channel_id: ChannelId,
        proximity: ProximityMode,
    },

    /// Change the other channel options (creator or admin; persistent
    /// channels admin only). `None` leaves an option as it is. Answered with
    /// ChannelUpdated or ChannelError.
    SetChannelOptions {
        channel_id: ChannelId,
        options: ChannelOptions,
    },

    /// Kick a user from a channel (creator only).
    KickUser {
        channel_id: ChannelId,
        user_id: UserId,
    },

    /// The people this client wants to hear, by user id, in a channel whose
    /// `routed` flag is on. `None` (the default everywhere else) means "all of
    /// them", which is how every channel behaved before protocol v8.
    ///
    /// This is the one message that tells the relay anything about who hears
    /// whom, and it is self-declared: it saves bandwidth and decoders in a
    /// channel a game has spread over a map. It is **not** a security
    /// boundary — a patched client simply asks for everyone. The enforcing
    /// half is the game server's own `POST /game/v1/routes`.
    SetAudioFilter { allow: Option<Vec<UserId>> },

    /// Request the user list of a channel without joining it (preview).
    RequestChannelUsers { channel_id: ChannelId },

    /// Invite a user to your channel: its creator, or a holder of `voipc:channels`
    /// standing in it (protocol v19).
    SendInvite {
        channel_id: ChannelId,
        target_user_id: UserId,
    },

    /// Accept a pending channel invite.
    AcceptInvite { channel_id: ChannelId },

    /// Decline a pending channel invite.
    DeclineInvite { channel_id: ChannelId },

    /// Start sharing screen. Server notifies channel but sharer waits for viewers.
    StartScreenShare {
        /// Capture source identifier (display/window id from enumeration).
        source: String,
        /// Desired resolution height: 480, 720, or 1080.
        resolution: u16,
        /// Codec every frame of this share is encoded with. postcard is
        /// positional, so this is not an optional field on the wire — client
        /// and server of the same protocol version always agree on it.
        codec: VideoCodec,
        /// The share's sound (0x15) and picture (0x13/0x14) timestamps are read off one
        /// clock at the sharer (protocol 28), so a viewer may hold one to the other. The
        /// relay hands it to each viewer in `WatchingScreenShare`; false: no such promise
        /// (every share before 28), and a viewer holds nothing.
        #[serde(default)]
        same_clock: bool,
    },

    /// Stop sharing screen.
    StopScreenShare,

    /// Start watching a specific user's screen share (one at a time).
    WatchScreenShare {
        sharer_user_id: UserId,
        /// The codecs this viewer decodes, as a set of `VideoCodec::bit` (protocol 28):
        /// a sharer picks AV1 only when every viewer has it. Empty: said nothing.
        #[serde(default)]
        decodes: u16,
    },

    /// Stop watching the current screen share.
    StopWatchingScreenShare,

    /// Request a keyframe from the sharer (on join or after packet loss).
    RequestKeyframe { sharer_user_id: UserId },

    // ── E2E Encryption messages ───────────────────────────────────────
    /// Request another user's pre-key bundle for session establishment.
    RequestPreKeyBundle { target_user_id: UserId },

    /// Upload replenished one-time pre-keys to the server.
    UploadPreKeys { prekeys: Vec<OneTimePreKey> },

    /// Send an encrypted direct message using Signal Protocol.
    SendEncryptedDirectMessage {
        target_user_id: UserId,
        /// Signal Protocol ciphertext.
        ciphertext: Vec<u8>,
        /// 1 = PreKeySignalMessage, 2 = SignalMessage.
        message_type: u8,
    },

    /// Send an encrypted channel message using Sender Keys.
    SendEncryptedChannelMessage {
        /// The channel to send to (protocol v9). A user can be in several text
        /// channels at once, so the server can no longer infer it from the
        /// session; it checks membership instead.
        channel_id: ChannelId,
        /// SenderKeyMessage ciphertext.
        ciphertext: Vec<u8>,
    },

    /// Distribute a sender key to a channel member (for group encryption).
    /// The distribution_message is pairwise-encrypted via the Signal session.
    DistributeSenderKey {
        channel_id: ChannelId,
        target_user_id: UserId,
        /// Pairwise-encrypted SenderKeyDistributionMessage.
        distribution_message: Vec<u8>,
        /// 1 = PreKeySignalMessage, 2 = SignalMessage.
        #[serde(default)]
        message_type: u8,
    },

    /// Distribute a media encryption key to a channel member.
    DistributeMediaKey {
        channel_id: ChannelId,
        target_user_id: UserId,
        /// `MediaKey::to_bytes()` encrypted with the pairwise Signal session.
        encrypted_media_key: Vec<u8>,
        /// 1 = PreKeySignalMessage, 2 = SignalMessage.
        message_type: u8,
    },

    /// Poke another user (like TeamSpeak). Shows a popup + sound on their end.
    /// Message is encrypted with the pairwise Signal session.
    SendPoke {
        target_user_id: UserId,
        ciphertext: Vec<u8>,
        message_type: u8,
    },

    // ── Moderation (admin token session) ─────────────────────────────
    /// Turn this session into a server admin with the server's admin token.
    AdminLogin { token: String },

    /// Disconnect a user from the server (admin only).
    AdminKick { user_id: UserId, reason: String },

    /// Disconnect a user and ban their address; with `account`, their account
    /// too, where they signed in with one (admin or moderator; a moderator
    /// bans people without a role only). `duration_secs` 0 = permanent.
    AdminBan {
        user_id: UserId,
        reason: String,
        duration_secs: u32,
        account: bool,
    },

    /// Lift a ban, by its `BanInfo.id` (admin only).
    AdminUnban { id: u64 },

    /// Request the list of active bans (admin only). A relay before protocol 20 answers
    /// all of it, or nothing past a frame's worth; one at 20 answers the first page.
    AdminListBans,

    /// Ban an account by name, online or not (admin only). `duration_secs` 0
    /// = permanent.
    AdminBanAccount {
        name: String,
        reason: String,
        duration_secs: u32,
    },

    // ── Channel history hand-off (E2E) ───────────────────────────────
    /// Ask a channel member to share recent channel chat with us.
    RequestChannelHistory {
        channel_id: ChannelId,
        target_user_id: UserId,
    },

    /// Recent channel chat for a newcomer, encrypted with the pairwise
    /// Signal session (JSON `{ v, messages: [...] }` inside).
    SendChannelHistory {
        channel_id: ChannelId,
        target_user_id: UserId,
        ciphertext: Vec<u8>,
        /// 1 = PreKeySignalMessage, 2 = SignalMessage.
        message_type: u8,
    },

    // ── Screen share congestion control ──────────────────────────────
    /// A viewer saw frame loss in the last reporting window (~2 s). Relayed
    /// to the sharer, which lowers bitrate/fps instead of storming keyframes.
    VideoLossReport {
        sharer_user_id: UserId,
        frames_dropped: u32,
        frames_received: u32,
    },

    // ── Accounts (protocol v11) ──────────────────────────────────────
    /// The client's next step of an account sign-in, answering an `AuthStep`.
    AuthContinue(AuthContinue),

    /// Managing the signed-in account: device keys, codes, the vault.
    Account(AccountRequest),

    // ── Files (protocol v13) ─────────────────────────────────────────
    // Only the negotiation travels here; the bytes go over HTTPS
    // (`PUT`/`GET /f/v1/<hash>` on the TLS port) with the ticket it hands out.
    /// Store the `size`-byte blob of a sealed file under its id, `hash`, for a
    /// message in `conv`. Answered with `FileUploadReady` (upload it),
    /// `FileStored` (the relay has it already) or `FileRefused`; or, while
    /// another member's upload of it is under way, with nothing yet:
    /// `FileStored` when that lands, `FileUploadReady` if it passes to you. A
    /// member answering `FileWanted` sends this too.
    FileUpload {
        conv: FileConv,
        size: u64,
        hash: [u8; 32],
    },

    /// Fetch the blob `hash` of a message in `conv`. Answered with
    /// `FileReady`, with `FileSeeking` and later `FileReady` or
    /// `FileUnavailable`, or with `FileRefused`.
    FileFetch { conv: FileConv, hash: [u8; 32] },

    /// Give up an upload or a fetch of `hash`: its ticket is spent, and an
    /// upload slot passes to the next member waiting with the same file.
    FileCancel { hash: [u8; 32] },

    // ── Emotes (protocol v14) ────────────────────────────────────────
    // Admins only; the files go over HTTPS (`PUT`/`GET /e/v1/<hash>`).
    /// Add `emote`, whose file is `emote.len` bytes. Answered with
    /// `EmoteTicket` (upload it; the same add again while that ticket is open
    /// gets it again), or at once with the new `EmoteList` when the relay holds
    /// that file already (a rename), or with `EmoteError`.
    EmoteAdd { emote: Emote },

    /// Remove the emotes and stickers of these names (v15: any number, one
    /// list after). Names it does not have are named in one `EmoteError`.
    EmoteRemove { names: Vec<String> },

    /// Whether members may send stickers.
    EmoteStickers { on: bool },

    /// Call the emote or sticker `from` by the name `to`: the same file, in
    /// the same place in the list.
    EmoteRename { from: String, to: String },

    /// Put these emotes and stickers in `pack`, and/or make them stickers or
    /// emotes (protocol v15): all of them or, with an `EmoteError`, none.
    EmoteMove {
        names: Vec<String>,
        pack: Option<String>,
        sticker: Option<bool>,
    },
    /// Display names and pictures of these accounts, at most `MAX_PROFILES_ASKED`
    /// (protocol v18). `ServerMessage::Profiles` answers.
    ProfilesGet { accounts: Vec<[u8; 16]> },
    /// `ServerMessage::ProfilePicture` answers (protocol v18).
    ProfilePictureGet { hash: [u8; 32] },
    /// Restrict a member (protocol v19). Both false lifts. `duration_secs` 0: until
    /// lifted. Answered by `ServerMessage::Restrictions` to everyone, or `AdminError`.
    AdminRestrict {
        user_id: UserId,
        voice: bool,
        text: bool,
        duration_secs: u32,
        reason: String,
    },
    /// Who takes a report now (protocol v19). `ServerMessage::ReportTakers` answers.
    ReportTakersGet,

    /// A page of the active bans, by the name a row shows (protocol v20), for the
    /// same privilege as `AdminListBans`. `ServerMessage::AdminBansPaged` answers.
    AdminBansPage { search: String, offset: u32 },

    // ── Text channels on the live path (protocol v21) ────────────────
    // Being in a channel is one frame, nobody is told, nobody holds a key until
    // somebody writes, and a post goes only to people its writer has keyed.
    /// Follow these text channels, in one frame, ids sorted. `channels` take posts; `quiet`
    /// hold a seat and a mark, and no writer owes them a key. `ServerMessage::TextJoined`
    /// answers.
    JoinTextChannels {
        channels: Vec<ChannelId>,
        quiet: Vec<ChannelId>,
    },
    /// About to post: who do I owe my key? `restart`: everyone, for a new chain.
    /// `ServerMessage::KeysOwed` answers, and from then on posts reach everyone named.
    KeyCheck {
        channel_id: ChannelId,
        restart: bool,
    },
    /// Ask these followers, who have no session with me, to open one.
    /// `ServerMessage::SessionAsked` goes to each.
    OpenSessions {
        channel_id: ChannelId,
        targets: Vec<UserId>,
    },
    /// The first message of a session `to` asked me to open. Passed on only for that ask.
    SessionHello {
        to: UserId,
        message_type: u8,
        ciphertext: Vec<u8>,
    },
    /// My sender key, wrapped for each: `(target, message_type, ciphertext)`.
    /// `ServerMessage::TextKeyReceived` goes to each.
    DistributeSenderKeys {
        channel_id: ChannelId,
        keys: Vec<(UserId, u8, Vec<u8>)>,
    },
    /// A post from `from` came with no key, or its key failed. `reset`: drop our session
    /// and ask me to open a new one.
    KeyWanted {
        channel_id: ChannelId,
        from: UserId,
        reset: bool,
    },
    /// A page of who is in a channel, from past `after` (0 from the start).
    /// `ServerMessage::ChannelPage` answers.
    RequestChannelPage {
        channel_id: ChannelId,
        after: UserId,
    },
    /// Take these followed channels whole, or quiet. Going quiet is no exit. Going whole
    /// is answered by `ServerMessage::TextJoined`.
    SetQuiet {
        channels: Vec<ChannelId>,
        quiet: bool,
    },
    /// New keys for whoever opens a session with me from now on: a signed pre-key and a
    /// Kyber last-resort key, sent after each key job. Everything a responder used stays in
    /// its memory otherwise, so a thief with recordings would open every wrap back to the
    /// connection's start.
    RenewSessionKeys {
        signed_prekey_id: u32,
        signed_prekey: Vec<u8>,
        signed_prekey_signature: Vec<u8>,
        kyber_prekey_id: u32,
        kyber_prekey: Vec<u8>,
        kyber_prekey_signature: Vec<u8>,
    },

    // ── The lobby on a big relay (protocol v25) ─────────────────────
    /// A page of who stands in the lobby, sections first and then A-Z, from past `after`
    /// (`None` from the start). A `prefix` keeps the names that start with it, whatever
    /// their case. `ServerMessage::LobbyPage` answers. Since 25 the lobby is not sent whole.
    RequestLobbyPage {
        after: Option<LobbyCursor>,
        prefix: String,
    },
    /// Who these are, if they are online: by id, by name, by account, exact matches only,
    /// at most `MAX_LOOKUP` of all three together. `ServerMessage::Users` answers.
    LookupUsers {
        ids: Vec<UserId>,
        names: Vec<String>,
        accounts: Vec<[u8; 16]>,
    },
    /// The app shows the lobby's list. While the lobby is small, a watcher is told each
    /// join and leave there by name; past that, only `ChannelCounts`.
    WatchLobby { on: bool },
    /// What the relay carries now, for an admin: `ServerMessage::AdminLoad` answers.
    AdminLoad,

    // ── The media edge pool (protocol v26) ──────────────────────────
    /// The edge of the `WatchAt` numbered `placement` failed this viewer: no connection,
    /// no `Ready`, the edge ended the link, or no whole frame came for 10 s. The relay
    /// moves the viewer to another edge or back to itself with a new `WatchAt`. One that
    /// names an older placement is ignored, so a late word about edge A never moves the
    /// viewer off edge B.
    EdgeFailed {
        sharer_user_id: UserId,
        placement: u64,
    },

    // ── The group epoch key (protocol v26, docs/GROUP-KEY.md) ───────
    // Sent only after `ServerMessage::GroupKeys`; `gk` holds the types, codes and caps.
    /// The headers since `have` and this seat's key material: `ServerMessage::EpochIn`
    /// answers, or `EpochWait`. `at`: past epochs for kept history, at most `FETCH_AT_MAX`.
    /// `seat`: this connection's seat pair, on its first fetch that needs one and again
    /// after `NO_SEAT_KEYS`.
    EpochFetch {
        group: String,
        have: Option<FloorRef>,
        at: Vec<EpochRef>,
        seat: Option<EndorsedPair>,
    },
    /// One part of a keyholder's commit for due `due`, at most `PIECE_MAX_BYTES`; nothing
    /// applies before `last`.
    EpochCommit {
        group: String,
        due: u64,
        part: u16,
        last: bool,
        piece: CommitPiece,
    },
    /// A keyholder refusing a whole due; `why` is a `decline` code.
    EpochDecline {
        group: String,
        due: u64,
        why: u8,
        detail: String,
    },
    /// A page of a seed roll's welcomes, at most `WELCOMES_PER_FRAME`.
    EpochWelcomes {
        group: String,
        due: u64,
        gen: [u8; 16],
        seed: u32,
        welcomes: Vec<SeedWelcomeOut>,
    },
    /// The seat lists of these `(b, v)`, at most `LISTS_WANTED_MAX`: `EpochLists` answers.
    EpochListsWanted {
        group: String,
        gen: [u8; 16],
        versions: Vec<(u64, u64)>,
    },
    /// The keyring from `have`, the `(epoch, join)` it is at: `KeyringIn` answers.
    KeyringWanted {
        group: String,
        gen: [u8; 16],
        have: Option<(u32, u32)>,
    },
    /// A post under `epoch`, with this writer's blob at its first post in the epoch.
    EpochPost {
        channel_id: ChannelId,
        group: String,
        gen: [u8; 16],
        epoch: u32,
        blob: Option<Vec<u8>>,
        ciphertext: Vec<u8>,
    },
    /// A writer's blobs of `epoch`: `EpochBlob` answers.
    EpochBlobWanted {
        group: String,
        gen: [u8; 16],
        epoch: u32,
        writer: GkWriter,
    },
    /// The gated lists between two headers (each Join's `added`, each opening's that
    /// removes seats with its `removed`): `EpochNamesIn` answers.
    EpochNames {
        group: String,
        from: NamesRef,
        to: NamesRef,
    },
    /// A header past the relay's head, which this member holds.
    EpochFloorAhead { group: String, header: HeaderIn },
    /// Offer to hold keys, or stop. `platform` is a `platform` code (a browser hidden or in
    /// a call: `BROWSER_BUSY`, offered again at each change); `pair`: a desktop's keyholder
    /// pair (0x03), or the connection's seat pair (0x02).
    KeyholdVolunteer {
        on: bool,
        platform: u8,
        pair: Option<EndorsedPair>,
    },
    /// Stop holding this group's keys. `entry`: the `KX` of an own-account entry a
    /// KeyholdersReplace this device did not make swapped in.
    KeyholdResign {
        group: String,
        entry: Option<[u8; 32]>,
    },
    /// A desktop keyholder's new pair at a seat-key rotation; `old` is `tag(KX)` of its
    /// old one.
    KeyholdReplace { old: [u8; 8], pair: EndorsedPair },

    // ── Cameras (protocol v28, the camera track) ────────────────────
    // Their own messages, not a kind field on the share's: a share's loss reports never step
    // a camera, nor the other way round. Their frames are packet types 0x16/0x17 (`video`).
    // Until a relay carries cameras it answers a start with `ServerMessage::CameraRefused`.
    /// Turn this member's camera on, encoded with `codec` at `width` x `height` (the size it
    /// sends now; the picture inside the sealed frames says what it is). `same_clock`: its
    /// frames are stamped on the clock of this member's voice, as `StartScreenShare`'s.
    /// `CameraStarted` goes to the channel, or `CameraRefused` back.
    StartCamera {
        codec: VideoCodec,
        width: u16,
        height: u16,
        same_clock: bool,
    },
    /// Turn this member's camera off. `CameraStopped` goes to the channel.
    StopCamera,
    /// The cameras this viewer shows now, the whole set each time (none: watch no camera).
    /// The relay caps it. `decodes`: as `WatchScreenShare`'s.
    WatchCameras { user_ids: Vec<UserId>, decodes: u16 },
    /// A camera this viewer watches needs a keyframe (on watch, or after a lost frame).
    RequestCameraKeyframe { user_id: UserId },
    /// What this viewer lost of one camera lately, as `VideoLossReport` for a share. The
    /// relay counts these for the camera's sender (`CameraLinkSummary`), never passes who.
    CameraLossReport {
        user_id: UserId,
        frames_dropped: u32,
        frames_received: u32,
    },
}

/// The client's side of an account sign-in, between `Authenticate` and
/// `Authenticated`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AuthContinue {
    /// The secret derived from the password (32 bytes), never the password.
    Secret {
        auth_secret: Vec<u8>,
    },
    /// A new account: the secret, the solved proof of work (empty where an
    /// invite stands in for it), and the vault the client just made.
    Register {
        auth_secret: Vec<u8>,
        altcha: String,
        ts: String,
        vault: Vec<VaultBlob>,
    },
    /// The device key's signature over the challenge.
    DeviceSig {
        signature: Vec<u8>,
    },
    Totp {
        code: String,
    },
    Recovery {
        code: String,
    },
    /// The account's identity and this connection's pre-keys. A different
    /// identity than the one on record is refused unless `reset_identity`:
    /// then everyone who knew the old one is told it changed.
    Keys {
        identity_key: Vec<u8>,
        prekey_bundle: PreKeyBundleData,
        reset_identity: bool,
    },
    /// The answer to `ResetChallenge`: the identity's signature over the
    /// challenge (`voipc-reset/v1|<relay>|<name>|<challenge>`), the reset
    /// key's (`voipc-reset/v2|…`, the key only the recovery key derives:
    /// `voipc_crypto::account::reset_key`), the new password's secret and its
    /// `slot.pass` (the same vault key under the new password), and the second
    /// factor when the account has one. An account with a `slot.reset` is
    /// checked by the reset key alone; one made before 1.3 by the identity.
    Reset {
        signature: Vec<u8>,
        key_signature: Vec<u8>,
        auth_secret: Vec<u8>,
        pass_slot: Vec<u8>,
        totp: Option<String>,
        recovery_code: Option<String>,
    },
    /// The answer to `AuthStep::ProviderSignup` (protocol v17): the name to take,
    /// and the solved proof of work.
    ProviderSignup {
        name: String,
        altcha: String,
        ts: String,
    },
    /// The answer to `AuthStep::ProviderSigned` with `claim`: this account's
    /// first vault (no `slot.pass`), and the identity in it.
    Claim {
        identity_key: Vec<u8>,
        vault: Vec<VaultBlob>,
    },
    /// The answer to `AuthStep::ProviderSigned` without `claim`: the identity's
    /// signature over the challenge (`voipc-provider/v1|<relay>|<name>|<challenge>`),
    /// which only a device that opened the vault can make. Nothing else lets a
    /// provider's sign-in in.
    ProviderProof {
        signature: Vec<u8>,
    },
    /// Asks a device of this account to hand over the vault's key:
    /// `SHA-256(label | ephemeral | blind)`, so that the key is fixed before the
    /// other device's nonce is known (`voipc_crypto::pair`).
    PairStart {
        commitment: Vec<u8>,
    },
    /// What `commitment` was over, once `AuthStep::PairNonce` came (one per request).
    PairReveal {
        ephemeral: Vec<u8>,
        blind: Vec<u8>,
    },

    // ── Bound to the connection (protocol v22) ──
    // A signature here ends in this connection's TLS exporter (`|tls|<32 bytes>`,
    // `voipc_crypto::bind`), or in `|web` from a browser, which cannot read it (`web`).
    // A relay takes a `tls` one only with its own exporter, so a server that passes a
    // sign-in on to another gets nothing it can use there. A 22 relay refuses the
    // unbound shapes (`DeviceSig`, `Reset`, `ProviderProof`, `Register`) from anyone.
    /// `DeviceSig`, and the device key's signature over `voipc-devkey/v1|…` (`bind`).
    /// To an older relay it goes as `DeviceSig`.
    DeviceSigBound {
        signature: Vec<u8>,
        bind: Vec<u8>,
        web: bool,
    },
    /// `Reset`, bound, with the new password's login key in place of its secret: the
    /// identity signs `voipc-reset/v3|…` and the reset key `voipc-reset/v4|…`, both over
    /// the challenge, `login_key` and the binding.
    ResetBound {
        signature: Vec<u8>,
        key_signature: Vec<u8>,
        login_key: Vec<u8>,
        pass_slot: Vec<u8>,
        totp: Option<String>,
        recovery_code: Option<String>,
        web: bool,
    },
    /// `ProviderProof`, bound: the identity over `voipc-provider/v2|…`.
    ProviderProofBound {
        signature: Vec<u8>,
        web: bool,
    },
    /// The answer to `AuthStep::KeyChallenge`: the login key (derived from the password
    /// beside the vault key, never sent) over `voipc-login/v1|…`.
    KeySig {
        signature: Vec<u8>,
        web: bool,
    },
    /// `Register` with the password's login key (32 bytes, Ed25519) in place of its secret.
    RegisterKey {
        login_key: Vec<u8>,
        altcha: String,
        ts: String,
        vault: Vec<VaultBlob>,
    },
}

/// Account management after sign-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AccountRequest {
    /// A challenge for remembering this device (needs a recent sign-in).
    DeviceChallenge,
    /// `public_key` is Ed25519; the signature is over the challenge.
    DeviceAdd {
        device_id: Vec<u8>,
        public_key: Vec<u8>,
        signature: Vec<u8>,
    },
    TotpSetup,
    TotpEnable {
        sealed: String,
        code: String,
    },
    /// Write one vault item; `expect` is the version it replaces, 0 for new.
    VaultPut {
        k: String,
        v: Vec<u8>,
        expect: i64,
    },

    // ── The stored-message log (voipc_crypto::log) ──
    /// This account's log key (33 bytes) and its identity's signature over it.
    LogKeyPublish {
        logkey: Vec<u8>,
        sig: Vec<u8>,
    },
    /// Other accounts' identity and log keys (at most 64 at a time).
    LogKeys {
        accounts: Vec<[u8; 16]>,
    },
    /// One of our epoch keys for `conv`, wrapped to each member (and to us).
    EpochPut {
        conv: String,
        epoch: u32,
        wraps: Vec<WrapIn>,
    },
    /// Every wrap for us in `conv`.
    WrapsFetch {
        conv: String,
    },
    /// A sealed entry for `conv` under our epoch `epoch`. `ttl_secs` is the
    /// message's own timer, for when the relay may drop it.
    LogAppend {
        conv: String,
        epoch: u32,
        ct: Vec<u8>,
        ttl_secs: Option<u32>,
    },
    /// Entries of `conv` after sequence number `after`, a page at a time. A
    /// negative `after` starts at the newest `|after|` entries, then `more`
    /// pages on from the last one as usual. A relay before 1.7 reads it as
    /// "all of them", which is only slower.
    LogFetch {
        conv: String,
        after: i64,
    },
    /// The conversations with entries for us, and their newest entry.
    LogIndex,
    /// Become a stored member of a channel's log (`ChannelInfo::log`): the
    /// accounts its writers wrap their keys to. Only while in the channel.
    LogJoin {
        conv: String,
    },
    /// Stop being one.
    LogLeave {
        conv: String,
    },
    /// The stored members of `conv` (we must be one), with their keys.
    LogMembers {
        conv: String,
    },

    // ── The account (1.0) ──
    /// A new password: the old one's secret (the relay checks it), the new
    /// one's, its `slot.pass` (the same vault key), and the second factor when
    /// the account has one. Every other session and remembered device ends.
    PasswordChange {
        old_secret: Vec<u8>,
        new_secret: Vec<u8>,
        pass_slot: Vec<u8>,
        totp: Option<String>,
        recovery_code: Option<String>,
    },
    /// Delete what this account wrote to the stored logs, in `conv` or (None)
    /// everywhere, and the keys it handed out for it. What others wrote stays.
    LogPurge {
        conv: Option<String>,
    },
    /// Delete this account: the password's secret, and the second factor when
    /// it has one. `AccountDeleted` answers, then the relay closes the
    /// connection.
    DeleteAccount {
        secret: Vec<u8>,
        totp: Option<String>,
        recovery_code: Option<String>,
    },
    /// A new recovery key: the password's secret, the vault key under the
    /// new recovery key (`slot.recovery`), the new reset key (`slot.reset`),
    /// and the second factor when the account has one. The old recovery key
    /// stops working. `RecoveryKeyChanged` answers.
    RecoveryKeyNew {
        secret: Vec<u8>,
        recovery_slot: Vec<u8>,
        reset_key: Vec<u8>,
        totp: Option<String>,
        recovery_code: Option<String>,
    },

    // ── Server administration (protocol v16) ──
    /// One admin step; each needs its privilege. `code` is a fresh code from
    /// the authenticator app for a step that hands out power, when
    /// `AdminReply::StepUp` asked for one; it is good for ten minutes.
    Admin {
        op: AdminOp,
        code: Option<String>,
    },

    // ── Providers (protocol v17) ──
    /// What the relay offers and what this account has linked.
    ProviderList,
    /// Link a provider (`link`) or prove it's you with one you have. A link needs
    /// a recent sign-in: with `secret` (and the second factor where there is
    /// one) here, or, without a password, a provider's proof first.
    /// `ProviderBrowser` answers, then `ProviderDone` when the browser is through.
    ProviderStart {
        kind: ProviderKind,
        link: bool,
        secret: Option<Vec<u8>>,
        totp: Option<String>,
        recovery_code: Option<String>,
    },
    /// Refused when it is the last way in. A recent sign-in, as for a link.
    ProviderUnlink {
        kind: ProviderKind,
        secret: Option<Vec<u8>>,
        totp: Option<String>,
        recovery_code: Option<String>,
    },
    /// This device's answer to a pairing (`AccountReply::PairAsked`), once the person
    /// agreed to look: a fresh X25519 public key, 32 raw bytes, which the code covers
    /// and the wrap must come from (`voipc_crypto::pair`).
    PairNonce {
        pair: u64,
        nonce: Vec<u8>,
    },
    /// The person typed the code the new device shows, and it is the code this device
    /// worked out: the vault's key, wrapped from the key in `PairNonce`.
    PairApprove {
        pair: u64,
        wrapped: Vec<u8>,
    },
    PairDecline {
        pair: u64,
    },
    /// Shown beside the `@name`; `None` clears it (protocol v18).
    ProfileSet {
        name: Option<String>,
    },
    /// A PNG or WebP of at most `MAX_PROFILE_PICTURE` bytes; `None` clears it.
    ProfilePictureSet {
        image: Option<Vec<u8>>,
    },
    /// A page of what came from Discord, newest first (protocol v20): rows older than
    /// `before` ("" from the newest), in the channel's flow or a thread (""), or only its
    /// pins. Only from inside the channel.
    ArchiveFetch {
        channel_id: ChannelId,
        thread: String,
        before: String,
        pinned: bool,
    },
    /// Words to find in it; the relay sees them. `from`: an answer's `next`, "" to start.
    ArchiveSearch {
        channel_id: ChannelId,
        query: String,
        from: String,
    },
    /// What this account's linked Discord id wrote.
    ArchiveMine {
        action: ArchiveAction,
        scope: ArchiveScope,
    },
    /// Which channels this session stands in have something from Discord (protocol v21):
    /// asked once at connect, so opening a channel asks nothing.
    ArchiveChannels,

    // ── Kept channel messages on chains and buckets (protocol v21) ──
    // `voipc_crypto::log` makes and opens all of it. Direct conversations stay on
    // `EpochPut` and `LogFetch`.
    /// Become a stored member of these channels in one frame, as a silent follow does.
    /// Only those we stand in, and a log stops taking these at half of `kept_seats`.
    /// `LogJoinedMany` answers; only writers who share hear of it.
    LogJoinMany {
        convs: Vec<String>,
    },
    /// Part of a chain of ours in a channel: one frame, one transaction. `epoch` is where
    /// the chain stands after it. `ChainStored` answers, or `ChainRekey` if a seal here
    /// would reach someone gone.
    ChainPut {
        conv: String,
        epoch: u32,
        /// A chain's first frame only: its start, for our other devices.
        self_wrap: Option<Vec<u8>>,
        /// Into `epoch`'s index from the one before.
        step: Option<Vec<u8>>,
        /// A chain's first frame only, and only with the right to share history:
        /// `(older chain, link)`, which opens that chain's start.
        link: Option<(u32, Vec<u8>)>,
        wraps: Vec<ChainRow>,
        /// Whole here: a version of a bucket never gets a row later.
        buckets: Vec<BucketIn>,
        seals: Vec<ChainSeal>,
        /// The chain is whole: it is our newest from here on, and a post can go on it. On a
        /// finished chain, with rows: the last frame of an answer to joiners, so the wait of
        /// whom `wraps` names ends here (`LogNews`). A writer who does not share owes nobody
        /// more, so any such frame ends every wait on them there.
        last: bool,
    },
    /// The stored members of `conv` by id alone, a page at a time, past `after`.
    /// `LogMemberIdsFound` answers.
    LogMemberIds {
        conv: String,
        after: Option<[u8; 16]>,
    },
    /// Entries of a channel past `after`, only those we can open or may yet be given a
    /// key to. A negative `after` starts at the newest `|after|`. `ChainPage` answers.
    ChainFetch {
        conv: String,
        after: i64,
    },
    /// What opens the chains of the entries just read, and nothing else.
    /// `AccountReply::WrapsPage` answers.
    WrapsPage {
        conv: String,
        asks: Vec<ChainAsk>,
    },
    /// Our own chains in a channel, newest first, below `before`.
    /// `AccountReply::OwnChains` answers.
    OwnChains {
        conv: String,
        before: Option<u32>,
    },
    /// Our own buckets in a channel, a page at a time, past `after`.
    /// `AccountReply::OwnBuckets` answers.
    OwnBuckets {
        conv: String,
        after: Option<u64>,
    },
    /// Sealed lists of our own buckets, at most 32 at a time: `(bucket, version)`.
    /// `AccountReply::BucketLists` answers.
    BucketLists {
        conv: String,
        wanted: Vec<(u64, u32)>,
    },
    /// The rows of one of our own chains, for proving who held its start: never the
    /// relay's word. `AccountReply::OwnChainRows` answers.
    OwnChainRows {
        conv: String,
        chain: u32,
        after: Option<[u8; 16]>,
    },
    /// One page of our pins (`pins.N`), which do not travel in the sign-in frame.
    /// `AccountReply::VaultPageFound` answers; `VaultPut` writes it.
    VaultPage {
        k: String,
    },
    /// `Admin`, with a number of the client's own that every answer to it carries back in
    /// `AccountReply::Asked`, a refusal included (protocol v22). A refusal names no step,
    /// and an app with a panel and a wizard asking side by side could not tell whose it was.
    /// To an older relay it goes as `Admin`.
    AdminAsk {
        ask: u32,
        op: AdminOp,
        code: Option<String>,
    },
    /// A challenge for the login key (protocol v22): `AccountReply::KeyChallenge`.
    KeyChallenge,
    /// Proves the password again with the login key (`voipc-login/v1|…` over the challenge
    /// and the binding), and the second factor where there is one: the session is a recent
    /// sign-in after it (`SteppedUp`). `DeleteAccount`, `RecoveryKeyNew`, `ProviderStart`
    /// and `ProviderUnlink` then go with an empty `secret`.
    KeyStepUp {
        challenge: String,
        signature: Vec<u8>,
        totp: Option<String>,
        recovery_code: Option<String>,
        web: bool,
    },
    /// The account's login key, on a recent sign-in, signed by its identity over
    /// `voipc-login-key/v1|…` (the key, the slot and the binding). Without `pass_slot`: an
    /// account that signed in with its password's secret moves to the key, and its other
    /// sessions stay. With it: a new password, and every other session ends.
    /// `LoginKeySaved` answers.
    LoginKeySet {
        login_key: Vec<u8>,
        identity_sig: Vec<u8>,
        pass_slot: Option<Vec<u8>>,
        web: bool,
    },
    /// Drops one of this account's own device keys (protocol v24): the one this device held
    /// before it was remembered again with a new key, which nothing could use any more.
    /// `DeviceForgotten` answers; a key of another account, or none, is an `Error`.
    DeviceForget {
        device_id: Vec<u8>,
    },

    // ── The group epoch key (protocol v26) ──
    /// The account's seat keys (origin 0x01), after the vault save settled.
    /// `SeatKeysStored` answers.
    SeatKeysPublish {
        kem: Vec<u8>,
        dh: Vec<u8>,
        n: u32,
        made: u64,
        sig: Vec<u8>,
    },
    /// Self-rows and history rows to keep, at most `SELF_ROWS_MAX`; stored `c:` groups
    /// only. `SelfRowsStored` answers.
    SelfRowPut {
        rows: Vec<SelfRowIn>,
    },
    /// A kept chain under the group key: its one frame, sealed under `gk_epoch`'s key.
    /// `ChainStored` answers.
    EpochChainStart {
        conv: String,
        /// The chain epoch, as `ChainPut`'s.
        epoch: u32,
        self_wrap: Vec<u8>,
        link: Option<(u32, Vec<u8>)>,
        group: String,
        gen: [u8; 16],
        gk_epoch: u32,
        sealed: Vec<u8>,
        last: bool,
    },
    /// The group-key seals of these `(owner, chain)`, at most `CHAIN_KEYS_MAX`.
    /// `AccountReply::EpochChainKeys` answers.
    EpochChainKeys {
        conv: String,
        chains: Vec<([u8; 16], u32)>,
    },
    /// This account's self-rows and history rows, every group, generation and seed, a page
    /// at a time. `SelfRows` answers.
    SelfRowsList {
        after: Option<Vec<u8>>,
        limit: u16,
    },
    /// The keyholders that made live rows to one of this account's seats. `RowMakers`
    /// answers.
    RowMakers {
        group: String,
        gen: [u8; 16],
        sk: [u8; 8],
        sx: [u8; 8],
        after: Option<Vec<u8>>,
    },
    /// This account's Kyber1024 kept key (`item.kept`, 1569 bytes) and its identity's
    /// signature over it, after the vault save settled: what a sharer seals a newcomer's row
    /// of a gk chain's start to. `KeptKemStored` answers. The relay sends what it holds of
    /// these as `KeptKems` right before every `LogKeysFound`.
    KeptKemPublish {
        kem: Vec<u8>,
        sig: Vec<u8>,
    },
}

/// What an admin asks for (`AccountRequest::Admin`). A step that changes
/// something is answered with the fresh state it changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AdminOp {
    /// Accounts whose name contains `search`, newest first, a page at a time.
    Users {
        search: String,
        offset: u32,
    },
    /// One account, its groups and its history.
    User {
        id: [u8; 16],
    },
    Grant {
        id: [u8; 16],
        group: String,
    },
    /// Taking away a group with privileges signs the account out.
    Revoke {
        id: [u8; 16],
        group: String,
    },
    /// Removes the account's codes and remembered devices; it signs in with
    /// its password next.
    Reset2fa {
        id: [u8; 16],
    },
    Groups,
    /// Create (`create`) or change a group.
    GroupSave {
        create: bool,
        group: GroupInfo,
    },
    GroupDelete {
        name: String,
    },
    GroupMembers {
        name: String,
        offset: u32,
    },
    Invites,
    /// `days` 1 to 30; `name`: only that name may sign up with it.
    InviteNew {
        name: Option<String>,
        days: u8,
    },
    InviteRevoke {
        id: String,
    },
    GateGet {
        channel_id: ChannelId,
    },
    GateSet {
        channel_id: ChannelId,
        gate: ChannelGate,
    },
    // ── Channels and categories (protocol v18) ──
    /// A new persistent channel (`id` none), or changes to one made in the app.
    ChannelSave {
        id: Option<ChannelId>,
        name: String,
        description: String,
        text: bool,
        auto_join: bool,
        category: Option<u32>,
        /// `None`: open, for a new one; as it is, for one that exists.
        gate: Option<ChannelGate>,
    },
    /// A channel made in the app goes, with everything kept in it. Takes a fresh code.
    ChannelDelete {
        id: ChannelId,
    },
    CategorySave {
        id: Option<u32>,
        name: String,
    },
    /// The category goes; its channels stay, outside any.
    CategoryDelete {
        id: u32,
    },
    /// A new order, of what the editor can see: the categories, and the channels
    /// with the category each is in.
    LayoutSet {
        categories: Vec<u32>,
        channels: Vec<(ChannelId, Option<u32>)>,
    },
    /// The channel opened the first time someone comes here, or none.
    WelcomeSet {
        channel_id: Option<ChannelId>,
    },
    /// A group's colour, `0xRRGGBB` or none, and whether its people stand under it in
    /// the member list. Hands out nothing, so no fresh code.
    GroupStyle {
        name: String,
        color: Option<u32>,
        section: bool,
    },
    /// Every group, in the order they should show. A group the editor could not
    /// change stays where it is.
    GroupOrder {
        names: Vec<String>,
    },
    /// Clears this account's display name and/or picture.
    ProfileReset {
        id: [u8; 16],
        name: bool,
        picture: bool,
    },
    /// The server's name and description. Admins only, with a fresh code.
    ServerProfileSet {
        name: String,
        description: String,
    },
    /// The server's icon (as a profile picture), or none.
    ServerIconSet {
        image: Option<Vec<u8>>,
    },
    InviteLinks,
    /// A code many people can sign up with: `InviteLinkCode` answers, once.
    /// `days` 0: it does not run out by time. `group`: one holding no privilege.
    InviteLinkNew {
        max_uses: u32,
        days: u32,
        group: Option<String>,
    },
    InviteLinkRevoke {
        id: String,
    },
    /// The moderation log, newest first: rows older than id `before` (0: from
    /// the newest).
    ModLog {
        before: i64,
    },
    /// A moderator's own word that they hid a message or showed it again. Hiding
    /// is inside E2E, where the relay cannot see it; the log marks the row as this.
    ModNote {
        channel_id: ChannelId,
        target: String,
        message: String,
        on: bool,
    },
    /// What `name`, banned now, wrote to channels' stored logs in the last
    /// `window_secs` (0: all that is kept) goes, and devices are told to hide their
    /// copies. Takes a fresh code. Never direct messages. Sent after the ban, whose
    /// released shape cannot take a field.
    RemovePosts {
        name: String,
        window_secs: u32,
    },
    // ── The move from Discord (protocol v20), every step `*`'s but `MoveAccounts` ──
    /// What the dry-run needs of this relay.
    ImportFacts,
    /// Takes a fresh code. A new run, or the unfinished one of this guild. From the page,
    /// so the guild is a string. `backup_taken`: on Postgres, the operator says so.
    ImportBegin {
        guild_id: String,
        options: ImportOptions,
        backup_taken: bool,
    },
    /// At most `IMPORT_FRAME_ROWS`.
    ImportCategories {
        run: i64,
        rows: Vec<ImportCategory>,
    },
    /// At most `IMPORT_CHANNEL_ROWS`.
    ImportChannels {
        run: i64,
        rows: Vec<ImportChannel>,
    },
    ImportEmote {
        run: i64,
        dc_id: u64,
        name: String,
    },
    /// At most `IMPORT_FRAME_ROWS`. Only of a channel whose messages come.
    ImportThreads {
        run: i64,
        rows: Vec<ImportThread>,
    },
    /// All of a channel or thread up to `high` is stored once this is answered. At most
    /// `IMPORT_MESSAGE_ROWS`, and none is normal: system messages advance `high` too, and
    /// `high` 1 on an empty frame says a channel was walked and found empty.
    ImportMessages {
        run: i64,
        channel: u64,
        thread: Option<u64>,
        high: u64,
        rows: Vec<ImportMessage>,
    },
    /// Where each channel, thread and emote stands over the runs not undone: rows past
    /// this uid. Needs no run, so the dry-run can read it.
    ImportCursors {
        after: u64,
    },
    /// `report`: JSON, at most 40 KiB, counts and notes about what was imported and nothing
    /// about what was left out.
    ImportEnd {
        run: i64,
        report: String,
    },
    ImportReport {
        run: i64,
    },
    /// What `ImportUndo` of this run would take, with no code asked.
    ImportUndoPreview {
        run: i64,
    },
    /// Raw `permissions`: the relay alone maps them.
    ImportRoles {
        run: i64,
        roles: Vec<ImportRole>,
    },
    /// At most `IMPORT_FRAME_ROWS`.
    ImportMembers {
        run: i64,
        members: Vec<ImportMember>,
    },
    /// At most `IMPORT_FRAME_ROWS`.
    ImportBans {
        run: i64,
        bans: Vec<ImportBan>,
    },
    /// Accounts with what the move knows of them, a page at a time. Needs `users:read`.
    MoveAccounts {
        search: String,
        offset: u32,
        filter: MoveFilter,
    },
    /// What the move's dashboard shows.
    MoveStatus,
    /// Who waits for the owner's OK on what they could do on Discord.
    PowerWaiting {
        offset: u32,
    },
    /// Says yes (`grant`, with a fresh code) or no to one row of `PowerWaiting`.
    PowerAnswer {
        id: [u8; 16],
        group: String,
        grant: bool,
    },
    /// A decimal Discord id no import touches. `erase`: they asked to be out, so their
    /// posts go for good. Otherwise held: no account, and their posts stay. `on: false`
    /// lets them back in, and posts already gone do not come back.
    MoveExclude {
        dc_id: String,
        on: bool,
        erase: bool,
    },
    /// Rows past this decimal id, "" from the start.
    MoveExcluded {
        after: String,
    },
    /// In pieces: send it again while `ImportUndone.more`. Takes a fresh code.
    ImportUndo {
        run: i64,
    },
    /// Gone for good. Takes a fresh code.
    ArchiveDelete {
        target: ArchiveTarget,
    },
    /// What people said about their rows, by author, past the row given. A driver about to
    /// anonymise has to know: once a row names nobody, no wish can find it. Needs no run.
    ArchiveWishes {
        after: Option<ArchiveWish>,
    },
}

/// The relay's side of an account sign-in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AuthStep {
    /// Derive the secret with this relay id (and solve `pow` to register).
    Salt {
        relay_id: [u8; 16],
        pow: Option<PowChallenge>,
    },
    /// Sign this with the device key.
    DeviceChallenge {
        relay_id: [u8; 16],
        challenge: String,
    },
    /// A code from the authenticator app, or a recovery code.
    NeedTotp,
    /// The account's vault, to open on this device; then send `Keys`.
    Vault { blobs: Vec<VaultBlob> },
    /// This relay takes no guests. Sent before the connection closes.
    AccountRequired { registration: Registration },
    /// A reset (`AccountStart::Reset`): sign this with the identity key. The
    /// vault's recovery slot and identity item come with it, never the
    /// password slot (which would let anyone guess the password offline).
    /// `second_factor`: send a code or a recovery code with the answer.
    ResetChallenge {
        relay_id: [u8; 16],
        challenge: Vec<u8>,
        blobs: Vec<VaultBlob>,
        second_factor: bool,
    },
    /// The password is reset; sign in with the new one. Every other device
    /// and session of the account was signed out.
    ResetDone,
    /// The answer to `AccountStart::Providers` (protocol v17).
    Providers { kinds: Vec<ProviderKind> },
    /// Open `url` in the system browser, show `code`, and come back with
    /// `ticket` (`AccountStart::ProviderResume`).
    OpenBrowser {
        url: String,
        code: String,
        ticket: Vec<u8>,
    },
    /// Nothing has happened in the browser yet: try the ticket again.
    ProviderPending,
    /// The browser is through: `AccountStart::ProviderResume` goes on from here.
    ProviderReady,
    /// The provider knows this person and nobody here does, and sign-up is open:
    /// choose a name (`suggestion` is the provider's, in the username alphabet;
    /// `problem` what was wrong with the last one).
    ProviderSignup {
        relay_id: [u8; 16],
        suggestion: String,
        problem: String,
        pow: PowChallenge,
    },
    /// The provider's sign-in holds, for the account `name`, which is not in yet.
    /// `claim`: nobody has opened this account (`AuthContinue::Claim`). Otherwise
    /// open `blobs`, the vault without `slot.pass`, with the recovery key or a
    /// paired device and sign `challenge`; or, with `has_password`, sign in
    /// again with the password. A relay can say `claim` of any account, and hide
    /// its vault: a device that remembers the account does not believe it.
    ProviderSigned {
        relay_id: [u8; 16],
        name: String,
        claim: bool,
        has_password: bool,
        challenge: Vec<u8>,
        blobs: Vec<VaultBlob>,
    },
    /// The other device's answer, for `AuthContinue::PairStart`: its key's 32 raw
    /// bytes. One per request; a second ends the sign-in.
    PairNonce { nonce: Vec<u8> },
    /// The other device took the code: the vault's key, wrapped to the ephemeral key
    /// from the key in `PairNonce`. Nothing opens until the person says they typed it.
    PairWrapped { wrapped: Vec<u8> },
    /// No device could, or would. `reason` says which, in the words of
    /// `PAIR_REFUSALS`: a client shows no others.
    PairRefused { reason: String },
    /// In place of `Salt`, for an account that signs in with its login key (protocol
    /// v22): derive it with this relay id and answer `AuthContinue::KeySig`.
    KeyChallenge {
        relay_id: [u8; 16],
        challenge: String,
    },
}

/// Answers to `AccountRequest`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AccountReply {
    DeviceChallenge {
        challenge: String,
    },
    DeviceAdded,
    TotpSetup {
        secret: String,
        uri: String,
        sealed: String,
    },
    /// Codes are on; the recovery codes are shown once.
    TotpEnabled {
        recovery_codes: Vec<String>,
    },
    VaultStored {
        k: String,
        version: i64,
    },
    /// Someone wrote item `k` since `expect`: here it is now (`None`: gone).
    VaultConflict {
        k: String,
        blob: Option<VaultBlob>,
    },
    /// The account changed (scopes, codes on).
    Info(AccountInfo),
    /// `request` names what was refused.
    Error {
        request: String,
        reason: String,
    },
    LogKeyStored,
    /// Accounts without a published log key are left out.
    LogKeysFound {
        keys: Vec<LogKeyInfo>,
    },
    EpochStored {
        conv: String,
        epoch: u32,
    },
    Wraps {
        conv: String,
        wraps: Vec<WrapOut>,
    },
    LogAppended {
        conv: String,
        seq: i64,
        server_at: u64,
    },
    /// `more`: there is another page after the last of these. `owed`: the
    /// writers here who have not yet answered our joining (their entries
    /// we cannot open yet may still become readable).
    LogPage {
        conv: String,
        entries: Vec<LogEntry>,
        more: bool,
        owed: Vec<[u8; 16]>,
    },
    LogConvs {
        convs: Vec<(String, i64)>,
    },
    LogJoined {
        conv: String,
    },
    LogLeft {
        conv: String,
    },
    LogMembersFound {
        conv: String,
        members: Vec<LogKeyInfo>,
    },
    /// Not appended: our epoch for `conv` is not wrapped to exactly its
    /// members any more (somebody joined or left). Mint another and resend.
    LogRekey {
        conv: String,
    },
    /// Accounts that joined `conv` since we last wrapped our keys there. They
    /// wait for our answer: our older keys too, if we share with joiners.
    LogPending {
        conv: String,
        joiners: Vec<[u8; 16]>,
    },
    /// Somebody wrapped a key to us in `conv`, or (since 1.7) wrote to us
    /// there: read it again.
    LogNews {
        conv: String,
    },
    /// The password changed (`PasswordChange`). This device's key was
    /// forgotten with every other: remember it again if it was remembered.
    PasswordChanged,
    /// `LogPurge` done: `entries` of ours deleted.
    LogPurged {
        conv: Option<String>,
        entries: u64,
    },
    /// The account is gone; the connection closes.
    AccountDeleted,
    /// `RecoveryKeyNew` done: only the new recovery key resets the password.
    RecoveryKeyChanged,
    /// An answer to `AccountRequest::Admin` (protocol v16); a refusal is
    /// `Error` with `request` "Admin".
    Admin(AdminReply),
    /// `ProviderList` (protocol v17). `has_password`: what to ask for a link.
    Providers {
        offered: Vec<ProviderKind>,
        linked: Vec<LinkedProvider>,
        has_password: bool,
    },
    /// `ProviderStart`: open `url`, show `code`.
    ProviderBrowser {
        url: String,
        code: String,
    },
    /// The browser came through: linked, or proved.
    ProviderDone {
        kind: ProviderKind,
        link: bool,
    },
    ProviderUnlinked {
        kind: ProviderKind,
    },
    /// A device that signed in through a provider asks for the vault's key.
    /// Ask the person whether to look, and on their yes answer (`PairNonce`), which
    /// nothing else does; `PairRevealed` follows.
    PairAsked {
        pair: u64,
        commitment: Vec<u8>,
    },
    /// What the commitment was over: check it, show the code, ask the person.
    PairRevealed {
        pair: u64,
        ephemeral: Vec<u8>,
        blind: Vec<u8>,
    },
    /// The other device gave up or the time ran out.
    PairEnded {
        pair: u64,
    },
    /// `ProfileSet`, `ProfilePictureSet`, or an admin's `ProfileReset`.
    ProfileDone,
    /// What `ArchiveFetch` asked (protocol v20). `next`: the `before` of the next page, ""
    /// when nothing older is left; it moves on past rows nobody may see.
    ArchivePage {
        channel_id: ChannelId,
        thread: String,
        before: String,
        pinned: bool,
        rows: Vec<ArchiveRow>,
        next: String,
    },
    /// What `ArchiveSearch` found so far. `next`: carry on from here, "" at the channel's
    /// end. `scanned`: rows this answer looked at.
    ArchiveHits {
        channel_id: ChannelId,
        query: String,
        from: String,
        rows: Vec<ArchiveRow>,
        next: String,
        scanned: u32,
    },
    /// `ArchiveMine` is done: `rows` of theirs it came to.
    ArchiveMineDone {
        action: ArchiveAction,
        rows: u64,
    },
    /// What `ArchiveChannels` asked (protocol v21).
    ArchiveChannels {
        channels: Vec<ChannelId>,
    },

    // ── Kept channel messages on chains and buckets (protocol v21) ──
    /// What `LogJoinMany` asked. `refused`: not standing there, its log full for a silent
    /// follow, or a wait after leaving it; one answer for all of them.
    LogJoinedMany {
        joined: Vec<String>,
        refused: Vec<String>,
    },
    /// `ChainPut` filed. `behind`: nothing was; what we were building on is not what
    /// the relay holds. Read `OwnChains` again.
    ChainStored {
        conv: String,
        epoch: u32,
        behind: bool,
    },
    /// Not filed. `new_chain`: start one, naming `missing` (members with no seat, up to
    /// 2048) and rotating out of the buckets `gone` names (up to 1024): `(account, bucket)`
    /// of whoever left, or holds an old log key there; bucket 0 for someone who had only a
    /// row of their own. Otherwise, with `missing` (up to
    /// 256; at 256 start a new chain instead): a fresh step, and a row to each. With
    /// neither: re-read our own chains and send it again.
    ChainRekey {
        conv: String,
        new_chain: bool,
        missing: Vec<[u8; 16]>,
        gone: Vec<([u8; 16], u64)>,
    },
    /// `more`: ask on past the last of these.
    LogMemberIdsFound {
        conv: String,
        ids: Vec<[u8; 16]>,
        more: bool,
    },
    /// What `ChainFetch` asked. `skipped`: entries left out of this page that we hold no
    /// way to open. `upto`: where a cursor stands now, past those too. `floor`: the
    /// lowest entry a channel still keeps; a cursor below it was moved up. `more`: ask
    /// again from `upto`. `owed` as `LogPage`.
    ChainPage {
        conv: String,
        entries: Vec<LogEntry>,
        more: bool,
        owed: Vec<[u8; 16]>,
        skipped: u32,
        upto: i64,
        floor: i64,
        /// How many entries a channel keeps here, for saying so when a cursor was moved up.
        window: u32,
    },
    /// What `WrapsPage` asked. `served`: how many of the asks these answer; ask for the
    /// rest again. A chain we reach down a run of links brings the chains above it first,
    /// from the one we hold the start of. A run too long for one answer stops part way:
    /// the asked chain is then not among them, and walking on is an ask with `from`.
    WrapsPage {
        conv: String,
        keys: Vec<ChainKeys>,
        served: u32,
    },
    /// `newest`: the chain a post goes on. `more`: ask on below the last of `chains`.
    OwnChains {
        conv: String,
        newest: Option<u32>,
        chains: Vec<OwnChain>,
        more: bool,
    },
    /// `more`: ask on past the last of `buckets`.
    OwnBuckets {
        conv: String,
        buckets: Vec<OwnBucket>,
        more: bool,
    },
    /// `(bucket, version, sealed list)`, for those it still holds.
    BucketLists {
        conv: String,
        lists: Vec<(u64, u32, Vec<u8>)>,
    },
    /// `links`: `(bucket, new, old, link)`, down to the versions of `seals`. `more`: ask
    /// on past the last of `direct`.
    OwnChainRows {
        conv: String,
        chain: u32,
        seals: Vec<ChainSeal>,
        direct: Vec<ChainRow>,
        links: Vec<(u64, u32, u32, Vec<u8>)>,
        more: bool,
    },
    /// What `VaultPage` asked. `None`: the relay has no such page.
    VaultPageFound {
        k: String,
        blob: Option<VaultBlob>,
    },
    /// After a `LogIndex`: more joiners wait for our answer than one index carries. Asked
    /// again once these are answered.
    LogPendingMore,
    /// An answer to `AccountRequest::AdminAsk`, whatever it is, with the number it was asked
    /// with (protocol v22). Also one that comes later: a run's `ImportBegun` after its copy.
    /// `reply` is that `AccountReply` encoded (`codec::encode_asked`, `decode_asked`): held
    /// as bytes, so that no type holds itself.
    Asked {
        ask: u32,
        reply: Vec<u8>,
    },
    /// For `AccountRequest::KeyChallenge` (protocol v22).
    KeyChallenge {
        challenge: String,
    },
    /// `KeyStepUp` held: this session is a recent sign-in.
    SteppedUp,
    /// `LoginKeySet` held.
    LoginKeySaved,
    /// `DeviceForget` held (protocol v24).
    DeviceForgotten,

    // ── The group epoch key (protocol v26) ──
    /// `SeatKeysPublish` held, at counter `n`.
    SeatKeysStored {
        n: u32,
    },
    /// `SeatKeysPublish` refused: the relay holds other seat keys of this account, `held` as
    /// they were published (origin 0x01, endorsed by the account's identity), at a counter at
    /// or above the one offered. Another device's rotation, or keys a holder of the account's
    /// identity key published that its vault does not hold: the app checks the endorsement
    /// and its vault, and goes above `held.n` if they are not the account's there. A relay
    /// cannot name a counter the account's identity never endorsed.
    SeatKeysBehind {
        held: EndorsedPair,
    },
    /// `SelfRowPut` held.
    SelfRowsStored {
        count: u32,
    },
    /// What `AccountRequest::EpochChainKeys` asked, for those it holds.
    EpochChainKeys {
        conv: String,
        keys: Vec<GkChainKey>,
    },
    /// A page of `SelfRowsList`; `next`: ask on from it.
    SelfRows {
        rows: Vec<SelfRowIn>,
        next: Option<Vec<u8>>,
    },
    /// A page of `RowMakers`; `next`: ask on from it.
    RowMakers {
        makers: Vec<RowMaker>,
        next: Option<Vec<u8>>,
    },
    /// `KeptKemPublish` held.
    KeptKemStored,
    /// The kept keys of the accounts a `LogKeys` named, for those that have one, sent right
    /// before its `LogKeysFound` (in pages, at most `KEPT_KEMS_PER_REPLY` each).
    KeptKems {
        keys: Vec<KeptKemInfo>,
    },
}

/// Answers to `AdminOp`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AdminReply {
    Users {
        search: String,
        offset: u32,
        total: u32,
        users: Vec<AdminUser>,
    },
    /// Also after `Grant`, `Revoke` and `Reset2fa`.
    User {
        user: AdminUser,
        groups: Vec<String>,
        audit: Vec<AuditRow>,
    },
    /// Also after `GroupSave` and `GroupDelete`.
    Groups {
        groups: Vec<GroupInfo>,
    },
    Members {
        name: String,
        offset: u32,
        total: u32,
        users: Vec<AdminUser>,
    },
    /// Also after `InviteRevoke`.
    Invites {
        invites: Vec<InviteInfo>,
    },
    /// The new code, shown once.
    InviteCode {
        code: String,
    },
    /// Also after `GateSet`. `groups`: every group's name, to pick from.
    Gate {
        channel_id: ChannelId,
        gate: ChannelGate,
        groups: Vec<String>,
    },
    /// This step hands out power: send it again with a code.
    StepUp,
    /// A channel or layout step went through. `channel_id`: the channel it made.
    ChannelDone {
        channel_id: Option<ChannelId>,
    },
    /// Also after `InviteLinkRevoke`.
    InviteLinks {
        links: Vec<InviteLinkInfo>,
    },
    /// Shown once: only its hash is kept.
    InviteLinkCode {
        code: String,
    },
    /// A page of the moderation log, under the `before` it answers. `keep_days`:
    /// how long this server keeps a row.
    ModLog {
        before: i64,
        rows: Vec<ModRow>,
        more: bool,
        keep_days: u32,
    },
    /// `RemovePosts` is done: `entries` stored messages went.
    PostsRemoved {
        name: String,
        entries: u64,
    },
    // ── The move from Discord (protocol v20) ──
    ImportFacts {
        facts: ImportFacts,
    },
    /// The copy of the database is being made: `ImportBegun` follows.
    ImportBackingUp {
        run: i64,
    },
    /// `resumed`: this guild's unfinished run. `backup`: where the copy is.
    ImportBegun {
        run: i64,
        resumed: bool,
        backup: Option<String>,
    },
    /// `refused`: what was not made (no room, or categories past the cap), channels removed
    /// here by hand, and channels closed on Discord that are open here, each with why. Do not
    /// walk those.
    ImportChannelsDone {
        refused: Vec<(u64, String)>,
    },
    /// The frame is stored. `skipped`: rows someone wished away, or left out.
    ImportAcked {
        stored: u32,
        skipped: u32,
    },
    /// (uid, how far it is read), at most 2,000 a reply. `high` 0: a channel in the ledger
    /// whose messages were never walked. `more`: ask again past the last uid.
    ImportCursors {
        rows: Vec<(u64, u64)>,
        more: bool,
    },
    ImportEnded {
        run: i64,
    },
    ImportReport {
        run: i64,
        report: String,
    },
    /// A frame of a run was refused. `channel`: skip that channel and go on. None: stop.
    ImportRefused {
        reason: String,
        channel: Option<u64>,
    },
    ImportUndoPreview {
        run: i64,
        counts: ImportUndoCounts,
    },
    /// `skipped`: roles that did not fit one group list, or whose group someone deleted here.
    /// `power_changed`: roles whose power differs from their held-back group, which only the
    /// owner changes.
    ImportRolesDone {
        made: u32,
        updated: u32,
        skipped: Vec<String>,
        power_changed: Vec<String>,
    },
    /// `left_out`: they are excluded. `unlinked`: they took their Discord off on purpose.
    /// `kept_power`: privileges they lost on Discord and keep here, for the owner to judge.
    ImportMembersDone {
        made: u32,
        updated: u32,
        left_out: u32,
        nicknames_dropped: u32,
        unlinked: u32,
        kept_power: u32,
        failed: Vec<String>,
    },
    /// `claimed`: accounts someone has opened, left alone and named for the owner.
    /// `names_kept`: rows now banned that still go by their old name, every other being taken.
    ImportBansDone {
        made: u32,
        converted: u32,
        claimed: Vec<String>,
        names_kept: Vec<String>,
    },
    MoveAccounts {
        search: String,
        offset: u32,
        filter: MoveFilter,
        total: u32,
        rows: Vec<MoveAccount>,
    },
    MoveStatus {
        claimed: u32,
        waiting: u32,
        banned: u32,
        power_waiting: u32,
        excluded: u32,
        unclaimed_days: u32,
        runs: Vec<MoveRun>,
    },
    PowerWaiting {
        offset: u32,
        total: u32,
        rows: Vec<PowerRow>,
    },
    /// (decimal id, they asked for it themselves, their posts go, when), by id.
    MoveExcluded {
        ids: Vec<(String, bool, bool, i64)>,
        more: bool,
    },
    /// `more`: send `ImportUndo` again. The counts are what this call did, for the panel to
    /// add up. `archive_rows`: the stored count of the whole run, so "about"; a worker takes
    /// them after this.
    ImportUndone {
        run: i64,
        more: bool,
        accounts: u32,
        kept_claimed: u32,
        groups: u32,
        groups_kept: Vec<String>,
        channels: u32,
        emotes: u32,
        archive_rows: u64,
    },
    ArchiveDeleted {
        rows: u64,
    },
    /// Whoever wrote it (`author` 0) is not listed: the relay holds every row to those itself.
    /// `more`: ask again past the last row.
    ArchiveWishes {
        rows: Vec<ArchiveWish>,
        more: bool,
    },
}

/// A wrapped epoch key for one member (`AccountRequest::EpochPut`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WrapIn {
    pub recipient: [u8; 16],
    pub wrapped: Vec<u8>,
}

/// A chain's state for one reader, at one index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainRow {
    pub recipient: [u8; 16],
    pub index: u32,
    pub wrapped: Vec<u8>,
}

/// A new bucket, or a new version of one, with everyone in it: their seat rows and our
/// own, the sealed list, and from a new version the link down, `(old version, link)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BucketIn {
    pub bucket: u64,
    pub version: u32,
    pub list: Vec<u8>,
    pub seats: Vec<WrapIn>,
    pub down: Option<(u32, Vec<u8>)>,
}

/// A chain's state at `index`, sealed to everyone in one version of a bucket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainSeal {
    pub bucket: u64,
    pub version: u32,
    pub index: u32,
    pub sealed: Vec<u8>,
}

/// One chain a reader wants to open. `from`: it holds a state there at this index, and
/// needs only the steps up from it and the chain's link. `None`: it holds nothing yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainAsk {
    pub owner: [u8; 16],
    pub chain: u32,
    pub from: Option<u32>,
}

/// What opens one chain for the reader asking, at most one state of each kind: a chain
/// sealed to a hundred buckets of theirs costs them what one does.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChainKeys {
    pub owner: [u8; 16],
    pub chain: u32,
    /// The reader's own chain: its start, under the reader's own key.
    pub self_wrap: Option<Vec<u8>>,
    /// `(index, row)` of a state wrapped to the reader alone.
    pub direct: Option<(u32, Vec<u8>)>,
    /// The state sealed to a bucket the reader sits in.
    pub seal: Option<ChainSeal>,
    /// The reader's row in that bucket: `(version, row)`, at or above the seal's.
    pub seat: Option<(u32, Vec<u8>)>,
    /// From that version down to the seal's: `(new, old, link)`.
    pub down: Vec<(u32, u32, Vec<u8>)>,
    /// `(older chain, link)`.
    pub link: Option<(u32, Vec<u8>)>,
    /// `(index, step)`: the step into `index + 1`, from where the reader stands up.
    pub steps: Vec<(u32, Vec<u8>)>,
}

/// One of our own chains, as `AccountReply::OwnChains` reads it back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnChain {
    pub chain: u32,
    pub top: u32,
    /// Its last frame came. A chain that stays unfinished goes within the hour.
    pub done: bool,
    pub self_wrap: Vec<u8>,
    pub older: Option<u32>,
}

/// One of our own buckets at its newest version. `sealed`: the newest chain is sealed
/// to it, so it is one to rotate and seal to next.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnBucket {
    pub bucket: u64,
    pub version: u32,
    pub own_row: Vec<u8>,
    pub seats: u32,
    pub sealed: bool,
}

/// A wrapped epoch key for us, from `owner`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WrapOut {
    pub owner: [u8; 16],
    pub epoch: u32,
    pub wrapped: Vec<u8>,
}

/// An account's Kyber1024 kept key as the relay has it; the client checks the signature
/// against the identity it pinned for `account` before sealing anything to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeptKemInfo {
    pub account: [u8; 16],
    pub kem: Vec<u8>,
    pub sig: Vec<u8>,
}

/// Most `KeptKemInfo` in one `KeptKems` (about 1.65 KB each), under a frame.
pub const KEPT_KEMS_PER_REPLY: usize = 24;

/// An account's keys as the relay has them; the client checks the
/// signature against the identity it pinned before using `logkey`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogKeyInfo {
    pub account: [u8; 16],
    /// The account's name, for filing what it wrote.
    pub name: String,
    pub identity: Vec<u8>,
    pub logkey: Vec<u8>,
    pub sig: Vec<u8>,
}

/// One stored message, still sealed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: i64,
    pub sender: [u8; 16],
    pub epoch: u32,
    /// When the relay filed it (Unix ms).
    pub server_at: u64,
    pub ct: Vec<u8>,
}

/// Messages sent from server to client over the control stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ServerMessage {
    /// Authentication succeeded. Media travels on the same QUIC connection
    /// (datagrams + per-frame streams), so there is nothing else to set up.
    Authenticated {
        user_id: UserId,
        session_id: SessionId,
        /// The relay has accounts (protocol v11); `None` when it has none.
        #[serde(default)]
        accounts: Option<RelayAccounts>,
        /// The account this connection signed in with.
        #[serde(default)]
        account: Option<AccountInfo>,
        /// The relay keeps files (protocol v13); `None` when it does not.
        #[serde(default)]
        files: Option<FileLimits>,
        /// The relay has emotes (protocol v14); `None` when it has none.
        #[serde(default)]
        emotes: Option<EmoteAccess>,
    },

    /// Authentication failed.
    AuthError { reason: String },

    /// Full channel list (sent on connect and on request).
    ChannelList { channels: Vec<ChannelInfo> },

    /// A user joined a channel.
    UserJoined { user: UserInfo },

    /// A user left a channel.
    UserLeft {
        user_id: UserId,
        channel_id: ChannelId,
    },

    /// Full user list for a channel (sent when client joins a channel).
    UserList {
        channel_id: ChannelId,
        users: Vec<UserInfo>,
    },

    /// A user changed their mute state.
    UserMuted { user_id: UserId, muted: bool },

    /// A user changed their deafen state.
    UserDeafened { user_id: UserId, deafened: bool },

    /// A user started or stopped answering requests for recent channel chat
    /// (protocol v9). Broadcast to everyone, not just one channel: a text
    /// channel's subscribers are standing in voice channels of their own.
    UserHistorySharing { user_id: UserId, enabled: bool },

    /// Server-initiated keepalive ping. Client should reply with ClientMessage::Ping.
    Ping { timestamp: u64 },

    /// Pong response for latency measurement.
    Pong { timestamp: u64 },

    /// Server is shutting down.
    ServerShutdown { reason: String },

    /// Client was moved to a different channel.
    MovedToChannel { channel_id: ChannelId },

    /// A new channel was created.
    ChannelCreated { channel: ChannelInfo },

    /// A channel was deleted.
    ChannelDeleted { channel_id: ChannelId },

    /// Error response for channel operations.
    ChannelError { reason: String },

    /// A channel's info was updated (e.g. password changed).
    ChannelUpdated { channel: ChannelInfo },

    /// You were kicked from a channel.
    Kicked {
        channel_id: ChannelId,
        reason: String,
    },

    /// Response to RequestChannelUsers — preview user list (does not imply join).
    ChannelUsers {
        channel_id: ChannelId,
        users: Vec<UserInfo>,
    },

    /// You received a channel invite.
    InviteReceived {
        channel_id: ChannelId,
        channel_name: String,
        invited_by: String,
    },

    /// A user accepted your channel invite.
    InviteAccepted {
        channel_id: ChannelId,
        user_id: UserId,
    },

    /// A user declined your channel invite.
    InviteDeclined {
        channel_id: ChannelId,
        user_id: UserId,
    },

    /// A user in your channel started screen sharing.
    ScreenShareStarted {
        user_id: UserId,
        username: String,
        resolution: u16,
    },

    /// A user in your channel stopped screen sharing.
    ScreenShareStopped { user_id: UserId },

    /// Confirmation that you are now watching a user's screen share. Carries the
    /// share's codec: this is the only message a late joiner gets before frames
    /// arrive (`ScreenShareStarted` went out before they clicked watch).
    WatchingScreenShare {
        sharer_user_id: UserId,
        codec: VideoCodec,
        /// The sharer's `StartScreenShare.same_clock` (protocol 28): its sound and picture
        /// stamps share one clock. Without it (an older sharer or relay) a viewer holds
        /// neither to the other.
        same_clock: bool,
    },

    /// You stopped watching a screen share.
    StoppedWatchingScreenShare { reason: String },

    /// Your viewer count changed (sharer only). 0 = stop capture, 1+ = start capture.
    ViewerCountChanged { viewer_count: u32 },

    /// A viewer requested a keyframe (sharer only).
    KeyframeRequested,

    /// Error response for screen share operations.
    ScreenShareError { reason: String },

    // ── E2E Encryption messages ───────────────────────────────────────
    /// Pre-key bundle response for session establishment.
    PreKeyBundle {
        user_id: UserId,
        bundle: PreKeyBundleData,
    },

    /// Pre-key bundle not available (user offline or keys exhausted).
    PreKeyBundleUnavailable { user_id: UserId },

    /// A remote user's identity key changed (trust-on-first-use warning).
    IdentityKeyChanged {
        user_id: UserId,
        new_identity_key: Vec<u8>,
    },

    /// An encrypted direct message was received (relayed by server).
    EncryptedDirectChatMessage {
        from_user_id: UserId,
        from_username: String,
        to_user_id: UserId,
        ciphertext: Vec<u8>,
        message_type: u8,
        timestamp: u64,
        /// The sender's account, as a roster row would show it (since 25: the lobby is
        /// not sent whole, so an app may hold no row for them).
        account: Option<[u8; 16]>,
    },

    /// An encrypted channel message was received.
    EncryptedChannelChatMessage {
        channel_id: ChannelId,
        user_id: UserId,
        username: String,
        ciphertext: Vec<u8>,
        timestamp: u64,
    },

    /// A sender key distribution message was received (pairwise-encrypted).
    SenderKeyReceived {
        channel_id: ChannelId,
        from_user_id: UserId,
        distribution_message: Vec<u8>,
        /// 1 = PreKeySignalMessage, 2 = SignalMessage.
        #[serde(default)]
        message_type: u8,
    },

    /// A media encryption key was received (peer-to-peer, encrypted via Signal).
    /// The server relays it blind; it never holds media keys.
    MediaKeyReceived {
        channel_id: ChannelId,
        from_user_id: UserId,
        encrypted_media_key: Vec<u8>,
        /// 1 = PreKeySignalMessage, 2 = SignalMessage.
        message_type: u8,
    },

    /// Another user poked you. Message is E2E encrypted ciphertext.
    PokeReceived {
        from_user_id: UserId,
        from_username: String,
        ciphertext: Vec<u8>,
        message_type: u8,
        /// As on `EncryptedDirectChatMessage`.
        account: Option<[u8; 16]>,
    },

    // ── Moderation ───────────────────────────────────────────────────
    /// A user's admin status changed (broadcast to everyone; the admin's own
    /// client sees its login confirmed this way).
    AdminStatus { user_id: UserId, is_admin: bool },

    /// An admin command was refused.
    AdminError { reason: String },

    /// Active bans, all in one frame: how a relay before protocol 20 answers. One at 20
    /// sends `AdminBansPaged`.
    AdminBans { bans: Vec<BanInfo> },

    /// The server is closing this connection (kick or ban). Clients must not
    /// auto-reconnect.
    Disconnected { reason: String },

    // ── Channel history hand-off ─────────────────────────────────────
    /// A newcomer asks you for recent chat of the channel you share.
    ChannelHistoryRequested {
        channel_id: ChannelId,
        from_user_id: UserId,
    },

    /// Recent channel chat from a member (pairwise-encrypted).
    ChannelHistoryReceived {
        channel_id: ChannelId,
        from_user_id: UserId,
        from_username: String,
        ciphertext: Vec<u8>,
        /// 1 = PreKeySignalMessage, 2 = SignalMessage.
        message_type: u8,
    },

    // ── Screen share congestion control ──────────────────────────────
    /// One of your viewers reported frame loss (sharer only).
    VideoLossReported {
        viewer_user_id: UserId,
        frames_dropped: u32,
        frames_received: u32,
    },

    // ── Direct messages ──────────────────────────────────────────────
    /// A direct message found nobody to deliver it to: that user has left the
    /// server (protocol v10). User ids are never handed out twice, so they are
    /// not coming back under this one.
    DirectMessageUndelivered { target_user_id: UserId },

    // ── Accounts (protocol v11) ──────────────────────────────────────
    /// The next step of an account sign-in.
    AuthStep(AuthStep),

    /// An answer to an `AccountRequest`, or news about the account.
    Account(AccountReply),

    // ── Pre-keys (protocol v12) ──────────────────────────────────────
    /// The relay has handed out all but `remaining` of your one-time pre-keys:
    /// send more with `UploadPreKeys`.
    PreKeysLow { remaining: u32 },

    /// The connection is refused, in a form every later version can read: this
    /// variant's index and fields never change (protocol v12, frozen). `code`
    /// is a number, not an enum, so a newer relay's new reason still decodes.
    /// Sent only to clients of protocol 12 or later; older ones get `AuthError`.
    Refused {
        code: u16,
        server_protocol: u32,
        server_version: String,
        text: String,
    },

    // ── Files (protocol v13) ─────────────────────────────────────────
    /// Upload the blob: `PUT /f/v1/<hash>?offset=N` in chunks of at most
    /// 1 MiB, each with `Authorization: Bearer <ticket>`, each starting where
    /// the last ended. The ticket lasts ten minutes from the last chunk of
    /// 64 KiB or more (an hour at most), or until this connection ends. Size
    /// chunks to the link; a chunk cut off without an answer is sent again
    /// from the same offset, smaller.
    FileUploadReady { hash: [u8; 32], ticket: String },

    /// The relay has the blob, checked against its id.
    FileStored { hash: [u8; 32] },

    /// Download the blob: `GET /f/v1/<hash>` with `Range` (at most 1 MiB per
    /// request) and `Authorization: Bearer <ticket>`. `size` is the blob's.
    FileReady {
        hash: [u8; 32],
        ticket: String,
        size: u64,
    },

    /// An upload or a fetch is refused. `code` is for programs (`FILE_*`
    /// below: under 100 the same request gets the same answer, from 100 a
    /// later one may not); `reason` is for people.
    FileRefused {
        hash: [u8; 32],
        code: u16,
        reason: String,
    },

    /// A member asked for a blob the relay no longer has. Upload it again
    /// (`FileUpload`) if you hold it and a message in `conv`, as you name it,
    /// refers to it. In a channel it names no one, so who asked stays
    /// unknown; a direct conversation's `conv` names its other party.
    FileWanted { conv: FileConv, hash: [u8; 32] },

    /// The blob has gone; its conversations' members online are being asked
    /// for it. `FileReady` follows once one has uploaded it, or
    /// `FileUnavailable` when nobody started within a minute, or
    /// `FileRefused` (a budget) when it lands.
    FileSeeking { hash: [u8; 32] },

    /// Nobody online had the blob in time.
    FileUnavailable { hash: [u8; 32] },

    // ── Emotes (protocol v14) ────────────────────────────────────────
    /// The server's emotes and stickers, and whether stickers may be sent:
    /// after the channel list on join, and again whenever an admin changes
    /// them (a second or so later, so an import is one list, not hundreds).
    EmoteList { stickers: bool, emotes: Vec<Emote> },

    /// Upload the emote's file: one `PUT /e/v1/<hash>` with the whole file
    /// and `Authorization: Bearer <ticket>`, within ten minutes. The list
    /// follows. `name` is the add's (v15).
    EmoteTicket {
        hash: [u8; 32],
        name: String,
        ticket: String,
    },

    /// An emote change was refused, or its upload failed. `name` is the
    /// emote's, empty for the sticker switch.
    EmoteError { name: String, reason: String },

    // ── Groups (protocol v16) ────────────────────────────────────────
    /// A member's badges or privileges changed: replace them in the roster.
    /// Sent to the people the roster already shows them to.
    UserUpdated { user: UserInfo },

    /// In this channel you may only listen and read (its gate names who may
    /// speak, and you are not in those groups), or (`on: false`) speak again.
    ListenOnly { channel_id: ChannelId, on: bool },

    /// Where channels sit (protocol v18), on a relay with accounts: the persistent
    /// channels this member sees, in order, and their categories, in order.
    ChannelLayout {
        categories: Vec<ChannelCategory>,
        channels: Vec<ChannelPlace>,
    },

    /// The badged groups in the server's order (protocol v18), on a relay with
    /// accounts: at connect and when one changes. Every badge, whoever holds it: a
    /// badge is a public label. What a group is called stays with who manages groups.
    GroupStyles { groups: Vec<GroupStyle> },

    /// What `ClientMessage::ProfilesGet` asked, or a change (protocol v18).
    Profiles { profiles: Vec<ProfileInfo> },

    /// What `ClientMessage::ProfilePictureGet` asked (protocol v18). Empty: there
    /// is no such picture. Sanitized by the client before it is shown.
    ProfilePicture { hash: [u8; 32], image: Vec<u8> },

    /// What this server calls itself (protocol v18): at connect when it says
    /// anything, and when it changes. Its address stays what identifies it: a client
    /// shows this beside the address and keeps it out of its bookmarks. The icon
    /// is fetched as `ClientMessage::ProfilePictureGet`.
    ServerProfile {
        name: String,
        description: String,
        icon: Option<[u8; 32]>,
    },

    /// These members may (or from now on may not) call on everybody with
    /// `@everyone`, `@here` or `@&badge` (protocol v18). Only the holders: the first
    /// one after connecting is all of them. Advisory, as a pin's right is: the text
    /// is end-to-end, and only clients act on it.
    MentionPower { user_ids: Vec<UserId>, on: bool },

    /// Every badge of our own groups (protocol v18), so `@&badge` reaches us even
    /// where our row shows only the top ones (`MAX_BADGES`). Told to us alone.
    MyBadges { badges: Vec<String> },

    /// One change, or everyone held right after connect (protocol v19). `voice`,
    /// `text` and `direct` all false: lifted.
    Restrictions { list: Vec<Restriction> },

    /// Every account holding a privilege (protocol v19), the whole list: at connect
    /// and when it changes. By account, since a stored hide must still count when its
    /// moderator is away. Advisory, as a pin's right is: chat is end to end, and only
    /// clients act on it.
    ChatMods { mods: Vec<ChatMod> },

    /// This server says these posts were removed (protocol v19): at once, and
    /// everything still in its log right after connect. Clients hide their copies in
    /// channels, never delete them, and never touch direct messages. It names no
    /// channel and no reason.
    PostsHidden { marks: Vec<PostsMark> },

    /// What `ReportTakersGet` asked (protocol v19): online first, at most
    /// `MAX_REPORT_TAKERS`.
    ReportTakers { takers: Vec<ReportTaker> },

    /// A page of the active bans (protocol v20): the answer to `AdminBansPage`, to
    /// `AdminListBans`, and to a change, which is offset 0 of no search. Never over a
    /// frame, as `AdminBans` is past some hundreds of rows. `total` counts what the search
    /// finds; a client asks on from however many rows it holds.
    AdminBansPaged {
        search: String,
        offset: u32,
        total: u32,
        bans: Vec<BanInfo>,
    },

    // ── Text channels on the live path (protocol v21) ────────────────
    /// What `JoinTextChannels`, a click into a text channel or going whole answers, or a
    /// gate that came or went: `(channel_id, listen_only, gated, last_post_ms)`, 0 for no
    /// post since this relay started. `refused`: not there, behind a gate, or only `*`
    /// lets them in; one answer for all of them. A long answer is several of these.
    TextJoined {
        joined: Vec<(ChannelId, bool, bool, u64)>,
        refused: Vec<ChannelId>,
    },
    /// What `KeyCheck` asked. `ids` are people a General or public-room list names;
    /// `rows`, in full, are the others. `more`: another frame of them follows.
    /// `refused`: this person may not post there now, and the post would be refused too.
    KeysOwed {
        channel_id: ChannelId,
        ids: Vec<UserId>,
        rows: Vec<UserInfo>,
        more: bool,
        refused: bool,
    },
    /// `from` is about to write to you and has no session with you: open one with this
    /// bundle, and send `ClientMessage::SessionHello`. A hello alone names nobody.
    SessionAsked {
        channel_id: ChannelId,
        from: UserId,
        account: Option<[u8; 16]>,
        name: String,
        bundle: PreKeyBundleData,
    },
    /// A follower opened the session you asked for.
    SessionHello {
        from: UserId,
        message_type: u8,
        ciphertext: Vec<u8>,
    },
    /// A writer's sender key.
    TextKeyReceived {
        channel_id: ChannelId,
        from: UserId,
        account: Option<[u8; 16]>,
        message_type: u8,
        ciphertext: Vec<u8>,
    },
    /// `from` lacks your key here, or (`reset`) failed to read it.
    KeyWanted {
        channel_id: ChannelId,
        from: UserId,
        reset: bool,
    },
    /// What `RequestChannelPage` asked, or the rest of a roster too long for one frame. In a
    /// text channel, `ids` and `rows` as `KeysOwed` has them; in a room, all `rows`.
    /// `next`: the `after` to ask on from, 0 at the end. `total`: everyone it will list.
    /// Nobody, for a channel that is not there or not for the asker's eyes.
    ChannelPage {
        channel_id: ChannelId,
        ids: Vec<UserId>,
        rows: Vec<UserInfo>,
        next: UserId,
        total: u32,
    },
    /// Quiet channels with news, each minute: `(channel_id, last_post_ms)`.
    ChannelMarks { marks: Vec<(ChannelId, u64)> },
    /// Out of a channel you may no longer enter, or that is going. Unlike `Kicked` it
    /// leaves no mark: you follow it again when you may.
    Evicted {
        channel_id: ChannelId,
        reason: String,
    },
    /// Someone you hold a key with is out of these channels: start a new chain. It names
    /// nobody, and reaches only writers who keyed them.
    ChannelExits { channels: Vec<ChannelId> },
    /// A post in a text channel, with what a reader would otherwise read off a roster.
    /// The flags are the relay's word, as a roster's are.
    TextPost {
        channel_id: ChannelId,
        user_id: UserId,
        username: String,
        account: Option<[u8; 16]>,
        is_admin: bool,
        is_moderator: bool,
        ciphertext: Vec<u8>,
        timestamp: u64,
    },
    /// Part of a channel list too long for one frame, in order; a `ChannelList` is always a
    /// whole one. `more`: and more after this.
    ChannelListMore {
        channels: Vec<ChannelInfo>,
        more: bool,
    },
    /// `user_id` was put out of this gated or hand-joined channel, or left it: answer them
    /// nothing from here on, whatever the last list said.
    MemberGone {
        channel_id: ChannelId,
        user_id: UserId,
    },

    // ── The lobby on a big relay (protocol v25) ─────────────────────
    /// How many are in the channels whose count changed, the lobby's included, at most
    /// once a second. Since 25 the joins and leaves of the lobby are not told to everyone.
    ChannelCounts { counts: Vec<(ChannelId, u32)> },
    /// What `RequestLobbyPage` asked. `next`: where to ask on from, `None` at the end.
    /// `total`: everyone it lists, those matching with a prefix. `sections`: each
    /// section's rank and how many stand in it, of the whole lobby. `prefix`: as asked, so
    /// an app tells a list's page from a search for a name being typed.
    LobbyPage {
        rows: Vec<UserInfo>,
        next: Option<LobbyCursor>,
        total: u32,
        sections: Vec<(u16, u32)>,
        prefix: String,
    },
    /// What `LookupUsers` asked: whoever was found. `gone`: asked ids that are not online.
    Users {
        rows: Vec<UserInfo>,
        gone: Vec<UserId>,
    },
    /// A watch the relay will not start: the share is full, the relay sends all the video
    /// it may, or the share is gone. Unlike `ScreenShareError` it is no word about one's
    /// own share (protocol v25).
    WatchRefused {
        sharer_user_id: UserId,
        reason: String,
    },
    /// What `ClientMessage::AdminLoad` asked.
    AdminLoad { report: LoadReport },

    // ── The media edge pool (protocol v26) ──────────────────────────
    /// Where the share being watched comes from, when the relay places the viewer on an
    /// edge (right after `WatchingScreenShare`) or moves it: `Some`, from that edge;
    /// `None`, over this connection again, as it does without any `WatchAt`. `placement`
    /// is new on every one, and `EdgeFailed` names it. One for a share the app is not
    /// watching is ignored.
    WatchAt {
        sharer_user_id: UserId,
        placement: u64,
        edge: Option<EdgeView>,
    },
    /// To a sharer with more than 8 viewers, at most once a second, in place of each
    /// viewer's `VideoLossReported`: how many of the `viewers` reported loss lately.
    VideoLossSummary { reporters: u32, viewers: u32 },

    // ── The group epoch key (protocol v26, docs/GROUP-KEY.md) ───────
    // The multi-part ones go in order on the control stream (`gk::Parts`).
    /// The frame right after `Authenticated`: whether this relay uses the group key
    /// (`on`), the run of its `r:` ids, and its clock (unix seconds).
    GroupKeys { on: bool, run: [u8; 16], clock: u64 },
    /// One part of what `EpochFetch` asked, or a push.
    EpochIn {
        group: String,
        part: u16,
        last: bool,
        piece: Box<InPiece>,
    },
    /// The fetch is queued, or cannot be answered yet; `why` is a `wait` code.
    EpochWait {
        group: String,
        why: u8,
        detail: String,
    },
    /// One part of due `due`, to one keyholder.
    EpochDue {
        group: String,
        due: u64,
        part: u16,
        last: bool,
        piece: Box<DuePiece>,
    },
    /// The commit for `due` lost or failed; `reason` is a `stale` code, and `head` lets
    /// the keyholder rebase.
    EpochStale {
        group: String,
        due: u64,
        reason: u8,
        detail: String,
        head: Option<WalkLinkIn>,
    },
    /// What `EpochListsWanted` asked, at most `LISTS_PER_FRAME` lists a frame; `more`: and
    /// more after this.
    EpochLists {
        group: String,
        gen: [u8; 16],
        lists: Vec<ListIn>,
        more: bool,
    },
    /// One part of the keyring at `(epoch, join)`, for `KeyringWanted`.
    KeyringIn {
        group: String,
        gen: [u8; 16],
        epoch: u32,
        join: u32,
        part: u16,
        last: bool,
        piece: KeyringPiece,
    },
    /// An exit entered a batch: writers start a new chain.
    EpochExit {
        group: String,
        gen: [u8; 16],
        seq: u64,
    },
    /// A post under the group key: `TextPost`'s fields and the group's. `writer` opens
    /// its blob.
    EpochPostIn {
        channel_id: ChannelId,
        group: String,
        gen: [u8; 16],
        epoch: u32,
        user_id: UserId,
        username: String,
        account: Option<[u8; 16]>,
        is_admin: bool,
        is_moderator: bool,
        writer: GkMember,
        blob: Option<Vec<u8>>,
        ciphertext: Vec<u8>,
        timestamp: u64,
    },
    /// What `EpochBlobWanted` asked: at most `BLOBS_MAX` blobs.
    EpochBlob {
        group: String,
        gen: [u8; 16],
        epoch: u32,
        writer: GkWriter,
        blobs: Vec<Vec<u8>>,
    },
    /// One part of what `EpochNames` asked, or the push of a gated Join.
    EpochNamesIn {
        group: String,
        part: u16,
        last: bool,
        piece: NamesPiece,
    },
    /// A request refused; `what` and `why` are `refused_what` and `refused_why` codes.
    EpochRefused {
        group: String,
        what: u8,
        why: u8,
        detail: String,
    },
    /// One part of a voice room's seats.
    VoiceSeats {
        channel_id: ChannelId,
        group: String,
        part: u16,
        last: bool,
        piece: VoiceSeatsPiece,
    },
    /// To an account's sessions: `left` groups are not yet re-seated at seat-key counter
    /// `n`.
    EpochReseated { n: u32, left: u32 },
    /// To the writer's own connection: its `EpochPost` in `group` was taken (went to the
    /// channel's readers), never sent for one refused. `post` is the first 16 bytes of
    /// SHA-256 over the post's `ciphertext` (voipc-crypto `group_key::wire::post_digest`): the
    /// app files that post's kept copy now, under the epoch it went under.
    EpochPostTaken { group: String, post: [u8; 16] },

    // ── Voice protection (protocol v27) ─────────────────────────────
    /// To a talker that is on air, once a second: what the relay saw of its voice in the
    /// last second, counted from what it handles anyway (never from audio, which it cannot
    /// read). `uplink_permille`: of the talker's voice packets, how many per thousand did
    /// not reach the relay (gaps in their cleartext sequence). `listeners`: how many other
    /// members its channel has (all of them in a routed channel too, never how many are in
    /// range). `lossy_listeners`: of those, how many lost at least 3 % on the way out
    /// (their QUIC path's loss, and voice their queue at the relay dropped);
    /// `worst_downlink_permille`: the worst of them. The talker's app switches its burst
    /// protection (DRED) on and off by it, and shows the uplink figure. Counts only, never
    /// who.
    VoiceLossSummary {
        uplink_permille: u16,
        listeners: u32,
        lossy_listeners: u32,
        worst_downlink_permille: u16,
    },

    // ── Share links and the camera (protocol v28) ───────────────────
    /// To a sharer, once a second while it has something to say: what the relay saw of its
    /// viewers' links in the last second, counted from what it handles anyway (timing, sizes,
    /// its own queues), never from the picture, which it cannot read. `viewers`: how many
    /// watch now. `dropped`: of those, how many it dropped frames for (its admission, a full
    /// queue). `behind`: how many have frames waiting at the relay longer than their link
    /// takes them. Counts only, never who: with them a sharer tells one viewer's bad link
    /// from its own.
    ShareLinkSummary {
        viewers: u32,
        dropped: u32,
        behind: u32,
    },
    /// To a sharer, when a viewer comes or goes: the codecs every one of its viewers decodes
    /// (the intersection of their `WatchScreenShare.decodes`), so it picks AV1 only when all
    /// of them have it. Empty: some viewer said nothing.
    ShareViewerCodecs { codecs: u16 },
    /// A member of your channel turned their camera on, or (on joining a channel) has it on:
    /// `StartCamera`'s fields.
    CameraStarted {
        user_id: UserId,
        codec: VideoCodec,
        width: u16,
        height: u16,
        same_clock: bool,
    },
    /// A member of your channel turned their camera off, or left.
    CameraStopped { user_id: UserId },
    /// To a camera's sender: how many watch it now (0: encode nothing), and the codecs all of
    /// them decode (as `ShareViewerCodecs`).
    CameraViewerCount { count: u32, decodes: u16 },
    /// To a camera's sender: a viewer needs a keyframe.
    CameraKeyframeRequested,
    /// To a camera's sender, as `ShareLinkSummary` for a share: `reporters` of the `viewers`
    /// reported loss lately (`CameraLossReport`), the relay dropped frames for `dropped`,
    /// and `behind` are behind. Counts only, never who.
    CameraLinkSummary {
        viewers: u32,
        reporters: u32,
        dropped: u32,
        behind: u32,
    },
    /// A camera start the relay will not carry: cameras are off in this channel, the
    /// channel's cameras are full, this member may not speak here, or the relay carries no
    /// cameras yet. Never a disconnect.
    CameraRefused { reason: String },
}

/// A relay's refusal of `AccountRequest::KeyChallenge` for an account whose password is not a
/// login key yet (protocol v22): a session that does not know (signed in with a remembered
/// device or a provider) proves the password the old way, with its secret, on hearing this.
pub const NOT_KEYED: &str = "This account's password has not moved to its login key yet.";

pub const PAIR_SAID_NO: &str = "Your other device said no.";
pub const PAIR_NO_ANSWER: &str = "Your other device did not answer.";
pub const PAIR_TOO_LATE: &str = "Your other device did not answer in time.";
pub const PAIR_NOBODY_ONLINE: &str = "No other device of yours is online here.";
pub const PAIR_TOO_MANY: &str = "Too many requests to your other device. Try again later.";
/// All a client shows of `AuthStep::PairRefused`. A person in a pairing is looking for a
/// code to type, so a relay picks among these and writes nothing of its own.
pub const PAIR_REFUSALS: [&str; 5] = [
    PAIR_SAID_NO,
    PAIR_NO_ANSWER,
    PAIR_TOO_LATE,
    PAIR_NOBODY_ONLINE,
    PAIR_TOO_MANY,
];

/// `FileRefused.code`, final for this hash: not in a conversation of the
/// asker's (or no such conversation).
pub const FILE_NOT_HERE: u16 = 1;
/// The relay keeps no files.
pub const FILE_OFF: u16 = 2;
/// Larger than this relay takes.
pub const FILE_TOO_LARGE: u16 = 3;
/// Posted in too many places.
pub const FILE_PLACES: u16 = 4;
/// The uploaded bytes are not the blob the hash names.
pub const FILE_MISMATCH: u16 = 5;
/// From here on a later try may succeed. Too many at once: slow down.
pub const FILE_RATE: u16 = 100;
/// The asker's hourly upload or download budget is spent.
pub const FILE_BUDGET: u16 = 101;
/// The relay is busy: no space, or other uploads first.
pub const FILE_BUSY: u16 = 102;
/// The upload stalled.
pub const FILE_STALLED: u16 = 103;
/// The upload took too long.
pub const FILE_EXPIRED: u16 = 104;
/// The relay could not store the blob.
pub const FILE_FAILED: u16 = 105;

/// `Refused.code`: the client speaks another protocol version.
/// `server_protocol` above the client's means the client must update.
pub const REFUSED_VERSION: u16 = 1;
/// The first protocol version that decodes `ServerMessage::Refused`.
pub const FIRST_STRUCTURED_REFUSAL: u32 = 12;
