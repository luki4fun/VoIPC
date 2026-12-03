use super::*;
use std::net::Ipv4Addr;

use voipc_protocol::codec::{decode_server_msg, encode_client_msg};

use crate::config::ServerConfig;
use crate::settings::ServerSettings;
use voipc_crypto::bind::Binding;

/// Every test connection's TLS exporter (`voipc_crypto::bind`): what a client in a test
/// binds its proofs to, as an app does to its own end of the TLS session.
pub(crate) const TEST_BIND: [u8; 32] = [0x5a; 32];

/// How long a test waits for something that has to happen before it calls it hung. A limit,
/// not a speed check: on a CI runner's disk one 200-member import batch took past the 5 s
/// these waits had, and failed CI run 42080222449 (`TMPDIR` on a disk reproduces it; in RAM
/// it never happens). How fast an import is belongs to its own measurement.
const HANG: Duration = Duration::from_secs(60);

#[test]
fn names_refuse_invisible_and_reordering_characters() {
    let bad = |name: &str| name.chars().any(bad_name_char);
    assert!(bad("admin\u{200B}"), "zero-width space");
    assert!(bad("Luki\u{202E}0240#"), "RTL override");
    assert!(
        bad("\u{3164}"),
        "Hangul filler, a name that prints as nothing"
    );
    assert!(bad("tab\there"), "control characters, as before");
    for fine in [
        "Luki#0420",
        "Zoë",
        "Ærøskøbing",
        "名前",
        "Ελένη",
        "a b-c_d.e",
    ] {
        assert!(!bad(fine), "{fine} must pass");
    }
}

/// Drives `handle_connection` over an in-memory duplex without QUIC —
/// exactly how the session bridge feeds it.
#[tokio::test]
async fn authenticates_over_duplex() {
    let config = legacy_config();
    let state = Arc::new(ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ));
    let (mut client, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, sid_rx) = oneshot::channel();
    let mut handler = tokio::spawn(handle_connection(
        server,
        "test".into(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));

    let auth = ClientMessage::Authenticate {
        username: "web".into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    client
        .write_all(&encode_client_msg(&auth).unwrap())
        .await
        .unwrap();

    let mut buf = BytesMut::new();
    let mut replies = Vec::new();
    let read_replies = async {
        while replies.len() < 4 {
            let n = client.read_buf(&mut buf).await.unwrap();
            assert!(n > 0, "server closed the connection");
            while let Some(payload) = try_decode_frame(&mut buf).unwrap() {
                replies.push(decode_server_msg(&payload).unwrap());
            }
        }
    };
    tokio::time::timeout(HANG, read_replies)
        .await
        .expect("replies before the hang guard");

    let ServerMessage::Authenticated { session_id, .. } = replies[0] else {
        panic!("expected Authenticated, got {:?}", replies[0]);
    };
    // The group key's switch comes next, before anything another task sends (plan 1f.8)
    assert!(matches!(
        replies[1],
        ServerMessage::GroupKeys { on: false, .. }
    ));
    assert!(matches!(replies[2], ServerMessage::ChannelList { .. }));
    assert!(matches!(
        replies[3],
        ServerMessage::UserList { channel_id: 0, .. }
    ));
    assert_eq!(state.sessions.len(), 1);
    // The bridge learns the session id as soon as the session exists
    assert_eq!(sid_rx.await.unwrap(), session_id);

    // Dropping our end is what the bridge does on teardown: the handler
    // must see EOF and clean the session up.
    drop(client);
    tokio::time::timeout(HANG, &mut handler)
        .await
        .expect("handler exits after EOF")
        .unwrap();
    assert!(state.sessions.is_empty());
}

// ── Moderation ─────────────────────────────────────────────────────

struct Client {
    stream: tokio::io::DuplexStream,
    handler: tokio::task::JoinHandle<()>,
    buf: BytesMut,
}

impl Client {
    async fn send(&mut self, msg: &ClientMessage) {
        self.stream
            .write_all(&encode_client_msg(msg).unwrap())
            .await
            .unwrap();
    }

    /// `send` to a relay that may have ended the connection already, its last word still to
    /// be read: whether it went.
    async fn send_unless_closed(&mut self, msg: &ClientMessage) -> bool {
        self.stream
            .write_all(&encode_client_msg(msg).unwrap())
            .await
            .is_ok()
    }

    /// Next server message, or None once the server closed the stream.
    async fn next(&mut self) -> Option<ServerMessage> {
        loop {
            if let Some(payload) = try_decode_frame(&mut self.buf).unwrap() {
                return Some(decode_server_msg(&payload).unwrap());
            }
            let n = tokio::time::timeout(HANG, self.stream.read_buf(&mut self.buf))
                .await
                .expect("a server message before the hang guard")
                .unwrap();
            if n == 0 {
                return None;
            }
        }
    }

    /// Skips messages (broadcasts about other users) until `pred` matches.
    async fn expect(&mut self, what: &str, pred: impl Fn(&ServerMessage) -> bool) -> ServerMessage {
        loop {
            match self.next().await {
                Some(msg) if pred(&msg) => return msg,
                Some(_) => continue,
                None => panic!("connection closed while waiting for {what}"),
            }
        }
    }

    async fn assert_closed(mut self) {
        assert!(
            self.next().await.is_none(),
            "server should close the stream"
        );
        tokio::time::timeout(HANG, &mut self.handler)
            .await
            .expect("handler exits")
            .unwrap();
    }
}

/// The relay with the group key off (`group_key`'s default is on): the paths before it, which
/// the tests written for them hold to. `mod group_key` and `mod kept_group_key` have it on.
fn legacy_config() -> ServerConfig {
    ServerConfig {
        group_key: false,
        ..ServerConfig::default()
    }
}

fn admin_state() -> Arc<ServerState> {
    Arc::new(ServerState::new(
        &legacy_config(),
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ))
}

/// Authenticates `username` from `ip` over a duplex.
/// What a click into a text channel comes to: the relay's answer, and nobody else hears.
fn text_joined(channel_id: ChannelId) -> impl Fn(&ServerMessage) -> bool {
    move |m| matches!(m, ServerMessage::TextJoined { joined, .. } if joined.iter().any(|row| row.0 == channel_id))
}

/// What a writer does before its first post in a text channel: a post goes only to people
/// it has been told of.
async fn key_check(writer: &mut Client, channel_id: ChannelId) {
    writer
        .send(&ClientMessage::KeyCheck {
            channel_id,
            restart: true,
        })
        .await;
    writer
        .expect("KeysOwed", |m| {
            matches!(m, ServerMessage::KeysOwed { channel_id: c, more: false, .. } if *c == channel_id)
        })
        .await;
}

async fn connect(state: &Arc<ServerState>, username: &str, ip: IpAddr) -> Client {
    let mut client = open(state, username, ip).await;
    client
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await;
    client
}

/// Past all a connection does at first, auto-join included, which `Authenticated`
/// comes before: a ping is answered only after. What was sent by then is dropped.
async fn settled(c: &mut Client) {
    let stamp: u64 = rand::random();
    c.send(&ClientMessage::Ping { timestamp: stamp }).await;
    c.expect(
        "Pong",
        |m| matches!(m, ServerMessage::Pong { timestamp } if *timestamp == stamp),
    )
    .await;
}

/// Why the server turned `username` away.
async fn refusal(state: &Arc<ServerState>, username: &str) -> String {
    let mut client = open(state, username, IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    match client.next().await {
        Some(ServerMessage::AuthError { reason }) => reason,
        other => panic!("{username} was not refused: {other:?}"),
    }
}

/// Sends the `Authenticate` for `username` from `ip`, and no more.
async fn open(state: &Arc<ServerState>, username: &str, ip: IpAddr) -> Client {
    let (stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        username.into(),
        ip,
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut client = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    client
        .send(&ClientMessage::Authenticate {
            username: username.into(),
            protocol_version: PROTOCOL_VERSION,
            app_version: APP_VERSION.to_string(),
            identity_key: None,
            prekey_bundle: None,
            account: None,
        })
        .await;
    client
}

/// A channel is created and then joined, and the join can be refused —
/// the creator is out of join budget, or their password is wrong for the
/// channel they have just made. Before 0.9.0 the timer that removes an
/// empty channel was started only by a *leave*, so a channel nobody ever
/// joined stayed in the map for the life of the server. Enough of them, at
/// one channel per five seconds, and nobody on the server can create one
/// again.
#[tokio::test]
async fn a_channel_whose_creator_never_joined_it_goes_away_on_its_own() {
    let state = Arc::new(ServerState::new(
        &ServerConfig::default(),
        ServerSettings {
            empty_channel_timeout_secs: 0,
            ..ServerSettings::default()
        },
        Vec::new(),
        "test-admin-token".into(),
    ));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;

    // Spend the joins, so the auto-join that follows the creation cannot.
    {
        let mut session = state.sessions.get_mut(&1).unwrap();
        while session.join_rate.try_consume() {}
    }

    alice
        .send(&ClientMessage::CreateChannel {
            name: "Orphan".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: true,
        })
        .await;
    alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await;

    // The timer is spawned with a zero timeout, so it only needs the
    // scheduler to come round to it.
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        if state.channel_list().await.len() == 1 {
            break;
        }
    }
    let names: Vec<String> = state
        .channel_list()
        .await
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(
        names,
        vec!["General".to_string()],
        "the orphan stayed behind"
    );
}

/// The key material a client uploads is opaque to us and we hold it until
/// they disconnect. Unbounded, one client parks a hundred 60 KiB blobs in
/// our memory — and a bundle built from them is a message too long to
/// frame, so whoever asked for it is told nothing at all and can never open
/// a session with that person.
#[tokio::test]
async fn an_oversized_prekey_bundle_is_refused_at_the_door() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        "mallory".into(),
        lo,
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut client = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    client
        .send(&ClientMessage::Authenticate {
            username: "mallory".into(),
            protocol_version: PROTOCOL_VERSION,
            app_version: APP_VERSION.to_string(),
            identity_key: None,
            prekey_bundle: Some(PreKeyBundleData {
                identity_key: vec![0u8; 60_000],
                ..test_bundle(0)
            }),
            account: None,
        })
        .await;
    client
        .expect("AuthError", |m| {
            matches!(m, ServerMessage::AuthError { .. })
        })
        .await;
    assert_eq!(state.user_count(), 0, "the session was registered anyway");
}

/// ...and the same bound on the ones uploaded later, which arrive by
/// another door and used to be counted but not measured.
#[tokio::test]
async fn an_oversized_uploaded_prekey_is_not_stored() {
    let state = admin_state();
    let (mut alice, _) = connect_with_bundle(&state, "alice", test_bundle(0)).await;
    alice
        .send(&ClientMessage::UploadPreKeys {
            prekeys: vec![
                OneTimePreKey {
                    id: 1,
                    public_key: vec![0u8; 33],
                },
                OneTimePreKey {
                    id: 2,
                    public_key: vec![0u8; 60_000],
                },
            ],
        })
        .await;
    // Answered by nothing, so measure it against a round trip that is.
    alice.send(&ClientMessage::Ping { timestamp: 7 }).await;
    alice
        .expect("Pong", |m| matches!(m, ServerMessage::Pong { .. }))
        .await;

    let session = state.sessions.get(&1).unwrap();
    let prekeys = &session.bundle.as_ref().unwrap().prekeys;
    assert_eq!(prekeys.len(), 1, "the oversized key was stored");
    assert_eq!(prekeys[0].id, 1);
}

/// H1-08: a connection task that ends without its own cleanup (a panic)
/// still takes its session out, through the guard.
#[tokio::test]
async fn a_connection_task_that_dies_still_cleans_up() {
    let state = admin_state();
    let _alice = connect(&state, "alice", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    assert_eq!(state.user_count(), 1);
    drop(CleanupGuard {
        state: Some(state.clone()),
        user_id: 1,
        session_id: 1,
    });
    tokio::time::timeout(HANG, async {
        while state.user_count() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the session was cleaned up");
}

/// A bundle with `n` one-time keys and a Kyber key of the real size.
fn test_bundle(n: u32) -> PreKeyBundleData {
    PreKeyBundleData {
        registration_id: 1,
        device_id: 1,
        identity_key: vec![5u8; 33],
        signed_prekey_id: 1,
        signed_prekey: vec![0u8; 33],
        signed_prekey_signature: vec![0u8; 64],
        prekeys: (1..=n)
            .map(|id| OneTimePreKey {
                id,
                public_key: vec![id as u8; 33],
            })
            .collect(),
        kyber_prekey_id: 1,
        kyber_prekey: vec![7u8; MAX_KEM_KEY_BYTES],
        kyber_prekey_signature: vec![9u8; 64],
    }
}

/// Authenticates `username` with `bundle`; the client and its user id.
async fn connect_with_bundle(
    state: &Arc<ServerState>,
    username: &str,
    bundle: PreKeyBundleData,
) -> (Client, UserId) {
    let (stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        username.into(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut client = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    client
        .send(&ClientMessage::Authenticate {
            username: username.into(),
            protocol_version: PROTOCOL_VERSION,
            app_version: APP_VERSION.to_string(),
            identity_key: Some(bundle.identity_key.clone()),
            prekey_bundle: Some(bundle),
            account: None,
        })
        .await;
    let ServerMessage::Authenticated { user_id, .. } = client
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        unreachable!()
    };
    (client, user_id)
}

/// The Kyber key goes to whoever asks, with one one-time key; the owner is
/// asked for more once, when the pool reaches the low mark.
#[tokio::test]
async fn a_bundle_carries_the_kyber_key_and_a_low_pool_asks_for_more() {
    let state = admin_state();
    let (mut alice, alice_id) =
        connect_with_bundle(&state, "alice", test_bundle(PREKEYS_LOW as u32 + 1)).await;
    let (mut bob, _) = connect_with_bundle(&state, "bob", test_bundle(0)).await;

    bob.send(&ClientMessage::RequestPreKeyBundle {
        target_user_id: alice_id,
    })
    .await;
    let ServerMessage::PreKeyBundle { bundle, .. } = bob
        .expect("PreKeyBundle", |m| {
            matches!(m, ServerMessage::PreKeyBundle { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(bundle.prekeys.len(), 1);
    assert_eq!(
        (
            bundle.kyber_prekey_id,
            bundle.kyber_prekey.len(),
            bundle.kyber_prekey_signature.len()
        ),
        (1, MAX_KEM_KEY_BYTES, 64)
    );
    alice.expect("PreKeysLow", |m| matches!(m, ServerMessage::PreKeysLow { remaining } if *remaining == PREKEYS_LOW as u32)).await;

    // Below the mark: no second ask
    bob.send(&ClientMessage::RequestPreKeyBundle {
        target_user_id: alice_id,
    })
    .await;
    bob.expect("PreKeyBundle", |m| {
        matches!(m, ServerMessage::PreKeyBundle { .. })
    })
    .await;
    alice.send(&ClientMessage::Ping { timestamp: 1 }).await;
    let next = alice
        .expect("Pong or PreKeysLow", |m| {
            matches!(
                m,
                ServerMessage::Pong { .. } | ServerMessage::PreKeysLow { .. }
            )
        })
        .await;
    assert!(
        matches!(next, ServerMessage::Pong { .. }),
        "asked again: {next:?}"
    );
}

/// A Kyber key larger than Kyber1024 is refused at the door like any key.
#[test]
fn an_oversized_kyber_key_is_refused() {
    let b = PreKeyBundleData {
        kyber_prekey: vec![0u8; MAX_KEM_KEY_BYTES + 1],
        ..test_bundle(0)
    };
    assert!(!bundle_is_sane(&b));
    assert!(bundle_is_sane(&test_bundle(3)));
}

/// H1-09: wrong admin tokens are counted per address, not per session, so
/// reconnecting does not buy more guesses; once spent, even the right
/// token is refused for a while.
#[tokio::test]
async fn wrong_admin_tokens_are_counted_per_address() {
    let state = admin_state();
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    for round in 0..4 {
        let mut c = connect(&state, &format!("g{round}"), ip).await;
        for _ in 0..3 {
            c.send(&ClientMessage::AdminLogin {
                token: "wrong-wrong-wrong".into(),
            })
            .await;
            c.expect("AdminError", |m| {
                matches!(m, ServerMessage::AdminError { .. })
            })
            .await;
        }
    }
    let mut c = connect(&state, "last", ip).await;
    c.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let ServerMessage::AdminError { reason } = c
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("too many wrong"), "{reason}");
    // Somebody else's address has its own budget
    let mut other = connect(&state, "other", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 10))).await;
    other
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    other
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
        })
        .await;
}

/// Give a connected session these scopes, as a sign-in would.
fn grant(state: &ServerState, sid: SessionId, scopes: &[&str]) {
    let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
    let mut s = state.sessions.get_mut(&sid).unwrap();
    s.is_admin = crate::accounts::is_star(&scopes);
    s.is_moderator = crate::accounts::holds_power(&scopes);
    s.powers = crate::accounts::Powers::of(&scopes);
}

/// Each privilege does its own thing and no other (1.7).
#[tokio::test]
async fn each_privilege_grants_its_own_step_only() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut kicker = connect(&state, "kicker", lo).await; // user 1
    let mut lister = connect(&state, "lister", lo).await; // user 2
    let mut target = connect(&state, "target", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7))).await; // 3
    let _emotes = connect(&state, "emoter", lo).await; // user 4
    grant(&state, 1, &["voipc:kick"]);
    grant(&state, 2, &["voipc:bans"]);
    grant(&state, 4, &["voipc:emotes"]);
    let admin_reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
        )
    };

    // Kicking is not banning, and not the ban list
    kicker
        .send(&ClientMessage::AdminBan {
            user_id: 3,
            reason: String::new(),
            duration_secs: 60,
            account: false,
        })
        .await;
    assert!(matches!(
        kicker.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    kicker.send(&ClientMessage::AdminListBans).await;
    assert!(matches!(
        kicker.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    kicker.send(&ClientMessage::AdminUnban { id: 1 }).await;
    assert!(matches!(
        kicker.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    // ... and spares whoever holds any privilege, even another one
    kicker
        .send(&ClientMessage::AdminKick {
            user_id: 4,
            reason: String::new(),
        })
        .await;
    let ServerMessage::AdminError { reason } = kicker.expect("refused", admin_reply).await else {
        panic!("refused")
    };
    assert!(reason.contains("only an admin"), "{reason}");
    assert!(state.sessions.contains_key(&4));

    // The ban list is not a kick
    lister
        .send(&ClientMessage::AdminKick {
            user_id: 3,
            reason: String::new(),
        })
        .await;
    assert!(matches!(
        lister.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    lister.send(&ClientMessage::AdminListBans).await;
    assert!(matches!(
        lister.expect("the list", admin_reply).await,
        ServerMessage::AdminBansPaged { .. }
    ));

    // A kick holder kicks a member
    kicker
        .send(&ClientMessage::AdminKick {
            user_id: 3,
            reason: "out".into(),
        })
        .await;
    target
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await;
}

/// W1-36: a name of only what draws nothing (U+2800, the usual blank Discord name) would
/// be a blank row in everyone's channel list.
#[tokio::test]
async fn a_channel_name_that_shows_nothing_is_refused() {
    let state = admin_state();
    // One each: making channels has a budget of its own
    for (who, name) in [("ann", "\u{2800}"), ("bob", "\u{fe0f}\u{34f} \u{2800}")] {
        let mut ann = connect(&state, who, IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
        ann.send(&ClientMessage::CreateChannel {
            name: name.into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: true,
        })
        .await;
        let ServerMessage::ChannelError { reason } = ann
            .expect("refused", |m| {
                matches!(m, ServerMessage::ChannelError { .. })
            })
            .await
        else {
            unreachable!()
        };
        assert!(reason.contains("invalid characters"), "{reason}");
    }
    assert!(!state
        .channels
        .read()
        .await
        .values()
        .any(|c| c.info.name.contains('\u{2800}')));
}

/// The hourly sweep that takes a removal mark past `modlog_days` drops the copy every connect
/// is told before its join (`at_connect`): the next one reads again, not the kept copy.
#[tokio::test]
async fn the_sweep_that_takes_a_mark_drops_the_copy_connects_are_told() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    crate::accounts::raw(
        &relay,
        "INSERT INTO voipc_modlog (at, action, actor_name, target_name, since_ms, before_ms) \
         VALUES (1, 'remove_posts', 'mod', 'someone', 1, 2)",
    )
    .await
    .unwrap();
    let marks_told = || async {
        let (tx, mut rx) = voipc_relay_control::control_queue(Arc::new(tokio::sync::Notify::new()));
        crate::accounts::modlog::send_marks(&state, &tx).await;
        drop(tx);
        let mut n = 0;
        while let Some(data) = rx.recv().await {
            let mut buf = BytesMut::from(&data[..]);
            while let Some(payload) = try_decode_frame(&mut buf).unwrap() {
                if let ServerMessage::PostsHidden { marks } = decode_server_msg(&payload).unwrap() {
                    n += marks.len();
                }
            }
        }
        n
    };
    assert_eq!(marks_told().await, 1);
    assert_eq!(crate::accounts::modlog::sweep(&relay).await.unwrap(), 1);
    assert_eq!(marks_told().await, 0, "not the copy from before the sweep");
}

/// G1's per-viewer sends go out while other tasks change sessions. They read the viewer from
/// the entry the loop holds rather than a second `sessions.get` inside `sessions.iter()`,
/// the re-entry DashMap warns of (not seen to hang here either way).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_anonymous_rooms_news_goes_out_while_sessions_change() {
    use crate::state::test_support::{add_user, make_state};
    let state = Arc::new(make_state());
    let ids: Vec<UserId> = (0..64)
        .map(|i| add_user(&state, &format!("u{i}")).0)
        .collect();
    let info = state
        .create_channel(
            "masks".into(),
            None,
            ProximityMode::Off,
            true,
            false,
            ids[0],
        )
        .await
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writers: Vec<_> = (0..3)
        .map(|_| {
            let (state, ids, stop) = (state.clone(), ids.clone(), stop.clone());
            tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for id in &ids {
                        if let Some(mut s) = state.sessions.get_mut(id) {
                            s.is_muted = !s.is_muted;
                        }
                    }
                    tokio::task::yield_now().await;
                }
            })
        })
        .collect();
    for _ in 0..200 {
        tokio::time::timeout(
            Duration::from_secs(5),
            crate::session::channel_updated(&state, info.clone()),
        )
        .await
        .expect("the update went out: no deadlock");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for w in writers {
        w.await.unwrap();
    }
}

/// G1: outside an anonymous room nobody learns who stands in it, and only its maker (and
/// admins) hear who made it: the creator's join right after `ChannelCreated` told everyone.
#[tokio::test]
async fn an_anonymous_rooms_maker_and_members_stay_unnamed_outside_it() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut owner = connect(&state, "owner", lo).await; // user 1
    let mut other = connect(&state, "other", lo).await; // user 2
    let mut third = connect(&state, "third", lo).await; // user 3
                                                        // One room each: one creation a moment per person
    for (maker, uid, name, anonymous) in [
        (&mut owner, 1, "masks", true),
        (&mut third, 3, "plain", false),
    ] {
        maker
            .send(&ClientMessage::CreateChannel {
                name: name.into(),
                password: None,
                proximity: ProximityMode::Off,
                anonymous,
                text: false,
            })
            .await;
        let created = |m: &ServerMessage| matches!(m, ServerMessage::ChannelCreated { channel } if channel.name == name);
        let ServerMessage::ChannelCreated { channel: mine } = maker
            .expect("its maker", |m| {
                created(m) || matches!(m, ServerMessage::ChannelError { .. })
            })
            .await
        else {
            panic!("{name}: refused")
        };
        assert_eq!(mine.created_by, Some(uid), "{name}: its maker is told");
        let ServerMessage::ChannelCreated { channel: theirs } =
            other.expect("everyone", created).await
        else {
            unreachable!()
        };
        let id = mine.channel_id;
        let ServerMessage::UserJoined { user } = other
            .expect(
                "the maker's join",
                |m| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == id),
            )
            .await
        else {
            unreachable!()
        };
        if anonymous {
            assert_eq!(theirs.created_by, None, "nobody else hears who made it");
            assert_eq!(user.user_id, 0, "nor who went in");
        } else {
            // The control: an ordinary room tells both, as ever
            assert_eq!(theirs.created_by, Some(uid));
            assert_eq!(user.user_id, uid);
        }
    }
}

/// `voipc:channels` changes any channel's options, but showing real names
/// behind a pseudonym is an admin's or the creator's alone.
#[tokio::test]
async fn a_channel_editor_cannot_switch_anonymity_off() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut owner = connect(&state, "owner", lo).await; // user 1
    let mut editor = connect(&state, "editor", lo).await; // user 2
    grant(&state, 2, &["voipc:channels"]);
    owner
        .send(&ClientMessage::CreateChannel {
            name: "masks".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: true,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = owner
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let id = channel.channel_id;
    let set = |options: ChannelOptions| ClientMessage::SetChannelOptions {
        channel_id: id,
        options,
    };
    editor
        .send(&set(ChannelOptions {
            anonymous: Some(false),
            ..Default::default()
        }))
        .await;
    let ServerMessage::ChannelError { reason } = editor
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("anonymity off"), "{reason}");
    assert!(state.channels.read().await[&id].info.anonymous);
    // Another option of someone else's channel is fine
    editor
        .send(&set(ChannelOptions {
            hide_members: Some(true),
            ..Default::default()
        }))
        .await;
    editor
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.hide_members),
        )
        .await;
    // Showing a hidden member list again is the creator's too (W1-26): switched off for a
    // moment, it would hand the list to someone standing outside, with no row in the log
    editor
        .send(&set(ChannelOptions {
            hide_members: Some(false),
            ..Default::default()
        }))
        .await;
    let ServerMessage::ChannelError { reason } = editor
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("member list"), "{reason}");
    assert!(state.channels.read().await[&id].info.hide_members);
    // The creator may
    owner
        .send(&set(ChannelOptions {
            anonymous: Some(false),
            ..Default::default()
        }))
        .await;
    owner
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if !channel.anonymous),
        )
        .await;
    owner
        .send(&set(ChannelOptions {
            hide_members: Some(false),
            ..Default::default()
        }))
        .await;
    owner
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if !channel.hide_members),
        )
        .await;
}

#[tokio::test]
async fn admin_login_ban_and_unban() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let far = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", far).await; // user 2

    // Not an admin: refused
    bob.send(&ClientMessage::AdminKick {
        user_id: 1,
        reason: String::new(),
    })
    .await;
    bob.expect("AdminError", |m| {
        matches!(m, ServerMessage::AdminError { .. })
    })
    .await;

    // Wrong token, then the right one; everyone learns about the login
    alice
        .send(&ClientMessage::AdminLogin {
            token: "nope".into(),
        })
        .await;
    alice
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await;
    alice
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    let is_login = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminStatus {
                user_id: 1,
                is_admin: true
            }
        )
    };
    alice.expect("AdminStatus", is_login).await;
    bob.expect("AdminStatus broadcast", is_login).await;
    assert!(state.is_admin(1));

    // Ban bob: he gets the reason, his stream closes, his IP is blocked,
    // alice gets the updated ban list
    alice
        .send(&ClientMessage::AdminBan {
            user_id: 2,
            reason: "spam".into(),
            duration_secs: 60,
            account: true,
        })
        .await;
    let gone = bob
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await;
    assert!(matches!(gone, ServerMessage::Disconnected { reason } if reason.contains("spam")));
    bob.assert_closed().await;
    assert!(crate::bans::refused_at_accept(&state, far));
    assert!(!crate::bans::refused_at_accept(&state, lo));
    assert_eq!(state.sessions.len(), 1);
    let bans = alice
        .expect("AdminBansPaged", |m| {
            matches!(m, ServerMessage::AdminBansPaged { .. })
        })
        .await;
    let ServerMessage::AdminBansPaged { bans, .. } = bans else {
        unreachable!()
    };
    assert_eq!(bans.len(), 1, "a guest has no account to ban");
    assert!(
        !bans[0].account
            && bans[0].label == "bob"
            && bans[0].reason == "spam"
            && bans[0].by == "admin token",
        "{bans:?}"
    );
    assert!(
        format!("{bans:?}").find("10.0.0.5").is_none(),
        "the list names no address"
    );

    // Unban
    alice
        .send(&ClientMessage::AdminUnban { id: bans[0].id })
        .await;
    let bans = alice
        .expect("AdminBansPaged", |m| {
            matches!(m, ServerMessage::AdminBansPaged { .. })
        })
        .await;
    assert!(matches!(&bans, ServerMessage::AdminBansPaged { bans, .. } if bans.is_empty()));
    assert!(!crate::bans::refused_at_accept(&state, far));
}

/// A ban straight into the relay's list, with a fixed hash per `n`.
fn banned(state: &ServerState, n: u32, label: &str, reason: &str, alias: Option<&str>) -> u64 {
    let id = 1_000_000 + u64::from(n);
    let mut key = [0u8; 32];
    key[..4].copy_from_slice(&n.to_be_bytes());
    state.bans.insert(
        crate::bans::Key::Addr(key),
        crate::bans::Ban {
            id,
            label: label.into(),
            reason: reason.into(),
            by: "server shell".into(),
            created_at: 1_800_000_000,
            expires_at: None,
            addr: None,
            alias: alias.map(Into::into),
        },
    );
    id
}

/// Everyone holding the ban list asks with this, and any answer is a frame that arrived.
async fn bans_page(c: &mut Client, search: &str, offset: u32) -> (String, u32, u32, Vec<BanInfo>) {
    c.send(&ClientMessage::AdminBansPage {
        search: search.into(),
        offset,
    })
    .await;
    let answer = c
        .expect("a page", |m| {
            matches!(
                m,
                ServerMessage::AdminBansPaged { .. } | ServerMessage::AdminError { .. }
            )
        })
        .await;
    let ServerMessage::AdminBansPaged {
        search,
        offset,
        total,
        bans,
    } = answer
    else {
        panic!("refused: {answer:?}")
    };
    (search, offset, total, bans)
}

/// What the old way could not do: past a frame's worth, its answer never came.
#[tokio::test]
async fn a_large_ban_list_arrives_in_pages() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut token = connect(&state, "token", lo).await;
    token
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    token
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { .. })
        })
        .await;
    assert!(state.is_admin(1), "a token admin, with no account");
    for n in 0..5000 {
        banned(&state, n, &format!("person-{n}"), "spam", None);
    }
    assert!(
        encode_server_msg(&ServerMessage::AdminBans {
            bans: crate::bans::list(&state)
        })
        .is_err(),
        "the old way is broken at this size"
    );

    let mut ids = Vec::new();
    let mut pages = 0;
    while ids.len() < 5000 {
        // A release build asks faster than the relay's limit on any one connection, which
        // drops what is over it without a word. A person presses a button.
        tokio::time::sleep(Duration::from_millis(25)).await;
        let (search, offset, total, rows) = bans_page(&mut token, "", ids.len() as u32).await;
        assert_eq!(
            (search.as_str(), offset, total),
            ("", ids.len() as u32, 5000)
        );
        assert!(!rows.is_empty() && rows.len() <= 100, "{}", rows.len());
        ids.extend(rows.iter().map(|b| b.id));
        pages += 1;
    }
    assert_eq!(pages, 50);
    assert!(
        ids.windows(2).all(|w| w[0] > w[1]),
        "bans of one second keep an order, or a page could lose one"
    );
    let (.., total, rows) = bans_page(&mut token, "", 5000).await;
    assert_eq!((total, rows.len()), (5000, 0), "past the end");

    // A far one, in any case
    let (search, _, total, rows) = bans_page(&mut token, "PERSON-4000", 0).await;
    assert_eq!((search.as_str(), total, rows.len()), ("PERSON-4000", 1, 1));
    assert_eq!(rows[0].label, "person-4000");
    let (.., total, rows) = bans_page(&mut token, "nobody", 0).await;
    assert_eq!((total, rows.len()), (0, 0));

    // Listing, and a change, answer with the first page rather than all of it
    token.send(&ClientMessage::AdminListBans).await;
    let first = |m: &ServerMessage| matches!(m, ServerMessage::AdminBansPaged { .. });
    let ServerMessage::AdminBansPaged {
        offset,
        total,
        bans,
        ..
    } = token.expect("the list", first).await
    else {
        unreachable!()
    };
    assert_eq!((offset, total, bans.len()), (0, 5000, 100));
    token
        .send(&ClientMessage::AdminUnban { id: bans[0].id })
        .await;
    let ServerMessage::AdminBansPaged {
        offset,
        total,
        bans: after,
        ..
    } = token.expect("the list", first).await
    else {
        unreachable!()
    };
    assert_eq!((offset, total, after.len()), (0, 4999, 100));
    assert!(after.iter().all(|b| b.id != bans[0].id));
}

/// Long reasons end a page early, in bytes, and lose nothing.
#[tokio::test]
async fn a_page_of_long_reasons_still_fits_a_frame() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut lister = connect(&state, "lister", lo).await;
    grant(&state, 1, &["voipc:bans"]);
    let reason = "x".repeat(4 * 1024);
    for n in 0..30 {
        banned(&state, n, &format!("person-{n}"), &reason, None);
    }
    assert!(
        encode_server_msg(&ServerMessage::AdminBans {
            bans: crate::bans::list(&state)
        })
        .is_err(),
        "thirty of these are over a frame"
    );
    let mut ids = Vec::new();
    let mut pages = 0;
    while ids.len() < 30 {
        let (.., rows) = bans_page(&mut lister, "", ids.len() as u32).await;
        assert!(!rows.is_empty(), "stuck at {}", ids.len());
        assert!(rows.len() <= 11, "44 KiB of 4 KiB rows: {}", rows.len());
        ids.extend(rows.iter().map(|b| b.id));
        pages += 1;
    }
    assert!(pages >= 3, "{pages}");
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 30, "each came, once");

    // One row is sent whatever its size
    state.bans.clear();
    banned(&state, 0, "one", &"x".repeat(50 * 1024), None);
    let (.., total, rows) = bans_page(&mut lister, "", 0).await;
    assert_eq!((total, rows.len()), (1, 1));
}

/// The search goes by the name the row shows: a pseudonym stays one to whoever may not see
/// behind it, who could otherwise find out by searching a name.
#[tokio::test]
async fn a_ban_search_goes_by_the_name_its_reader_sees() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut lister = connect(&state, "lister", lo).await;
    let mut token = connect(&state, "token", lo).await;
    grant(&state, 1, &["voipc:bans"]);
    token
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    token
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { user_id: 2, .. })
        })
        .await;
    banned(&state, 1, "realname", "spam", Some("Guest-1234"));

    let (.., rows) = bans_page(&mut lister, "guest-1234", 0).await;
    assert_eq!(rows.len(), 1, "their own name for them");
    assert_eq!(rows[0].label, "Guest-1234");
    let (.., total, rows) = bans_page(&mut lister, "realname", 0).await;
    assert_eq!((total, rows.len()), (0, 0), "not the one behind it");

    let (.., rows) = bans_page(&mut token, "realname", 0).await;
    assert_eq!(rows.len(), 1, "an admin sees behind it");
    let (.., total, _) = bans_page(&mut token, "guest-1234", 0).await;
    assert_eq!(total, 0, "and the row they see says that name");
}

#[tokio::test]
async fn the_ban_pages_take_the_ban_lists_privilege() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut kicker = connect(&state, "kicker", lo).await;
    let mut lister = connect(&state, "lister", lo).await;
    grant(&state, 1, &["voipc:kick"]);
    grant(&state, 2, &["voipc:bans"]);
    banned(&state, 1, "someone", "spam", None);

    kicker
        .send(&ClientMessage::AdminBansPage {
            search: String::new(),
            offset: 0,
        })
        .await;
    let answer = kicker
        .expect("refused", |m| {
            matches!(
                m,
                ServerMessage::AdminBansPaged { .. } | ServerMessage::AdminError { .. }
            )
        })
        .await;
    assert!(
        matches!(answer, ServerMessage::AdminError { .. }),
        "{answer:?}"
    );
    let (.., rows) = bans_page(&mut lister, "", 0).await;
    assert_eq!(rows.len(), 1);
}

/// It comes back in the answer, so what a modified app sends cannot push that past a frame.
#[tokio::test]
async fn a_search_no_name_could_match_still_gets_an_answer() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut lister = connect(&state, "lister", lo).await;
    grant(&state, 1, &["voipc:bans"]);
    let reason = "x".repeat(4 * 1024);
    for n in 0..30 {
        banned(&state, n, &"ä".repeat(100), &reason, None);
    }
    let (search, .., rows) = bans_page(&mut lister, &"ä".repeat(16 * 1024), 0).await;
    assert_eq!(search.chars().count(), 128, "clipped");
    assert!(rows.is_empty(), "matching what it says it matched");
    let (search, .., rows) = bans_page(&mut lister, &"Ä".repeat(16 * 1024), 0).await;
    assert_eq!(search.chars().count(), 128);
    assert!(rows.is_empty());
    let (.., rows) = bans_page(&mut lister, &"Ä".repeat(50), 0).await;
    assert!(!rows.is_empty(), "case does not count");
}

#[tokio::test]
async fn three_failed_admin_logins_disconnect() {
    let state = admin_state();
    let mut dave = connect(&state, "dave", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    for _ in 0..3 {
        dave.send(&ClientMessage::AdminLogin {
            token: "wrong".into(),
        })
        .await;
        dave.expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await;
    }
    dave.expect("Disconnected", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    dave.assert_closed().await;
    assert!(state.sessions.is_empty());
}

/// A viewer must be told which codec the share it just joined uses: it is
/// the only thing that reaches a late joiner before the first frame, and
/// building the wrong decoder means a black window.
#[tokio::test]
async fn watchers_learn_the_share_codec() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    // Sharing needs a real channel; General never carries media.
    alice
        .send(&ClientMessage::CreateChannel {
            name: "room".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let created = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = created else {
        unreachable!()
    };
    let channel_id = channel.channel_id;
    bob.send(&ClientMessage::JoinChannel {
        channel_id,
        password: None,
    })
    .await;
    bob.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == channel_id),
    )
    .await;

    // Alice shares in a codec that is not the default
    alice
        .send(&ClientMessage::StartScreenShare {
            source: "portal".into(),
            resolution: 720,
            codec: VideoCodec::Vp9,
        })
        .await;
    bob.expect("ScreenShareStarted", |m| {
        matches!(m, ServerMessage::ScreenShareStarted { user_id: 1, .. })
    })
    .await;

    bob.send(&ClientMessage::WatchScreenShare { sharer_user_id: 1 })
        .await;
    let watching = bob
        .expect("WatchingScreenShare", |m| {
            matches!(m, ServerMessage::WatchingScreenShare { .. })
        })
        .await;
    assert!(
        matches!(
            watching,
            ServerMessage::WatchingScreenShare {
                sharer_user_id: 1,
                codec: VideoCodec::Vp9
            }
        ),
        "the viewer was told the wrong codec: {watching:?}"
    );
}

/// A text channel is a subscription: joining one does not move anybody out
/// of the voice channel they stand in, both parties keep receiving its
/// chat, and the channel a message names is what decides who gets it.
#[tokio::test]
async fn text_channel_chat_reaches_members_without_moving_them() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    // A voice room for alice to stand in, and a text channel for both
    alice
        .send(&ClientMessage::CreateChannel {
            name: "room".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel: voice } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    alice
            .expect("UserList for the voice room", |m| {
                matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == voice.channel_id)
            })
            .await;

    bob.send(&ClientMessage::CreateChannel {
        name: "lounge".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: false,
        text: true,
    })
    .await;
    let ServerMessage::ChannelCreated { channel: text } = bob
        .expect(
            "ChannelCreated",
            |m| matches!(m, ServerMessage::ChannelCreated { channel } if channel.text),
        )
        .await
    else {
        unreachable!()
    };
    bob.expect("the text channel", text_joined(text.channel_id))
        .await;
    // Creating a text channel did not move bob out of the lobby
    assert_eq!(state.sessions.get(&2).unwrap().channel_id, 0);

    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: text.channel_id,
            password: None,
        })
        .await;
    alice
        .expect("the text channel", text_joined(text.channel_id))
        .await;
    // ...and joining it did not take alice out of the voice room
    assert_eq!(state.sessions.get(&1).unwrap().channel_id, voice.channel_id);
    assert!(state.is_member(text.channel_id, 1).await);

    // A message naming the text channel reaches its other member
    key_check(&mut alice, text.channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id: text.channel_id,
            ciphertext: vec![1, 2, 3],
        })
        .await;
    let got = bob
        .expect("TextPost", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(matches!(
        got,
        ServerMessage::TextPost { channel_id, user_id: 1, .. }
            if channel_id == text.channel_id
    ));

    // A message naming a channel the sender is not in is refused
    bob.send(&ClientMessage::SendEncryptedChannelMessage {
        channel_id: voice.channel_id,
        ciphertext: vec![4],
    })
    .await;
    let refused = bob
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    assert!(matches!(refused, ServerMessage::ChannelError { reason } if reason.contains("not in")));

    // Leaving is its own message, which only they hear
    alice
        .send(&ClientMessage::LeaveChannel {
            channel_id: text.channel_id,
        })
        .await;
    alice
            .expect("UserLeft for ourselves", |m| {
                matches!(m, ServerMessage::UserLeft { user_id: 1, channel_id: c } if *c == text.channel_id)
            })
            .await;
    assert!(!state.is_member(text.channel_id, 1).await);
    // Still standing where they were
    assert_eq!(state.sessions.get(&1).unwrap().channel_id, voice.channel_id);

    // Leaving a voice channel is still JoinChannel(0), never this
    alice
        .send(&ClientMessage::LeaveChannel {
            channel_id: voice.channel_id,
        })
        .await;
    let refused = alice
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    assert!(
        matches!(refused, ServerMessage::ChannelError { reason } if reason.contains("text channel"))
    );
    assert_eq!(state.sessions.get(&1).unwrap().channel_id, voice.channel_id);
}

/// An announcement channel takes posts only from its managers, and slow
/// mode holds everybody else to one post per interval — both decided by
/// the relay from who posts where and when, without reading a word.
#[tokio::test]
async fn announce_and_slow_mode_hold_back_members_but_not_managers() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    // bob's text channel, so bob is its creator and manages it
    bob.send(&ClientMessage::CreateChannel {
        name: "news".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: false,
        text: true,
    })
    .await;
    let ServerMessage::ChannelCreated { channel } = bob
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let news = channel.channel_id;
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: news,
            password: None,
        })
        .await;
    alice.expect("news", text_joined(news)).await;

    let set =
        |announce: Option<bool>, slow_mode_secs: Option<u32>| ClientMessage::SetChannelOptions {
            channel_id: news,
            options: ChannelOptions {
                announce,
                slow_mode_secs,
                ..Default::default()
            },
        };
    let post = |byte: u8| ClientMessage::SendEncryptedChannelMessage {
        channel_id: news,
        ciphertext: vec![byte],
    };
    let is_post = |byte: u8| move |m: &ServerMessage| matches!(m, ServerMessage::TextPost { ciphertext, .. } if ciphertext == &vec![byte]);
    let is_refusal = |what: &'static str| move |m: &ServerMessage| matches!(m, ServerMessage::ChannelError { reason } if reason.contains(what));

    // Told of each other: a check is no post, so nothing below counts it
    key_check(&mut bob, news).await;
    key_check(&mut alice, news).await;

    // Announcements: alice is refused, the creator gets through
    bob.send(&set(Some(true), None)).await;
    bob.expect(
        "ChannelUpdated",
        |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.announce),
    )
    .await;
    alice.send(&post(1)).await;
    alice
        .expect("announce refusal", is_refusal("only moderators"))
        .await;
    bob.send(&post(2)).await;
    alice.expect("bob's announcement", is_post(2)).await;

    // Slow mode: one post from alice, the next one too soon is refused
    bob.send(&set(Some(false), Some(60))).await;
    bob.expect("ChannelUpdated", |m| {
            matches!(m, ServerMessage::ChannelUpdated { channel } if !channel.announce && channel.slow_mode_secs == 60)
        })
        .await;
    alice.send(&post(3)).await;
    alice.send(&post(4)).await;
    alice
        .expect("slow mode refusal", is_refusal("slow mode"))
        .await;
    // The first post bob gets from alice is 3, so 1 never left the relay
    let got = bob
        .expect("a post", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(
        is_post(3)(&got),
        "a refused announcement was relayed: {got:?}"
    );

    // The creator is not held back, nor is a moderator
    bob.send(&post(5)).await;
    bob.send(&post(6)).await;
    alice.expect("bob's first post", is_post(5)).await;
    alice.expect("bob's second post", is_post(6)).await;
    state.sessions.get_mut(&1).unwrap().powers = crate::accounts::Powers::CHANNELS;
    alice.send(&post(7)).await;
    // ...and the next one is 7, so 4 did not either
    let got = bob
        .expect("a post", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(
        is_post(7)(&got),
        "a post refused by slow mode was relayed: {got:?}"
    );
}

/// Who answers a request for recent chat is the one thing about chat the
/// server is told, and everybody is told it — including the person whose
/// flag it is, whose own member list has to agree with everyone else's.
#[tokio::test]
async fn history_sharing_is_announced_to_everyone() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    alice
        .send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    alice
        .expect("our own UserHistorySharing", |m| {
            matches!(
                m,
                ServerMessage::UserHistorySharing {
                    user_id: 1,
                    enabled: true
                }
            )
        })
        .await;
    bob.expect("UserHistorySharing", |m| {
        matches!(
            m,
            ServerMessage::UserHistorySharing {
                user_id: 1,
                enabled: true
            }
        )
    })
    .await;
    assert!(state.sessions.get(&1).unwrap().shares_history);

    // ...and it rides in the roster, which is what a member list draws
    let roster = state.users_in_channel_for(0, 2).await;
    assert!(roster.iter().any(|u| u.user_id == 1 && u.shares_history));
    assert!(roster.iter().any(|u| u.user_id == 2 && !u.shares_history));

    alice
        .send(&ClientMessage::SetHistorySharing { enabled: false })
        .await;
    bob.expect("UserHistorySharing, off again", |m| {
        matches!(
            m,
            ServerMessage::UserHistorySharing {
                user_id: 1,
                enabled: false
            }
        )
    })
    .await;
    assert!(!state.sessions.get(&1).unwrap().shares_history);
}

/// Creates a text channel owned by `owner` and subscribes `other` to it.
/// Both ends are left drained of the join traffic.
async fn text_channel_with_two(owner: &mut Client, other: &mut Client, name: &str) -> ChannelId {
    owner
        .send(&ClientMessage::CreateChannel {
            name: name.into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: true,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = owner
        .expect(
            "ChannelCreated",
            |m| matches!(m, ServerMessage::ChannelCreated { channel } if channel.text),
        )
        .await
    else {
        unreachable!()
    };
    let channel_id = channel.channel_id;
    owner
        .expect("the text channel", text_joined(channel_id))
        .await;
    other
        .send(&ClientMessage::JoinChannel {
            channel_id,
            password: None,
        })
        .await;
    other
        .expect("the text channel", text_joined(channel_id))
        .await;
    channel_id
}

/// The whole point of the size chain: a blob the relay could not re-wrap
/// into a readable frame is refused at the sender, not delivered to
/// everybody else as a length prefix their decoders reject and their
/// clients hang up over.
#[tokio::test]
async fn an_oversized_message_is_refused_instead_of_dropping_the_channel() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;

    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![0u8; MAX_RELAY_CIPHERTEXT + 1],
        })
        .await;
    let refused = alice
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    assert!(
        matches!(refused, ServerMessage::ChannelError { reason } if reason.contains("too large"))
    );

    // Bob is the one this protects: his connection is still there and
    // still carrying the channel's chat.
    key_check(&mut alice, channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![1, 2, 3],
        })
        .await;
    let got = bob
        .expect("TextPost", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(matches!(
        got,
        ServerMessage::TextPost { channel_id: c, user_id: 1, .. }
            if c == channel_id
    ));
}

/// A name is unique together with its tag, not on its own: two people can
/// both be alice as long as their tags differ. The tag rides on top of the
/// 32 bytes a name may have, and only a real tag does.
#[tokio::test]
async fn a_tag_lets_two_people_share_a_name() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let _first = connect(&state, "alice#0001", lo).await;
    let _second = connect(&state, "alice#0002", lo).await;
    let _longest = connect(&state, &format!("{}#1234", "x".repeat(32)), lo).await;

    assert!(refusal(&state, "ALICE#0001").await.contains("taken"));
    assert!(refusal(&state, &"x".repeat(33)).await.contains("1-32"));
    // Five digits are no tag, so all of it is the name
    assert!(refusal(&state, &format!("{}#12345", "x".repeat(32)))
        .await
        .contains("1-32"));
    assert!(refusal(&state, "#0001").await.contains("1-32"));
}

/// A direct message to somebody who has left used to vanish: the server
/// dropped it, and the sender's client had already shown it as sent. The
/// sender is told now, and only then.
#[tokio::test]
async fn a_direct_message_to_somebody_who_left_is_answered() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let bob = connect(&state, "bob", lo).await; // user 2
    let dm = ClientMessage::SendEncryptedDirectMessage {
        target_user_id: 2,
        ciphertext: vec![1, 2, 3],
        message_type: 2,
    };
    let answer = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::EncryptedDirectChatMessage { .. }
                | ServerMessage::DirectMessageUndelivered { .. }
        )
    };

    // Delivered: the echo comes back, with no "undelivered" ahead of it
    alice.send(&dm).await;
    let got = alice.expect("the echo", answer).await;
    assert!(matches!(
        got,
        ServerMessage::EncryptedDirectChatMessage { to_user_id: 2, .. }
    ));

    drop(bob);
    tokio::time::timeout(HANG, async {
        while state.sessions.contains_key(&2) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("bob's session is cleaned up");

    alice.send(&dm).await;
    let got = alice.expect("the answer", answer).await;
    assert!(matches!(
        got,
        ServerMessage::DirectMessageUndelivered { target_user_id: 2 }
    ));
}

/// An `AcceptInvite` for a channel that never invited you joined nothing,
/// and used to tell the channel's creator you had accepted all the same.
#[tokio::test]
async fn an_acceptance_without_an_invite_reaches_nobody() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;
    let mut bob = connect(&state, "bob", lo).await; // user 2
    alice
        .send(&ClientMessage::CreateChannel {
            name: "Room".into(),
            password: Some("pw".into()),
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let created = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = created else {
        unreachable!()
    };
    let room = channel.channel_id;
    let pong = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::Pong { .. } | ServerMessage::InviteAccepted { .. }
        )
    };

    // Uninvited: bob's handler is done with it once his Pong is back, and
    // anything it sent alice is then queued ahead of hers
    bob.send(&ClientMessage::AcceptInvite { channel_id: room })
        .await;
    bob.send(&ClientMessage::Ping { timestamp: 1 }).await;
    bob.expect("Pong", |m| matches!(m, ServerMessage::Pong { .. }))
        .await;
    alice.send(&ClientMessage::Ping { timestamp: 2 }).await;
    let got = alice.expect("Pong", pong).await;
    assert!(
        matches!(got, ServerMessage::Pong { .. }),
        "fake acceptance: {got:?}"
    );

    // Invited: the acceptance does go through
    alice
        .send(&ClientMessage::SendInvite {
            channel_id: room,
            target_user_id: 2,
        })
        .await;
    bob.expect("InviteReceived", |m| {
        matches!(m, ServerMessage::InviteReceived { .. })
    })
    .await;
    bob.send(&ClientMessage::AcceptInvite { channel_id: room })
        .await;
    let got = alice.expect("InviteAccepted", pong).await;
    assert!(matches!(
        got,
        ServerMessage::InviteAccepted { user_id: 2, .. }
    ));
}

/// `hide_members` and a password both mean "nobody outside learns who is
/// in here", and the roster query has always honoured that. The join and
/// leave broadcasts go to *every* session, because they double as the
/// user-count update — and they used to carry the user id even where the
/// name was blanked. With one `#general` everybody is in, every id has a
/// name, so the ids alone rebuild the withheld roster.
#[tokio::test]
async fn a_join_to_a_hidden_member_channel_names_nobody_to_outsiders() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    alice
        .send(&ClientMessage::CreateChannel {
            name: "back room".into(),
            password: Some("pw".into()),
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };

    // Bob is not in it: he learns that the count went up and no more.
    let joined = bob
            .expect("UserJoined", |m| {
                matches!(m, ServerMessage::UserJoined { user } if user.channel_id == channel.channel_id)
            })
            .await;
    let ServerMessage::UserJoined { user } = joined else {
        unreachable!()
    };
    assert_eq!(user.user_id, 0, "an outsider was told who joined");
    assert_eq!(user.username, "");

    // And the same on the way out.
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: 0,
            password: None,
        })
        .await;
    let left = bob
            .expect("UserLeft", |m| {
                matches!(m, ServerMessage::UserLeft { channel_id, .. } if *channel_id == channel.channel_id)
            })
            .await;
    assert!(matches!(left, ServerMessage::UserLeft { user_id: 0, .. }));

    // A member is told, because that is the roster they are allowed.
    bob.send(&ClientMessage::JoinChannel {
        channel_id: channel.channel_id,
        password: Some("pw".into()),
    })
    .await;
    bob.expect("UserList", |m| {
            matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == channel.channel_id)
        })
        .await;
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: channel.channel_id,
            password: Some("pw".into()),
        })
        .await;
    let joined = bob
            .expect("UserJoined", |m| {
                matches!(m, ServerMessage::UserJoined { user } if user.channel_id == channel.channel_id)
            })
            .await;
    let ServerMessage::UserJoined { user } = joined else {
        unreachable!()
    };
    assert_eq!((user.user_id, user.username.as_str()), (1, "alice"));
}

/// An ordinary channel's joins carry an id and a name to everybody: anyone may ask its list,
/// and every app would. An anonymous room's carry neither (`an_anonymous_rooms_does_not`).
#[tokio::test]
async fn an_ordinary_channel_names_its_members_to_everyone_outside() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    alice
        .send(&ClientMessage::CreateChannel {
            name: "lounge".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let joined = bob
            .expect("UserJoined", |m| {
                matches!(m, ServerMessage::UserJoined { user } if user.channel_id == channel.channel_id)
            })
            .await;
    let ServerMessage::UserJoined { user } = joined else {
        unreachable!()
    };
    assert_eq!(user.user_id, 1, "the count has to be attributable");
    assert_eq!(user.username, "alice");
}

/// A game drives the audio filter in a routed channel — `docs/SDK.md`
/// documents up to 20 updates a second — while the budget it drew on
/// allows two. The surplus was dropped without a word, so the relay went
/// on culling by a filter the game had moved on from.
#[tokio::test]
async fn a_game_can_update_its_audio_filter_as_fast_as_the_sdk_allows() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1, session 1
    alice
        .send(&ClientMessage::CreateChannel {
            name: "ingame".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    alice
        .send(&ClientMessage::SetChannelOptions {
            channel_id: channel.channel_id,
            options: ChannelOptions {
                routed: Some(true),
                ..Default::default()
            },
        })
        .await;
    alice
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel: c } if c.routed),
        )
        .await;

    // One update per player the game moved past, at the documented rate.
    // The last one is the one that has to be in force.
    for speaker in 1..=20u32 {
        alice
            .send(&ClientMessage::SetAudioFilter {
                allow: Some(vec![speaker]),
            })
            .await;
    }
    // Driven by a message that must come back, so the filters ahead of it
    // have all been handled rather than merely sent.
    alice.send(&ClientMessage::Ping { timestamp: 1 }).await;
    alice
        .expect("Pong", |m| {
            matches!(m, ServerMessage::Pong { timestamp: 1 })
        })
        .await;

    let now = tokio::time::Instant::now();
    assert!(
        state.routing.may_hear(channel.channel_id, 1, 1, 20, now),
        "the last filter the game sent was dropped"
    );
    assert!(
        !state.routing.may_hear(channel.channel_id, 1, 1, 19, now),
        "an earlier filter is still in force"
    );
}

/// The budget for relaying keys belongs to the pair, not the sender: an
/// honest client hands a key to every member of every channel it shares
/// with them, which is a wide burst at many people and never a burst at
/// one. A single per-session budget could only be set wide enough for the
/// first or tight enough for the second — and set wide, a flood at one
/// member fills the queue their real keys have to arrive through.
#[tokio::test]
async fn keys_to_many_members_pass_while_a_flood_at_one_is_capped() {
    // A small server on purpose: the per-target burst is sized from how
    // many channels can exist here, and on a 50-channel one it is wider
    // than the per-frame control budget — which would then be the thing
    // this test measured.
    let state = Arc::new(ServerState::new(
        &legacy_config(),
        ServerSettings {
            max_channels: 4,
            ..ServerSettings::default()
        },
        Vec::new(),
        "test-admin-token".into(),
    ));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    let mut carol = connect(&state, "carol", lo).await; // user 3
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;
    carol
        .send(&ClientMessage::JoinChannel {
            channel_id,
            password: None,
        })
        .await;
    carol
        .expect("the text channel", text_joined(channel_id))
        .await;

    // Past one target's budget, aimed at Bob — and deliberately still
    // inside the per-frame control budget, so it is this limiter being
    // measured and not that one.
    let burst = state
        .sessions
        .get(&1)
        .map(|s| s.key_relay_burst as usize)
        .expect("alice has a session");
    let flood = burst + 5;
    for i in 0..flood {
        alice
            .send(&ClientMessage::DistributeSenderKey {
                channel_id,
                target_user_id: 2,
                distribution_message: vec![i as u8],
                message_type: 1,
            })
            .await;
    }
    // Carol's key is sent last and must still arrive: her budget is her
    // own, and the flood at Bob has not touched it.
    alice
        .send(&ClientMessage::DistributeSenderKey {
            channel_id,
            target_user_id: 3,
            distribution_message: vec![0xAA],
            message_type: 1,
        })
        .await;
    let got = carol
        .expect("SenderKeyReceived", |m| {
            matches!(m, ServerMessage::SenderKeyReceived { .. })
        })
        .await;
    assert!(matches!(
        got,
        ServerMessage::SenderKeyReceived { from_user_id: 1, distribution_message, .. }
            if distribution_message == vec![0xAA]
    ));

    // Bob got his burst and no more. Counted against a message that must
    // arrive after them rather than against a timeout.
    key_check(&mut alice, channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![7],
        })
        .await;
    let mut relayed = 0usize;
    loop {
        match bob.next().await {
            Some(ServerMessage::SenderKeyReceived { .. }) => relayed += 1,
            Some(ServerMessage::TextPost { .. }) => break,
            Some(_) => continue,
            None => panic!("connection closed"),
        }
    }
    assert!(
        relayed < flood && relayed <= burst + 2,
        "{relayed} of {flood} keys relayed at one member"
    );
    assert!(relayed > 0, "an honest key to a member must still pass");
}

/// `shares_history` is a flag the server has always stored and announced
/// and never read: a request could be aimed at anybody, and the client on
/// the other end was the only thing deciding whether to answer.
#[tokio::test]
async fn a_history_request_stops_at_a_member_who_does_not_share() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;

    // Bob shares nothing, so the question must not reach him at all.
    alice
        .send(&ClientMessage::RequestChannelHistory {
            channel_id,
            target_user_id: 2,
        })
        .await;
    // Driven by a message that must arrive rather than by a timeout: if
    // the request was forwarded it is already in Bob's queue ahead of it.
    key_check(&mut alice, channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![7],
        })
        .await;
    loop {
        match bob.next().await {
            Some(ServerMessage::ChannelHistoryRequested { .. }) => {
                panic!("the request reached a member who does not share history")
            }
            Some(ServerMessage::TextPost { .. }) => break,
            Some(_) => continue,
            None => panic!("connection closed"),
        }
    }

    // ...and it is the flag doing the work: switch it on and the same
    // request goes through.
    bob.send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    bob.expect("our own UserHistorySharing", |m| {
        matches!(
            m,
            ServerMessage::UserHistorySharing {
                user_id: 2,
                enabled: true
            }
        )
    })
    .await;
    alice
        .send(&ClientMessage::RequestChannelHistory {
            channel_id,
            target_user_id: 2,
        })
        .await;
    let asked = bob
        .expect("ChannelHistoryRequested", |m| {
            matches!(m, ServerMessage::ChannelHistoryRequested { .. })
        })
        .await;
    assert!(matches!(
        asked,
        ServerMessage::ChannelHistoryRequested { channel_id: c, from_user_id: 1 }
            if c == channel_id
    ));
}

#[tokio::test]
async fn bans_expire() {
    let state = admin_state();
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    crate::bans::add(
        &state,
        crate::bans::Target::Addr(ip),
        "x",
        "r",
        "admin token",
        Some(Duration::from_secs(1)),
    )
    .await
    .unwrap();
    assert!(crate::bans::refused_at_accept(&state, ip));
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert!(!crate::bans::refused_at_accept(&state, ip));
    assert!(crate::bans::list(&state).is_empty());
    crate::bans::add(
        &state,
        crate::bans::Target::Addr(ip),
        "x",
        "r",
        "admin token",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        crate::bans::list(&state)[0].expires_in_secs,
        None,
        "permanent"
    );
}

/// A relay without accounts keeps its bans in bans.json, with the plain
/// addresses, and reads them again after a restart. An IPv6 ban covers
/// the /64.
#[tokio::test]
async fn bans_outlive_a_restart_without_accounts() {
    let path = std::env::temp_dir().join(format!(
        "voipc-bans-{}.json",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    let mut first = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    first.bans_file = Some(path.clone());
    let v6: IpAddr = "2001:db8:1:2::77".parse().unwrap();
    crate::bans::add(
        &first,
        crate::bans::Target::Addr(v6),
        "eve#0001",
        "spam",
        "admin token",
        None,
    )
    .await
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let mut second = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    second.bans_file = Some(path.clone());
    crate::bans::load(&second).await.unwrap();
    assert!(
        crate::bans::refused_at_accept(&second, "2001:db8:1:2:ffff::1".parse().unwrap()),
        "the same /64"
    );
    assert!(
        !crate::bans::refused_at_accept(&second, "2001:db8:1:3::77".parse().unwrap()),
        "another /64"
    );
    let id = crate::bans::list(&second)[0].id;
    assert!(crate::bans::remove(&second, id).await.unwrap());
    crate::bans::load(&first).await.unwrap();
    assert!(
        !crate::bans::refused_at_accept(&first, v6),
        "lifted in the file, so for the other reader too"
    );
    let _ = std::fs::remove_file(&path);
}

// ── Accounts ───────────────────────────────────────────────────────

use crate::config::{AccountsMode, RegistrationMode};
use voipc_protocol::messages::{AccountReply, AccountRequest, AuthContinue};

const SECRET: [u8; 32] = [7; 32];
const IDENTITY: [u8; 33] = [5; 33];

/// A SQLite file in the temp dir, removed with its WAL when dropped. A file
/// rather than `:memory:`, as a relay runs: the boot lock's connection
/// leaves the pool for good, and an in-memory database dies with the last
/// connection to it.
struct TempDb(std::path::PathBuf);

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", ".lock"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
        // The copies an import makes beside it (`accounts::import`)
        for run in 1..=8 {
            for suffix in ["", ".part"] {
                for infix in [".before-import-", ".before-resuming-import-"] {
                    let copy = format!("{}{infix}{run}{suffix}", self.0.display());
                    let _ = std::fs::remove_file(copy);
                }
            }
        }
    }
}

/// A relay with accounts on a fresh SQLite database.
async fn relay_state(
    mode: AccountsMode,
    registration: RegistrationMode,
) -> (Arc<ServerState>, TempDb) {
    relay_state_then(mode, registration, |_| {}).await
}

/// `relay_state`, with `then` done to the state before it is shared.
async fn relay_state_then(
    mode: AccountsMode,
    registration: RegistrationMode,
    then: impl FnOnce(&mut ServerState),
) -> (Arc<ServerState>, TempDb) {
    let mut config = ServerConfig::default();
    config.accounts.mode = mode;
    config.accounts.registration = registration;
    // The kept path before the group key (0010 chains and buckets): its tests hold to it
    // whatever the default becomes. `mod kept_group_key` has it on.
    config.group_key = false;
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    then(&mut state);
    (Arc::new(state), db)
}

fn bundle() -> PreKeyBundleData {
    PreKeyBundleData {
        registration_id: 1,
        device_id: 1,
        identity_key: IDENTITY.to_vec(),
        signed_prekey_id: 1,
        signed_prekey: vec![0u8; 33],
        signed_prekey_signature: vec![0u8; 64],
        prekeys: Vec::new(),
        kyber_prekey_id: 1,
        kyber_prekey: vec![0u8; 1569],
        kyber_prekey_signature: vec![0u8; 64],
    }
}

fn keys(identity: &[u8], reset_identity: bool) -> ClientMessage {
    ClientMessage::AuthContinue(AuthContinue::Keys {
        identity_key: identity.to_vec(),
        prekey_bundle: bundle(),
        reset_identity,
    })
}

async fn open_account(state: &Arc<ServerState>, name: &str, start: AccountStart) -> Client {
    let (stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let handler = tokio::spawn(handle_connection(
        server,
        name.into(),
        lo,
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut client = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    client
        .send(&ClientMessage::Authenticate {
            username: name.into(),
            protocol_version: PROTOCOL_VERSION,
            app_version: APP_VERSION.to_string(),
            identity_key: None,
            prekey_bundle: None,
            account: Some(start),
        })
        .await;
    client
}

/// What `pow.js` does, from the relay's challenge JSON.
fn solve(altcha: &str) -> String {
    use sha2::Digest;
    let c: serde_json::Value = serde_json::from_str(altcha).unwrap();
    let (salt, challenge) = (
        c["salt"].as_str().unwrap(),
        c["challenge"].as_str().unwrap(),
    );
    for n in 0..=c["maxnumber"].as_u64().unwrap() {
        if hex::encode(sha2::Sha256::digest(format!("{salt}{n}").as_bytes())) == challenge {
            return serde_json::json!({
                "algorithm": c["algorithm"], "challenge": challenge,
                "number": n, "salt": salt, "signature": c["signature"]
            })
            .to_string();
        }
    }
    panic!("unsolvable challenge");
}

fn reply(m: &ServerMessage) -> Option<&AccountReply> {
    match m {
        ServerMessage::Account(r) => Some(r),
        _ => None,
    }
}

/// What every 1.3 sign-up carries: the reset key (S-006).
fn reset_slot() -> VaultBlob {
    VaultBlob {
        k: "slot.reset".into(),
        v: vec![7; 32],
        version: 0,
    }
}

/// Signs up `name` on an open relay; returns the signed-in connection.
async fn register(state: &Arc<ServerState>, name: &str) -> (Client, AccountInfo) {
    let mut c = open_account(state, name, AccountStart::Register { invite: None }).await;
    let Some(ServerMessage::AuthStep(AuthStep::Salt { pow: Some(pow), .. })) = c.next().await
    else {
        panic!("an open relay hands out a proof of work");
    };
    let vault = vec![
        VaultBlob {
            k: "slot.hkdf".into(),
            v: vec![1, 2, 3],
            version: 0,
        },
        reset_slot(),
    ];
    let altcha = solve(&pow.altcha);
    c.send(&ClientMessage::AuthContinue(AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha,
        ts: pow.ts,
        vault,
    }))
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    let ServerMessage::Authenticated {
        account: Some(info),
        accounts: Some(relay),
        ..
    } = c
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        panic!("an account sign-in says which account and which relay");
    };
    assert_eq!(relay.relay_id, state.accounts.as_ref().unwrap().relay_id);
    (c, info)
}

/// The test accounts' password, as its login key (protocol v22). An account `register`
/// made signs in with it; one made by hand with `SECRET` signs in with that.
fn test_key() -> voipc_crypto::account::LoginKey {
    voipc_crypto::account::LoginKey::from_master(&[0x4b; 32])
}

/// The login key's answer to `challenge`, for `name`, on a test connection.
fn key_sig(state: &Arc<ServerState>, name: &str, challenge: &str) -> ClientMessage {
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    ClientMessage::AuthContinue(AuthContinue::KeySig {
        signature: test_key().sign(&relay_id, name, challenge, &Binding::Tls(TEST_BIND)),
        web: false,
    })
}

/// Signs `name` in with the password: its login key where the relay asks for that, else
/// its secret.
async fn login(state: &Arc<ServerState>, name: &str, identity: &[u8], reset: bool) -> Client {
    let mut c = open_account(state, name, AccountStart::Login).await;
    match c.next().await {
        Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { challenge, .. })) => {
            c.send(&key_sig(state, name, &challenge)).await
        }
        Some(ServerMessage::AuthStep(AuthStep::Salt { pow: None, .. })) => {
            c.send(&ClientMessage::AuthContinue(AuthContinue::Secret {
                auth_secret: SECRET.to_vec(),
            }))
            .await
        }
        other => panic!("{other:?}"),
    }
    c.send(&keys(identity, reset)).await;
    c
}

/// The password again on a signed-in connection of a keyed account (protocol v22): a
/// challenge, the login key's answer, and the second factor where there is one. The next
/// request that wants the password takes it.
async fn step_up(c: &mut Client, state: &Arc<ServerState>, name: &str, totp: Option<String>) {
    let r = step_up_with(c, state, name, &test_key(), totp).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::SteppedUp)),
        "{r:?}"
    );
}

/// `step_up` for an account `register_with` made: its password's login key.
async fn password_again(c: &mut Client, state: &Arc<ServerState>, name: &str) {
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    let key = voipc_crypto::account::LoginKey::from_master(&voipc_crypto::account::stretch(
        "correct horse battery",
        &relay_id,
        name,
    ));
    let r = step_up_with(c, state, name, &key, None).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::SteppedUp)),
        "{r:?}"
    );
}

/// `step_up` with `key`; the relay's answer.
async fn step_up_with(
    c: &mut Client,
    state: &Arc<ServerState>,
    name: &str,
    key: &voipc_crypto::account::LoginKey,
    totp: Option<String>,
) -> ServerMessage {
    c.send(&ClientMessage::Account(AccountRequest::KeyChallenge))
        .await;
    let ServerMessage::Account(AccountReply::KeyChallenge { challenge }) =
        c.expect("a challenge", |m| reply(m).is_some()).await
    else {
        panic!("no challenge")
    };
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    c.send(&ClientMessage::Account(AccountRequest::KeyStepUp {
        signature: key.sign(&relay_id, name, &challenge, &Binding::Tls(TEST_BIND)),
        challenge,
        totp,
        recovery_code: None,
        web: false,
    }))
    .await;
    c.expect("stepped up", |m| reply(m).is_some()).await
}

/// Sends what an app's session asks, and feeds it the relay's answers, until one reaches
/// the page: that answer, what the page hears of it, and what the session did with it.
async fn through(
    c: &mut Client,
    session: &mut voipc_crypto::account_session::AccountSession,
    mut a: voipc_crypto::account_session::Actions,
) -> (
    AccountReply,
    serde_json::Value,
    voipc_crypto::account_session::Actions,
) {
    loop {
        for m in std::mem::take(&mut a.send) {
            c.send(&m).await;
        }
        let ServerMessage::Account(r) = c.expect("an answer", |m| reply(m).is_some()).await else {
            unreachable!()
        };
        a = session.on_reply(&r);
        if let Some((_, page)) = a.emit.iter().find(|(n, _)| *n == "account-reply") {
            let page = page.clone();
            return (r, page, a);
        }
    }
}

/// After `AccountStart::Login`: the password, as the relay asks for it.
async fn password_answer(c: &mut Client, state: &Arc<ServerState>, name: &str) {
    match c.next().await {
        Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { challenge, .. })) => {
            c.send(&key_sig(state, name, &challenge)).await
        }
        Some(ServerMessage::AuthStep(AuthStep::Salt { pow: None, .. })) => {
            c.send(&ClientMessage::AuthContinue(AuthContinue::Secret {
                auth_secret: SECRET.to_vec(),
            }))
            .await
        }
        other => panic!("{other:?}"),
    }
}

/// An account made before 1.12, whose password l4f holds as Argon2 of its secret, with a
/// real identity (the move to the login key is signed by it).
async fn legacy_account(state: &Arc<ServerState>, name: &str) -> voipc_crypto::IdentityKeyPair {
    let relay = state.accounts.as_ref().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    let code = relay
        .accounts
        .invite_create_as_host(&ctx, Some(name), 1)
        .await
        .unwrap();
    let form = l4f_accounts::service::InviteForm {
        code: &code,
        username: name,
        password: &l4f_accounts::util::b64u(&SECRET),
        email: None,
        display_name: None,
    };
    relay.accounts.register_invite(&ctx, form).await.unwrap();
    assert!(relay
        .accounts
        .hostkey(
            relay
                .store()
                .user_by_username(name)
                .await
                .unwrap()
                .unwrap()
                .id
        )
        .await
        .unwrap()
        .is_none());
    voipc_crypto::generate_identity_key_pair()
}

/// W3: the password never leaves the device. An account made before 1.12 signs in with
/// its secret once more, and its app moves it to the login key at once, signed by the
/// identity over this connection; from then on the key is the only password there is.
#[tokio::test]
async fn an_account_moves_to_its_login_key_once_after_a_sign_in_with_its_secret() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    let id = legacy_account(&state, "lex").await;
    let public = id.identity_key().serialize().to_vec();
    let key = test_key().public_key();
    let set = |id: &voipc_crypto::IdentityKeyPair, b: Binding, slot: Option<Vec<u8>>| {
        ClientMessage::Account(AccountRequest::LoginKeySet {
            login_key: key.to_vec(),
            identity_sig: voipc_crypto::account::login_key_proof(
                id,
                &relay_id,
                "lex",
                &key,
                slot.as_deref(),
                &b,
            ),
            pass_slot: slot,
            web: b.web(),
        })
    };
    let refused = |m: ServerMessage| match m {
        ServerMessage::Account(AccountReply::Error { request, reason }) => {
            assert_eq!(request, "LoginKeySet");
            reason
        }
        other => panic!("{other:?}"),
    };

    // The secret, one more time (the relay asks for nothing else of this account)
    let mut c = login(&state, "lex", &public, false).await;
    c.expect("signed in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
    let mut other = login(&state, "lex", &public, false).await;
    other
        .expect("signed in", |m| {
            matches!(
                m,
                ServerMessage::Authenticated {
                    account: Some(_),
                    ..
                }
            )
        })
        .await;
    c = login(&state, "lex", &public, false).await;
    c.expect("signed in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
    // A server between holds no identity, and its own connection
    c.send(&set(
        &voipc_crypto::generate_identity_key_pair(),
        Binding::Tls(TEST_BIND),
        None,
    ))
    .await;
    assert_eq!(
        refused(c.expect("refused", |m| reply(m).is_some()).await),
        crate::accounts::NOT_THIS_CONNECTION
    );
    // The account's own over another connection: what an app passed on by a server in
    // between sends. Named so, the app tells its person (rc.2 device run)
    c.send(&set(&id, Binding::Tls([0x77; 32]), None)).await;
    assert_eq!(
        refused(c.expect("refused", |m| reply(m).is_some()).await),
        voipc_crypto::bind::NOT_THIS_CONNECTION
    );
    // The account's own, over this connection
    c.send(&set(&id, Binding::Tls(TEST_BIND), None)).await;
    let r = c.expect("saved", |m| reply(m).is_some()).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::LoginKeySaved)),
        "{r:?}"
    );
    // Once per sign-in with the secret
    c.send(&set(&id, Binding::Tls(TEST_BIND), None)).await;
    assert!(refused(c.expect("refused", |m| reply(m).is_some()).await).contains("password first"));

    // The secret opens nothing now, and the key does
    let mut old = open_account(&state, "lex", AccountStart::Login).await;
    let Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { .. })) = old.next().await else {
        panic!("the relay still asks for the secret")
    };
    old.send(&ClientMessage::AuthContinue(AuthContinue::Secret {
        auth_secret: SECRET.to_vec(),
    }))
    .await;
    assert!(matches!(
        old.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    let mut keyed = login(&state, "lex", &public, false).await;
    keyed
        .expect("signed in with the key", |m| {
            matches!(
                m,
                ServerMessage::Authenticated {
                    account: Some(_),
                    ..
                }
            )
        })
        .await;
    // A key sign-in moves nothing: it never held the secret
    keyed.send(&set(&id, Binding::Tls(TEST_BIND), None)).await;
    assert!(
        refused(keyed.expect("refused", |m| reply(m).is_some()).await).contains("password first")
    );
    drop(other);
}

/// A direct conversation's new key, put while its writer goes by a pseudonym, tells the other
/// party nothing at that moment: the news would tie the alias writing to them to the account
/// (pseudonym review, 1.7). The key is kept as ever.
#[tokio::test]
async fn a_direct_key_put_under_a_pseudonym_tells_the_other_party_nothing_then() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut a, ai) = register(&state, "amy").await;
    let (mut b, bi) = register(&state, "ben").await;
    let conv = voipc_protocol::conv::dm_conv(&ai.id, &bi.id);
    let put = |epoch: u32| {
        ClientMessage::Account(AccountRequest::EpochPut {
            conv: conv.clone(),
            epoch,
            wraps: vec![
                voipc_protocol::messages::WrapIn {
                    recipient: ai.id,
                    wrapped: vec![1; 64],
                },
                voipc_protocol::messages::WrapIn {
                    recipient: bi.id,
                    wrapped: vec![2; 64],
                },
            ],
        })
    };
    let news = async |b: &mut Client| loop {
        match tokio::time::timeout(Duration::from_millis(300), b.next()).await {
            Ok(Some(ServerMessage::Account(AccountReply::LogNews { .. }))) => return true,
            Ok(Some(_)) => continue,
            _ => return false,
        }
    };
    // The control: as herself, he hears at once
    a.send(&put(1)).await;
    let r = a.expect("stored", |m| reply(m).is_some()).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::EpochStored { .. })),
        "{r:?}"
    );
    assert!(news(&mut b).await);

    // Under a pseudonym in an anonymous channel she is in
    let uid = state
        .sessions
        .get(&*state.account_sessions.get(&ai.id).unwrap())
        .unwrap()
        .user_id;
    {
        let mut channels = state.channels.write().await;
        let lobby = channels.get_mut(&0).unwrap();
        lobby.info.anonymous = true;
        lobby.members.insert(uid);
        lobby.pseudonyms.insert(uid, "Quiet Fox".into());
    }
    assert!(state.names_of(uid).await.1.is_some());
    a.send(&put(2)).await;
    let r = a.expect("stored", |m| reply(m).is_some()).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::EpochStored { .. })),
        "{r:?}"
    );
    assert!(
        !news(&mut b).await,
        "nothing told while she goes by the alias"
    );
}

/// The 1.12 gap: an account that signs in only by a remembered device or a provider never
/// gave its password's secret at a sign-in. A request that proves it the old way (a relay
/// that said `NOT_KEYED`) lets it move, once; a wrong one does not.
#[tokio::test]
async fn a_password_proven_again_moves_an_account_that_signed_in_another_way() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let id = legacy_account(&state, "ivy").await;
    let public = id.identity_key().serialize().to_vec();
    let key = test_key().public_key();
    let set = ClientMessage::Account(AccountRequest::LoginKeySet {
        login_key: key.to_vec(),
        identity_sig: voipc_crypto::account::login_key_proof(
            &id,
            &relay.relay_id,
            "ivy",
            &key,
            None,
            &Binding::Tls(TEST_BIND),
        ),
        pass_slot: None,
        web: false,
    });
    let again = |secret: &[u8]| {
        ClientMessage::Account(AccountRequest::RecoveryKeyNew {
            secret: secret.to_vec(),
            recovery_slot: vec![1; 101],
            reset_key: vec![2; 32],
            totp: None,
            recovery_code: None,
        })
    };
    let answer = |m: ServerMessage| match m {
        ServerMessage::Account(r) => r,
        other => panic!("{other:?}"),
    };
    let mut c = login(&state, "ivy", &public, false).await;
    c.expect("signed in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
    // As after a sign-in by a remembered device or a provider: no secret on this connection
    let account = relay
        .store()
        .user_by_username("ivy")
        .await
        .unwrap()
        .unwrap()
        .id;
    let sid = *state.account_sessions.get(&account.0).unwrap();
    state
        .sessions
        .get_mut(&sid)
        .unwrap()
        .account
        .as_mut()
        .unwrap()
        .by_secret = false;
    let password_first = |r: AccountReply| {
        matches!(r, AccountReply::Error { ref request, ref reason }
            if request == "LoginKeySet" && reason.contains("password first"))
    };

    // The control: nothing proven, no move
    c.send(&set).await;
    assert!(password_first(answer(
        c.expect("refused", |m| reply(m).is_some()).await
    )));
    // A wrong password proves nothing
    c.send(&again(&[9; 32])).await;
    let r = answer(c.expect("refused", |m| reply(m).is_some()).await);
    assert!(
        matches!(&r, AccountReply::Error { request, .. } if request == "RecoveryKeyNew"),
        "{r:?}"
    );
    c.send(&set).await;
    assert!(password_first(answer(
        c.expect("refused", |m| reply(m).is_some()).await
    )));
    assert!(relay.accounts.hostkey(account).await.unwrap().is_none());

    // The right one, and the move right behind it
    c.send(&again(&SECRET)).await;
    c.expect("its answer", |m| reply(m).is_some()).await;
    c.send(&set).await;
    let r = answer(c.expect("saved", |m| reply(m).is_some()).await);
    assert!(matches!(r, AccountReply::LoginKeySaved), "{r:?}");
    assert_eq!(relay.accounts.hostkey(account).await.unwrap(), Some(key));
}

/// W3, end to end with the app's own code: an account whose password l4f holds as Argon2
/// signs in with its secret, its session moves it to the login key at once, and the next
/// sign-in is by the key.
#[tokio::test]
async fn an_apps_first_sign_in_at_22_moves_its_account_to_the_login_key() {
    use voipc_crypto::account::{derive, stretch, LoginKey, Method, SignIn};
    use voipc_crypto::account_session::AccountSession;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, _, signed) = register_with(&state, "moe").await;
    let relay = state.accounts.as_ref().unwrap();
    let id = relay
        .store()
        .user_by_username("moe")
        .await
        .unwrap()
        .unwrap()
        .id;
    // As before 1.12: the password's secret, under Argon2
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    let secret = derive("correct horse battery", &signed.relay_id, "moe").auth_secret;
    relay
        .accounts
        .password_set_as_host(&ctx, id, &l4f_accounts::util::b64u(&secret))
        .await
        .unwrap();
    assert!(relay.accounts.hostkey(id).await.unwrap().is_none());

    let (mut m, first) = SignIn::start(
        "moe",
        Method::Password {
            password: zeroize::Zeroizing::new("correct horse battery".into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    let info = drive(&mut c, &mut m).await.unwrap();
    let signed = m.finish().unwrap();
    assert!(signed.login_key.is_some() && !signed.keyed);
    let (mut session, _) = AccountSession::start(
        signed,
        &info,
        Default::default(),
        false,
        true,
        PROTOCOL_VERSION,
    );
    let a = session.after_connect();
    assert!(a.send.iter().any(|m| matches!(
        m,
        ClientMessage::Account(AccountRequest::LoginKeySet {
            pass_slot: None,
            ..
        })
    )));
    for m in a.send {
        c.send(&m).await;
    }
    c.expect("saved", |m| {
        matches!(m, ServerMessage::Account(AccountReply::LoginKeySaved))
    })
    .await;
    let key = LoginKey::from_master(&stretch("correct horse battery", &relay.relay_id, "moe"));
    assert_eq!(
        relay.accounts.hostkey(id).await.unwrap(),
        Some(key.public_key())
    );
    // The next sign-in is by the key, and opens the same vault
    let again = password_sign_in(&state, "moe", "correct horse battery")
        .await
        .unwrap();
    assert!(again.keyed && again.login_key.is_none());
}

/// W3 and W1-24: the login key's answer is bound to the connection. A browser's says it
/// is one, and an app never makes that shape.
#[tokio::test]
async fn a_login_key_answer_holds_only_on_its_own_connection() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    let (_c, _) = register(&state, "kay").await;
    for (b, holds) in [
        (Binding::Tls([0x77; 32]), false),
        (Binding::Tls(TEST_BIND), true),
        (Binding::Web, true),
    ] {
        let mut c = open_account(&state, "kay", AccountStart::Login).await;
        let Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { challenge, .. })) =
            c.next().await
        else {
            panic!("no key challenge")
        };
        c.send(&ClientMessage::AuthContinue(AuthContinue::KeySig {
            signature: test_key().sign(&relay_id, "kay", &challenge, &b),
            web: b.web(),
        }))
        .await;
        c.send(&keys(&IDENTITY, false)).await;
        let m = c
            .expect("an end", |m| {
                matches!(
                    m,
                    ServerMessage::Authenticated { .. } | ServerMessage::AuthError { .. }
                )
            })
            .await;
        assert_eq!(
            matches!(m, ServerMessage::Authenticated { .. }),
            holds,
            "{b:?}: {m:?}"
        );
    }
    // The 21 shapes are refused at 22: no secret, no unbound sign-up
    let mut c = open_account(&state, "kay", AccountStart::Login).await;
    c.next().await;
    c.send(&ClientMessage::AuthContinue(AuthContinue::Secret {
        auth_secret: SECRET.to_vec(),
    }))
    .await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    let mut c = open_account(&state, "kim", AccountStart::Register { invite: None }).await;
    let Some(ServerMessage::AuthStep(AuthStep::Salt { pow: Some(pow), .. })) = c.next().await
    else {
        panic!("a puzzle")
    };
    c.send(&ClientMessage::AuthContinue(AuthContinue::Register {
        auth_secret: SECRET.to_vec(),
        altcha: solve(&pow.altcha),
        ts: pow.ts,
        vault: vec![reset_slot()],
    }))
    .await;
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("signed up with a secret")
    };
    assert!(reason.contains("unexpected"), "{reason}");
}

#[tokio::test]
async fn an_account_signs_up_and_signs_in_with_its_vault_and_identity() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (alice, info) = register(&state, "alice").await;
    assert_eq!(info.name, "alice");
    assert!(info.scopes.is_empty() && !info.needs_2fa && !info.totp_enabled);
    let session = state.sessions.iter().next().unwrap();
    assert_eq!(session.username, "alice", "an account's name is bare");
    assert!(session.account.is_some());
    drop(session);
    drop(alice);

    // Signing in again: the vault comes back, the identity must match.
    let mut c = login(&state, "Alice", &IDENTITY, false).await;
    let ServerMessage::AuthStep(AuthStep::Vault { blobs }) = c
        .expect("Vault", |m| matches!(m, ServerMessage::AuthStep(_)))
        .await
    else {
        unreachable!()
    };
    assert_eq!(
        (blobs[0].k.as_str(), blobs[0].v.as_slice()),
        ("slot.hkdf", &[1, 2, 3][..])
    );
    c.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;

    let mut other = login(&state, "alice", &[6; 33], false).await;
    let ServerMessage::AuthError { reason } = other
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("identity"), "{reason}");
    let mut reset = login(&state, "alice", &[6; 33], true).await;
    reset
        .expect("Authenticated", |m| {
            matches!(
                m,
                ServerMessage::Authenticated {
                    account: Some(_),
                    ..
                }
            )
        })
        .await;
    assert_eq!(
        state
            .accounts
            .as_ref()
            .unwrap()
            .identity(l4f_accounts::model::AccountId(info.id))
            .await
            .unwrap(),
        Some(vec![6; 33])
    );

    // Another password is another key
    let mut wrong = open_account(&state, "alice", AccountStart::Login).await;
    let Some(ServerMessage::AuthStep(AuthStep::KeyChallenge {
        challenge,
        relay_id,
    })) = wrong.next().await
    else {
        panic!("a keyed account is asked for its key")
    };
    wrong
        .send(&ClientMessage::AuthContinue(AuthContinue::KeySig {
            signature: voipc_crypto::account::LoginKey::from_master(&[8; 32]).sign(
                &relay_id,
                "alice",
                &challenge,
                &Binding::Tls(TEST_BIND),
            ),
            web: false,
        }))
        .await;
    assert!(
        matches!(wrong.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("Wrong"))
    );
}

#[tokio::test]
async fn a_second_sign_in_takes_over_and_the_first_is_told_not_to_return() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut first, _) = register(&state, "bob").await;
    let mut second = login(&state, "bob", &IDENTITY, false).await;
    second
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await;
    let ServerMessage::Disconnected { reason } = first
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("another device"), "{reason}");
    // News about the new session may still be on its way to the old one.
    while first.next().await.is_some() {}
    first.assert_closed().await;
    // The old session's cleanup must not take the name or the account from the new one.
    assert_eq!(state.sessions.len(), 1);
    let sid = *state.username_to_session.get("bob").unwrap();
    assert!(state.sessions.contains_key(&sid));
    assert_eq!(
        state.account_sessions.iter().next().map(|e| *e.value()),
        Some(sid)
    );
}

#[tokio::test]
async fn guests_need_a_tag_and_cannot_take_an_accounts_name() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_carol, _) = register(&state, "carol").await;
    assert!(refusal(&state, "dave").await.contains("#tag"));
    assert!(refusal(&state, "Carol#1234")
        .await
        .contains("belongs to an account"));
    // S-014: a look-alike in another script is no account's name, and
    // would pass for one; a name in another script that looks like no
    // account is anybody's to take
    assert!(refusal(&state, "\u{441}arol#1234")
        .await
        .contains("looks like"));
    assert!(refusal(&state, "c\u{430}rol#1234")
        .await
        .contains("looks like"));
    // W1-30: the move's names, refused alike whether such an account is here or not, so
    // the answer does not say which Discord ids were banned there; sign-up keeps them too
    for name in ["dc-1003#1234", "DC-5#1234", "d\u{441}-5#1234"] {
        let why = refusal(&state, name).await;
        assert!(why.contains("moved from Discord"), "{name}: {why}");
    }
    let mut c = open_account(&state, "dc-77", AccountStart::Register { invite: None }).await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("moved from Discord"))
    );
    connect(&state, "dc-cat#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    connect(&state, "J\u{fc}rgen#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    connect(
        &state,
        "\u{43c}\u{430}\u{448}\u{430}#1234",
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    )
    .await;
    let mut guest = connect(&state, "dave#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    guest
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    let ServerMessage::AdminError { reason } = guest
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(
        reason.contains("account"),
        "a guest cannot claim admin with the token: {reason}"
    );

    let (required, _db_required) =
        relay_state(AccountsMode::Required, RegistrationMode::Invite).await;
    let mut g = open(&required, "erin#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    assert!(matches!(
        g.next().await,
        Some(ServerMessage::AuthStep(AuthStep::AccountRequired {
            registration: Registration::Invite
        }))
    ));
    g.assert_closed().await;
}

#[tokio::test]
async fn invites_are_the_way_in_when_sign_up_is_not_open() {
    use sha2::Digest;
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    let mut c = open_account(&state, "frank", AccountStart::Register { invite: None }).await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("invite"))
    );

    let raw = [3u8; 16];
    let hash: [u8; 32] = sha2::Sha256::digest(raw).into();
    let relay = state.accounts.as_ref().unwrap();
    relay
        .store()
        .insert_invite(&hash, None, Some("frank"), l4f_accounts::util::now() + 3600)
        .await
        .unwrap();
    let code = l4f_accounts::util::b64u(&raw);
    let mut c = open_account(
        &state,
        "frank",
        AccountStart::Register { invite: Some(code) },
    )
    .await;
    assert!(
        matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::Salt { pow: None, .. }))
        ),
        "no proof of work with an invite"
    );
    c.send(&ClientMessage::AuthContinue(AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha: String::new(),
        ts: String::new(),
        vault: vec![reset_slot()],
    }))
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    c.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
}

async fn totp_on(c: &mut Client) -> Vec<u8> {
    c.send(&ClientMessage::Account(AccountRequest::TotpSetup))
        .await;
    let ServerMessage::Account(AccountReply::TotpSetup { secret, sealed, .. }) =
        c.expect("TotpSetup", |m| reply(m).is_some()).await
    else {
        panic!("TotpSetup")
    };
    let secret = l4f_accounts::totp::base32_decode(&secret).unwrap();
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30)
    );
    c.send(&ClientMessage::Account(AccountRequest::TotpEnable {
        sealed,
        code,
    }))
    .await;
    let msg = c.expect("TotpEnabled", |m| reply(m).is_some()).await;
    assert!(
        matches!(msg, ServerMessage::Account(AccountReply::TotpEnabled { ref recovery_codes }) if recovery_codes.len() == 10),
        "{msg:?}"
    );
    secret
}

#[tokio::test]
async fn the_admin_token_makes_the_first_admin_whose_rights_wait_for_codes() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut gina, _) = register(&state, "gina").await;
    gina.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let ServerMessage::Account(AccountReply::Info(info)) =
        gina.expect("Info", |m| reply(m).is_some()).await
    else {
        panic!("the new admin is told what changed")
    };
    assert!(
        info.needs_2fa && info.scopes.is_empty(),
        "admin rights wait for a second factor: {info:?}"
    );
    assert!(!state.can(
        *state.username_to_session.get("gina").unwrap(),
        crate::accounts::Powers::KICK
    ));

    let secret = totp_on(&mut gina).await;
    let ServerMessage::Account(AccountReply::Info(info)) = gina
        .expect("Info", |m| {
            matches!(m, ServerMessage::Account(AccountReply::Info(_)))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(info.scopes, ["*"]);
    gina.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;

    // The token is spent once an admin exists.
    let (mut hank, _) = register(&state, "hank").await;
    hank.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let ServerMessage::AdminError { reason } = hank
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("already"), "{reason}");

    // A new device: password, then a code; a wrong code asks again.
    let mut c = open_account(&state, "gina", AccountStart::Login).await;
    password_answer(&mut c, &state, "gina").await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::NeedTotp))
    ));
    c.send(&ClientMessage::AuthContinue(AuthContinue::Totp {
        code: "000000".into(),
    }))
    .await;
    assert!(
        matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::NeedTotp))
        ),
        "a wrong code asks again"
    );
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    c.send(&ClientMessage::AuthContinue(AuthContinue::Totp { code }))
        .await;
    c.expect("Vault", |m| {
        matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
    })
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    let ServerMessage::Authenticated {
        account: Some(info),
        ..
    } = c
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(info.scopes, ["*"]);
    let sid = *state.username_to_session.get("gina").unwrap();
    assert!(state.is_admin(sid) && state.can(sid, crate::accounts::Powers::KICK));
    // The app shows its admin controls only on AdminStatus: a later
    // sign-in needs it as much as the first.
    let uid = state.sessions.get(&sid).unwrap().user_id;
    c.expect(
        "AdminStatus",
        |m| matches!(m, ServerMessage::AdminStatus { user_id, is_admin: true } if *user_id == uid),
    )
    .await;
}

#[tokio::test]
async fn a_remembered_device_signs_in_alone_and_its_signature_does_not_replay() {
    use ring::signature::KeyPair;
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    let (mut ivy, _) = register(&state, "ivy").await;
    let pkcs8 =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let key = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let device_id = vec![0x42u8; 16];
    let origin = format!("voipc://{}", hex::encode(relay_id));
    let sign = |challenge: &str| {
        let msg = l4f_accounts::verify::devkey::message(
            &origin,
            &device_id,
            &l4f_accounts::challenge::challenge_bytes(challenge),
        );
        key.sign(&msg).as_ref().to_vec()
    };
    let device = voipc_crypto::account::DeviceKey::from_parts(
        device_id.clone().try_into().unwrap(),
        pkcs8.as_ref().to_vec(),
    )
    .unwrap();
    // l4f's signature, and the device key over this connection (22)
    let answer = |challenge: &str, b: Binding| {
        ClientMessage::AuthContinue(AuthContinue::DeviceSigBound {
            signature: sign(challenge),
            bind: device.sign_bound(&relay_id, challenge, &b),
            web: b.web(),
        })
    };
    ivy.send(&ClientMessage::Account(AccountRequest::DeviceChallenge))
        .await;
    let ServerMessage::Account(AccountReply::DeviceChallenge { challenge }) =
        ivy.expect("challenge", |m| reply(m).is_some()).await
    else {
        panic!("a fresh sign-in may remember its device")
    };
    let signature = sign(&challenge);
    ivy.send(&ClientMessage::Account(AccountRequest::DeviceAdd {
        device_id: device_id.clone(),
        public_key: key.public_key().as_ref().to_vec(),
        signature,
    }))
    .await;
    assert!(matches!(
        ivy.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));

    let mut d = open_account(
        &state,
        "ivy",
        AccountStart::DeviceKey {
            device_id: device_id.clone(),
        },
    )
    .await;
    let Some(ServerMessage::AuthStep(AuthStep::DeviceChallenge {
        challenge,
        relay_id: rid,
    })) = d.next().await
    else {
        panic!("a device challenge")
    };
    assert_eq!(rid, relay_id);
    let first = answer(&challenge, Binding::Tls(TEST_BIND));
    d.send(&first).await;
    d.expect("Vault", |m| {
        matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
    })
    .await;
    d.send(&keys(&IDENTITY, false)).await;
    d.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;

    // The same signature on another connection: another challenge, another nonce.
    let mut replay = open_account(
        &state,
        "ivy",
        AccountStart::DeviceKey {
            device_id: device_id.clone(),
        },
    )
    .await;
    replay.next().await;
    replay.send(&first).await;
    assert!(
        matches!(replay.next().await, Some(ServerMessage::AuthError { .. })),
        "a replayed signature is refused"
    );

    // W1-24: what a server between the app and this relay holds. Each with l4f's signature
    // right for this challenge, so only the binding stops it.
    let forwarded = [
        // The app's end of a forwarder's connection has another exporter
        answer("", Binding::Tls([0x77; 32])),
        // The unbound shape, as a 21 relay takes it
        ClientMessage::AuthContinue(AuthContinue::DeviceSig {
            signature: Vec::new(),
        }),
    ];
    for (i, msg) in forwarded.into_iter().enumerate() {
        let mut c = open_account(
            &state,
            "ivy",
            AccountStart::DeviceKey {
                device_id: device_id.clone(),
            },
        )
        .await;
        let Some(ServerMessage::AuthStep(AuthStep::DeviceChallenge { challenge, .. })) =
            c.next().await
        else {
            panic!("a device challenge")
        };
        let msg = match msg {
            ClientMessage::AuthContinue(AuthContinue::DeviceSigBound { .. }) => {
                answer(&challenge, Binding::Tls([0x77; 32]))
            }
            _ => ClientMessage::AuthContinue(AuthContinue::DeviceSig {
                signature: sign(&challenge),
            }),
        };
        c.send(&msg).await;
        let Some(ServerMessage::AuthError { reason }) = c.next().await else {
            panic!("case {i}: a forwarded answer signed in")
        };
        if i == 0 {
            assert_eq!(reason, crate::accounts::NOT_THIS_CONNECTION);
        }
    }

    // H1-14: a remembered device alone cannot replace the identity every
    // contact pinned; that takes the password
    let mut reset = open_account(
        &state,
        "ivy",
        AccountStart::DeviceKey {
            device_id: device_id.clone(),
        },
    )
    .await;
    let Some(ServerMessage::AuthStep(AuthStep::DeviceChallenge { challenge, .. })) =
        reset.next().await
    else {
        panic!("a device challenge")
    };
    reset
        .send(&answer(&challenge, Binding::Tls(TEST_BIND)))
        .await;
    reset
        .expect("Vault", |m| {
            matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
        })
        .await;
    reset.send(&keys(&[7u8; 33], true)).await;
    let Some(ServerMessage::AuthError { reason }) = reset.next().await else {
        panic!("the reset went through")
    };
    assert!(reason.contains("password"), "{reason}");
}

/// A 0.12 app (protocol 11) reads only `AuthError`, and stops
/// reconnecting on its words.
#[tokio::test]
async fn a_pre_1_0_client_is_told_to_update() {
    #[derive(serde::Serialize)]
    enum Old {
        Authenticate {
            username: String,
            protocol_version: u32,
            app_version: String,
            identity_key: Option<Vec<u8>>,
            prekey_bundle: Option<PreKeyBundleData>,
        },
    }
    let state = admin_state();
    let (mut stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        "old".into(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let payload = postcard::to_allocvec(&Old::Authenticate {
        username: "old".into(),
        protocol_version: FIRST_STRUCTURED_REFUSAL - 1,
        app_version: "0.12.0".into(),
        identity_key: None,
        prekey_bundle: None,
    })
    .unwrap();
    stream
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await
        .unwrap();
    stream.write_all(&payload).await.unwrap();
    let mut c = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("an old client hears why")
    };
    // The words a 0.12 client stops reconnecting on (connect.ts)
    assert!(
        reason.contains("version mismatch") && reason.contains("please update your app"),
        "{reason}"
    );
}

/// Protocol match only: another app version on the same protocol is in.
#[tokio::test]
async fn another_app_version_on_the_same_protocol_is_admitted() {
    let state = admin_state();
    let first = ClientMessage::Authenticate {
        username: "newer-patch".into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: "1.0.7".into(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    let mut c = open_raw(&state, &first).await;
    c.expect("Authenticated", |m| {
        matches!(m, ServerMessage::Authenticated { .. })
    })
    .await;
}

/// A 1.x app one protocol behind (12, the first that reads `Refused`)
/// hears that it is the one to update.
#[tokio::test]
async fn a_client_one_protocol_behind_is_told_to_update() {
    let state = admin_state();
    let first = ClientMessage::Authenticate {
        username: "older".into(),
        protocol_version: PROTOCOL_VERSION - 1,
        app_version: "1.2.0".into(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    let mut c = open_raw(&state, &first).await;
    let Some(ServerMessage::Refused {
        code,
        server_protocol,
        text,
        ..
    }) = c.next().await
    else {
        panic!("not refused")
    };
    assert_eq!((code, server_protocol), (REFUSED_VERSION, PROTOCOL_VERSION));
    assert!(
        text.contains("version mismatch") && text.contains("please update your app"),
        "{text}"
    );
}

/// A newer client hears, in a form it can read, that the server is the
/// one behind.
#[tokio::test]
async fn a_newer_client_is_told_the_server_needs_an_update() {
    let state = admin_state();
    let first = ClientMessage::Authenticate {
        username: "future".into(),
        protocol_version: PROTOCOL_VERSION + 1,
        app_version: "1.1.0".into(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    let mut c = open_raw(&state, &first).await;
    let Some(ServerMessage::Refused {
        code,
        server_protocol,
        server_version,
        text,
    }) = c.next().await
    else {
        panic!("not refused")
    };
    assert_eq!(
        (code, server_protocol, server_version.as_str()),
        (REFUSED_VERSION, PROTOCOL_VERSION, APP_VERSION)
    );
    assert!(
        text.contains("version mismatch") && text.contains("the server needs an update"),
        "{text}"
    );
}

/// A guest whose stream holds next to nothing, so that as soon as it stops reading
/// the relay's writer stalls and everything queues up.
async fn slow_reader(state: &Arc<ServerState>, name: &str) -> Client {
    let (stream, server) = tokio::io::duplex(256);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        name.into(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut c = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    c.send(&ClientMessage::Authenticate {
        username: name.into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    })
    .await;
    // The whole first burst, up to the list of the channel everybody starts in
    c.expect("General's list", |m| {
        matches!(m, ServerMessage::UserList { channel_id: 0, .. })
    })
    .await;
    c
}

/// Everybody joining at once, seen by someone whose writer is behind. At 256
/// messages this lost members without a word, measured at 1000 people on a small
/// server, and whoever misses a member never hands them their keys.
#[tokio::test]
async fn a_reader_behind_loses_nobody_in_a_burst_of_joins() {
    let state = admin_state();
    let mut c = slow_reader(&state, "behind").await;
    const JOINS: u32 = 5000;
    for i in 0..JOINS {
        broadcast_user_joined(
            &state,
            UserInfo {
                user_id: 1_000_000 + i,
                username: format!("joiner{i}"),
                // A room's: the lobby's are told only to its watchers since 25
                channel_id: 7,
                is_muted: false,
                is_deafened: false,
                is_screen_sharing: false,
                is_admin: false,
                shares_history: false,
                account: None,
                is_moderator: false,
                badges: Vec::new(),
            },
        )
        .await;
    }
    let mut next = 0;
    while next < JOINS {
        match c.next().await {
            Some(ServerMessage::UserJoined { user }) => {
                assert_eq!(user.user_id, 1_000_000 + next, "in order, none missing");
                next += 1;
            }
            Some(_) => {}
            None => panic!("the connection ended after {next} of {JOINS}"),
        }
    }
}

/// Past what a connection may have waiting, it ends. It is not left behind with a
/// state that is quietly wrong, and it does not hold the relay's memory.
#[tokio::test]
async fn a_client_that_stopped_reading_is_ended_not_left_behind() {
    let state = admin_state();
    let c = slow_reader(&state, "stopped").await;
    assert_eq!(state.sessions.len(), 1);
    let frame = vec![0u8; 60_000];
    for _ in 0..voipc_relay_control::MAX_QUEUED_BYTES / frame.len() + 1 {
        state.broadcast_raw_to_all(&frame).await;
    }
    tokio::time::timeout(Duration::from_secs(10), c.handler)
        .await
        .expect("the connection ends though nothing reads it")
        .unwrap();
    assert_eq!(state.sessions.len(), 0, "and is cleaned up");
}

/// Runs the client's sign-in machine (voipc-crypto) against this relay.
async fn drive(
    c: &mut Client,
    m: &mut voipc_crypto::account::SignIn,
) -> Result<AccountInfo, String> {
    use voipc_crypto::account::Step;
    loop {
        let msg = c.next().await.ok_or("closed")?;
        if let ServerMessage::Authenticated {
            account: Some(info),
            ..
        } = &msg
        {
            return Ok(info.clone());
        }
        for step in m.on_message(&msg)? {
            match step {
                Step::Send(out) => c.send(&out).await,
                Step::Keys => {
                    let ik = m.identity().unwrap().public_key().serialize().to_vec();
                    let b = PreKeyBundleData {
                        identity_key: ik,
                        ..bundle()
                    };
                    c.send(&m.keys(b)).await;
                }
                Step::NeedTotp => return Err("asked for a code".into()),
                Step::Ignore => {}
                _ => return Err("not a sign-in step".into()),
            }
        }
    }
}

/// Runs a reset with the recovery key through the client's machine;
/// `code` answers a second factor.
async fn reset_with(
    state: &Arc<ServerState>,
    name: &str,
    recovery: &str,
    password: &str,
    code: Option<&str>,
) -> Result<(), String> {
    use voipc_crypto::account::{recovery_parse, Method, SignIn, Step};
    let recovery = zeroize::Zeroizing::new(recovery_parse(recovery).ok_or("not a recovery key")?);
    let method = Method::Reset {
        recovery,
        password: zeroize::Zeroizing::new(password.into()),
    };
    let (mut m, first) = SignIn::start(name, method, PROTOCOL_VERSION, APP_VERSION);
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    loop {
        let msg = c.next().await.ok_or("closed")?;
        for step in m.on_message(&msg)? {
            match step {
                Step::Send(out) => c.send(&out).await,
                Step::NeedTotp => c.send(&m.totp(code.ok_or("asked for a code")?)).await,
                Step::ResetDone => return Ok(()),
                _ => {}
            }
        }
    }
}

async fn password_sign_in(
    state: &Arc<ServerState>,
    name: &str,
    password: &str,
) -> Result<voipc_crypto::account::SignedIn, String> {
    use voipc_crypto::account::{Method, SignIn};
    let (mut m, first) = SignIn::start(
        name,
        Method::Password {
            password: zeroize::Zeroizing::new(password.into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    drive(&mut open_raw(state, &first).await, &mut m).await?;
    m.finish()
}

/// 1.0 (A4): a forgotten password, set anew with the recovery key. The
/// relay hands out only what the key opens, checks the identity's
/// signature, and signs every device out.
#[tokio::test]
async fn the_recovery_key_sets_a_new_password_and_signs_every_device_out() {
    use voipc_crypto::account::{DeviceEnrol, DeviceKey, Method, SignIn};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "kim").await;
    let recovery = signed.recovery.clone().unwrap();
    let identity = signed.identity.public_key().serialize().to_vec();
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).unwrap()).await;
    assert!(matches!(
        c.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));

    // Another key opens nothing; the client stops there.
    let other = voipc_crypto::account::recovery_text(&[7u8; 32]);
    let e = reset_with(&state, "kim", &other, "a brand new password", None)
        .await
        .unwrap_err();
    assert!(e.contains("recovery key"), "{e}");
    // The relay hands out no password slot, and refuses another identity's signature.
    let mut raw = open_account(&state, "kim", AccountStart::Reset).await;
    let Some(ServerMessage::AuthStep(AuthStep::ResetChallenge {
        blobs,
        second_factor: false,
        ..
    })) = raw.next().await
    else {
        panic!("a challenge")
    };
    assert!(
        blobs
            .iter()
            .all(|b| b.k == "slot.recovery" || b.k == "item.identity")
            && blobs.len() == 2,
        "{blobs:?}"
    );
    let forged = voipc_crypto::account::reset_proof_bound(
        &voipc_crypto::generate_identity_key_pair(),
        &signed.relay_id,
        "kim",
        b"x",
        &[3; 32],
        &Binding::Tls(TEST_BIND),
    );
    raw.send(&ClientMessage::AuthContinue(AuthContinue::ResetBound {
        signature: forged,
        key_signature: vec![0; 64],
        login_key: vec![3; 32],
        pass_slot: vec![1; 101],
        totp: None,
        recovery_code: None,
        web: false,
    }))
    .await;
    let ServerMessage::AuthError { reason } = raw
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("not this account's"), "{reason}");

    reset_with(&state, "kim", &recovery, "a brand new password", None)
        .await
        .unwrap();
    c.expect("signed out", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    assert!(password_sign_in(&state, "kim", "correct horse battery")
        .await
        .err()
        .unwrap()
        .contains("Wrong"));
    let key = DeviceKey::from_parts(enrol.key.device_id, enrol.key.pkcs8().to_vec()).unwrap();
    let (mut m, first) = SignIn::start(
        "kim",
        Method::Device {
            key,
            relay_id: signed.relay_id,
            dek: signed.vault.dek(),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    assert!(
        drive(&mut open_raw(&state, &first).await, &mut m)
            .await
            .is_err(),
        "the remembered device is forgotten"
    );
    // The new password opens the same vault: the same identity, so nobody's pins break.
    let again = password_sign_in(&state, "kim", "a brand new password")
        .await
        .unwrap();
    assert_eq!(again.identity.public_key().serialize().to_vec(), identity);
}

/// W1-24 and W3: a reset is bound to its connection and carries the new password's login
/// key, never its secret. What a server between holds opens nothing here.
#[tokio::test]
async fn a_reset_holds_only_on_its_own_connection_and_names_its_key() {
    use voipc_crypto::account::{recovery_parse, reset_key_proof, reset_key_proof_bound};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, _, signed) = register_with(&state, "ria").await;
    let recovery = recovery_parse(signed.recovery.as_deref().unwrap()).unwrap();
    let key = [4u8; 32];
    let bound = |challenge: &[u8], b: Binding, signed_key: [u8; 32]| {
        ClientMessage::AuthContinue(AuthContinue::ResetBound {
            signature: Vec::new(),
            key_signature: reset_key_proof_bound(
                &recovery,
                &signed.relay_id,
                "ria",
                challenge,
                &signed_key,
                &b,
            ),
            login_key: key.to_vec(),
            pass_slot: vec![1; 101],
            totp: None,
            recovery_code: None,
            web: b.web(),
        })
    };
    let challenge = |m: Option<ServerMessage>| match m {
        Some(ServerMessage::AuthStep(AuthStep::ResetChallenge { challenge, .. })) => challenge,
        other => panic!("{other:?}"),
    };
    // Another connection's
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&bound(&ch, Binding::Tls([0x77; 32]), key)).await;
    let Some(ServerMessage::AuthError { reason }) = raw.next().await else {
        panic!("a forwarded reset went through")
    };
    assert!(reason.contains("not this account's"), "{reason}");
    // Another key in place of the one signed
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&bound(&ch, Binding::Tls(TEST_BIND), [5; 32]))
        .await;
    assert!(matches!(
        raw.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    // The unbound shape, with a right signature
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&ClientMessage::AuthContinue(AuthContinue::Reset {
        signature: Vec::new(),
        key_signature: reset_key_proof(&recovery, &signed.relay_id, "ria", &ch),
        auth_secret: SECRET.to_vec(),
        pass_slot: vec![1; 101],
        totp: None,
        recovery_code: None,
    }))
    .await;
    let Some(ServerMessage::AuthError { reason }) = raw.next().await else {
        panic!("an unbound reset went through")
    };
    assert!(reason.contains("unexpected"), "{reason}");
    // The control: bound to this connection, with the key it names
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&bound(&ch, Binding::Tls(TEST_BIND), key)).await;
    assert!(matches!(
        raw.next().await,
        Some(ServerMessage::AuthStep(AuthStep::ResetDone))
    ));
    let relay = state.accounts.as_ref().unwrap();
    let id = relay
        .store()
        .user_by_username("ria")
        .await
        .unwrap()
        .unwrap()
        .id;
    assert_eq!(relay.accounts.hostkey(id).await.unwrap(), Some(key));
}

/// S-006: the vault's DEK, which a remembered device keeps, opens the
/// identity, so it can make the old reset proof. An account with a reset
/// key refuses that proof: only the recovery key resets its password.
#[tokio::test]
async fn a_device_that_holds_the_vault_key_cannot_reset_the_password() {
    use voipc_crypto::account::{reset_proof_bound, Vault};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, _, signed) = register_with(&state, "ida").await;
    let mut raw = open_account(&state, "ida", AccountStart::Reset).await;
    let Some(ServerMessage::AuthStep(AuthStep::ResetChallenge {
        relay_id,
        challenge,
        blobs,
        ..
    })) = raw.next().await
    else {
        panic!("a challenge")
    };
    let opened = Vault::from_dek(relay_id, "ida", signed.vault.dek())
        .open_item(&blobs, "item.identity")
        .unwrap()
        .payload;
    assert_eq!(opened, signed.identity.serialize().to_vec());
    raw.send(&ClientMessage::AuthContinue(AuthContinue::ResetBound {
        signature: reset_proof_bound(
            &signed.identity,
            &relay_id,
            "ida",
            &challenge,
            &[3; 32],
            &Binding::Tls(TEST_BIND),
        ),
        key_signature: vec![0; 64],
        login_key: vec![3; 32],
        pass_slot: vec![1; 101],
        totp: None,
        recovery_code: None,
        web: false,
    }))
    .await;
    let ServerMessage::AuthError { reason } = raw
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("not this account's"), "{reason}");
    let recovery = signed.recovery.clone().unwrap();
    reset_with(&state, "ida", &recovery, "a brand new password", None)
        .await
        .unwrap();
}

/// W3, as the browser lane found it: a session that signed in with a remembered device does
/// not know whether the password is a login key. It asks; an account with a key steps up with
/// it, one without proves the old way, and both change their password and recovery key.
#[tokio::test]
async fn a_device_signed_in_session_proves_the_password_either_way() {
    use voipc_crypto::account::{derive, stretch, DeviceEnrol, DeviceKey, Method, SignIn};
    use voipc_crypto::account_session::AccountSession;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    for legacy in [false, true] {
        let name = if legacy { "lea" } else { "kai" };
        let (mut c, _, signed) = register_with(&state, name).await;
        let relay = state.accounts.as_ref().unwrap();
        let id = relay
            .store()
            .user_by_username(name)
            .await
            .unwrap()
            .unwrap()
            .id;
        let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
        c.send(&ask).await;
        let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
            unreachable!()
        };
        c.send(&enrol.on_reply(&r).unwrap()).await;
        c.expect("added", |m| reply(m).is_some()).await;
        drop(c);
        if legacy {
            // As before 1.12: the password's secret under Argon2
            let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
            let secret = derive("correct horse battery", &signed.relay_id, name).auth_secret;
            relay
                .accounts
                .password_set_as_host(&ctx, id, &l4f_accounts::util::b64u(&secret))
                .await
                .unwrap();
            // A set password forgets every device: remember this one again
            let mut c = password_sign_in_open(&state, name).await;
            let (enrol2, ask) = DeviceEnrol::start(signed.relay_id);
            c.send(&ask).await;
            let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await
            else {
                unreachable!()
            };
            c.send(&enrol2.on_reply(&r).unwrap()).await;
            c.expect("added", |m| reply(m).is_some()).await;
            drop(c);
            assert!(relay.accounts.hostkey(id).await.unwrap().is_none());
            enrol_device_signs_in(&state, name, &signed, enrol2.key, legacy).await;
        } else {
            enrol_device_signs_in(&state, name, &signed, enrol.key, legacy).await;
        }
    }

    async fn enrol_device_signs_in(
        state: &Arc<ServerState>,
        name: &str,
        signed: &voipc_crypto::account::SignedIn,
        key: DeviceKey,
        legacy: bool,
    ) {
        let key = DeviceKey::from_parts(key.device_id, key.pkcs8().to_vec()).unwrap();
        let (mut m, first) = SignIn::start(
            name,
            Method::Device {
                key,
                relay_id: signed.relay_id,
                dek: signed.vault.dek(),
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let mut c = open_raw(state, &first).await;
        let info = drive(&mut c, &mut m).await.unwrap();
        let by_device = m.finish().unwrap();
        assert!(
            !by_device.keyed && by_device.login_key.is_none(),
            "it cannot know"
        );
        let (mut session, _) = AccountSession::start(
            by_device,
            &info,
            Default::default(),
            false,
            false,
            PROTOCOL_VERSION,
        );
        let old = stretch("correct horse battery", &signed.relay_id, name);
        let new = stretch("another good password", &signed.relay_id, name);
        let a = session.password_change(&old, &new, None, None);
        let (r, page, _) = through(&mut c, &mut session, a).await;
        assert!(
            matches!(r, AccountReply::PasswordChanged),
            "{name}: {r:?} {page}"
        );
        // The recovery key needs the password again: a step-up is one request
        let (a, _) = session.recovery_key_new(Some(&new), None, None);
        let (r, page, _) = through(&mut c, &mut session, a).await;
        assert!(
            matches!(r, AccountReply::RecoveryKeyChanged),
            "{name}: {r:?} {page}"
        );
        // An account not keyed yet moved behind the request that proved it the old way (the
        // recovery key's): its answer comes next
        if legacy {
            let ServerMessage::Account(r) = c.expect("the move", |m| reply(m).is_some()).await
            else {
                unreachable!()
            };
            assert!(matches!(r, AccountReply::LoginKeySaved), "{name}: {r:?}");
            session.on_reply(&r);
        }
        // The new password signs in by its key, either way
        let again = password_sign_in(state, name, "another good password")
            .await
            .unwrap();
        assert!(again.keyed, "{name}");
        let id = state
            .accounts
            .as_ref()
            .unwrap()
            .store()
            .user_by_username(name)
            .await
            .unwrap()
            .unwrap()
            .id;
        assert!(
            state
                .accounts
                .as_ref()
                .unwrap()
                .accounts
                .hostkey(id)
                .await
                .unwrap()
                .is_some(),
            "{name}: legacy {legacy}"
        );
    }

    /// The password sign-in's connection, kept open.
    async fn password_sign_in_open(state: &Arc<ServerState>, name: &str) -> Client {
        let (mut m, first) = SignIn::start(
            name,
            Method::Password {
                password: zeroize::Zeroizing::new("correct horse battery".into()),
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let mut c = open_raw(state, &first).await;
        drive(&mut c, &mut m).await.unwrap();
        c
    }
}

/// S-006: a new recovery key, with the password, replaces the old one:
/// the old stops working, the new resets. It is how an account made
/// before 1.3 gets its reset key.
#[tokio::test]
async fn a_new_recovery_key_replaces_the_old_one() {
    use voipc_crypto::account::{recovery_text, reset_key, stretch, LoginKey, Vault};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "joe").await;
    let old = signed.recovery.clone().unwrap();
    let fresh = [9u8; 32];
    let vault = Vault::from_dek(signed.relay_id, "joe", signed.vault.dek());
    // The password goes as its login key's step-up (22), never in the request
    let ask = ClientMessage::Account(AccountRequest::RecoveryKeyNew {
        secret: Vec::new(),
        recovery_slot: vault.recovery_slot(&fresh).v,
        reset_key: reset_key(&fresh, &signed.relay_id, "joe").to_vec(),
        totp: None,
        recovery_code: None,
    });
    let key = |password: &str| LoginKey::from_master(&stretch(password, &signed.relay_id, "joe"));
    let refused =
        |m: ServerMessage| matches!(m, ServerMessage::Account(AccountReply::Error { .. }));
    c.send(&ask).await;
    assert!(
        refused(c.expect("refused", |m| reply(m).is_some()).await),
        "not without the password again, though the sign-in is recent"
    );
    assert!(refused(
        step_up_with(&mut c, &state, "joe", &key("not the password"), None).await
    ));
    c.send(&ask).await;
    assert!(refused(c.expect("refused", |m| reply(m).is_some()).await));
    let r = step_up_with(&mut c, &state, "joe", &key("correct horse battery"), None).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::SteppedUp)),
        "{r:?}"
    );
    c.send(&ask).await;
    assert!(matches!(
        c.expect("changed", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::RecoveryKeyChanged)
    ));
    // One step-up is one request
    c.send(&ask).await;
    assert!(refused(c.expect("refused", |m| reply(m).is_some()).await));
    assert!(
        reset_with(&state, "joe", &old, "a brand new password", None)
            .await
            .is_err()
    );
    reset_with(
        &state,
        "joe",
        &recovery_text(&fresh),
        "a brand new password",
        None,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_reset_of_an_account_with_codes_needs_a_code() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "lou").await;
    let secret = totp_on(&mut c).await;
    let recovery = signed.recovery.clone().unwrap();
    assert_eq!(
        reset_with(&state, "lou", &recovery, "a brand new password", None)
            .await
            .unwrap_err(),
        "asked for a code"
    );
    assert!(reset_with(
        &state,
        "lou",
        &recovery,
        "a brand new password",
        Some("000000")
    )
    .await
    .is_err());
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    reset_with(
        &state,
        "lou",
        &recovery,
        "a brand new password",
        Some(&code),
    )
    .await
    .unwrap();
    assert_eq!(
        password_sign_in(&state, "lou", "a brand new password")
            .await
            .err()
            .as_deref(),
        Some("asked for a code"),
        "codes stay on"
    );
    assert!(password_sign_in(&state, "lou", "correct horse battery")
        .await
        .err()
        .unwrap()
        .contains("Wrong"));
}

/// 1.13 (protocol 24): a device remembered again by password drops the key its record
/// named, so the relay holds one key for it, not one per sign-in; the new key signs in, the
/// old does not. Only the account's own key goes: another account's forget removes nothing.
#[tokio::test]
async fn a_device_remembered_again_drops_the_key_it_held() {
    use voipc_crypto::account::{DeviceKey, Method, SignIn};
    use voipc_crypto::account_session::{AccountSession, Remembered};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    drop(register_with(&state, "dot").await);
    /// A password sign-in on this device that remembers it, handing over the record it held.
    async fn remember(state: &Arc<ServerState>, held: Option<&Remembered>) -> Remembered {
        let (mut m, first) = SignIn::start(
            "dot",
            Method::Password {
                password: zeroize::Zeroizing::new("correct horse battery".into()),
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let mut c = open_raw(state, &first).await;
        let info = drive(&mut c, &mut m).await.unwrap();
        let (mut s, _) = AccountSession::start(
            m.finish().unwrap(),
            &info,
            Default::default(),
            false,
            true,
            PROTOCOL_VERSION,
        );
        if let Some(h) = held {
            s.set_held_device(h.device_id.to_vec());
        }
        let (mut a, mut kept, mut forgotten) = (s.after_connect(), None, held.is_none());
        while kept.is_none() || !forgotten {
            for msg in std::mem::take(&mut a.send) {
                c.send(&msg).await;
            }
            let ServerMessage::Account(r) = c.expect("an answer", |m| reply(m).is_some()).await
            else {
                unreachable!()
            };
            assert!(
                !matches!(&r, AccountReply::Error { request, .. } if request.starts_with("Device")),
                "{r:?}"
            );
            forgotten |= matches!(r, AccountReply::DeviceForgotten);
            a = s.on_reply(&r);
            kept = kept.or(a.remember.take());
        }
        kept.unwrap()
    }
    let relay = state.accounts.as_ref().unwrap();
    let id = relay
        .store()
        .user_by_username("dot")
        .await
        .unwrap()
        .unwrap()
        .id;
    let keys = || async {
        let mut ids: Vec<Vec<u8>> = relay
            .accounts
            .devkeys(id)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.ext_id)
            .collect();
        ids.sort();
        ids
    };
    let first = remember(&state, None).await;
    let second = remember(&state, Some(&first)).await;
    assert_eq!(
        keys().await,
        vec![second.device_id.to_vec()],
        "one key, the new one"
    );
    let signs_in = |r: &Remembered| {
        let key = DeviceKey::from_parts(r.device_id, r.device_key.to_vec()).unwrap();
        let (mut m, start) = SignIn::start(
            "dot",
            Method::Device {
                key,
                relay_id: r.relay_id,
                dek: *r.dek,
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let state = state.clone();
        async move {
            drive(&mut open_raw(&state, &start).await, &mut m)
                .await
                .is_ok()
        }
    };
    assert!(signs_in(&second).await, "the new key signs in");
    assert!(!signs_in(&first).await, "the old one is gone");
    // Control: a sign-in that hands over no record leaves the old key, as before 24
    let third = remember(&state, None).await;
    let mut both = vec![second.device_id.to_vec(), third.device_id.to_vec()];
    both.sort();
    assert_eq!(keys().await, both);
    // Another account cannot drop dot's key
    let (mut eve, _, _) = register_with(&state, "eve").await;
    eve.send(&ClientMessage::Account(AccountRequest::DeviceForget {
        device_id: second.device_id.to_vec(),
    }))
    .await;
    let r = eve.expect("refused", |m| reply(m).is_some()).await;
    assert!(
        matches!(&r, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "DeviceForget"),
        "{r:?}"
    );
    assert_eq!(keys().await, both, "nothing of dot's went");
}

#[tokio::test]
async fn a_password_change_keeps_this_connection_and_forgets_the_device_keys() {
    use voipc_crypto::account::stretch;
    use voipc_crypto::account::{DeviceEnrol, DeviceKey, Method, SignIn};
    use voipc_crypto::account_session::AccountSession;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info, signed) = register_with(&state, "max").await;
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).unwrap()).await;
    assert!(matches!(
        c.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));
    let (relay_id, dek) = (signed.relay_id, signed.vault.dek());
    let (mut session, _) = AccountSession::start(
        signed,
        &info,
        Default::default(),
        false,
        true,
        PROTOCOL_VERSION,
    );
    let old = stretch("correct horse battery", &relay_id, "max");
    let new = stretch("another good password", &relay_id, "max");
    // Neither password's secret goes (22): the old key steps up, the new key goes in
    let wrong = session.password_change(&new, &new, None, None);
    assert!(
        matches!(
            &wrong.send[..],
            [ClientMessage::Account(AccountRequest::KeyChallenge)]
        ),
        "{:?}",
        wrong.send
    );
    let (_, page, _) = through(&mut c, &mut session, wrong).await;
    assert_eq!(
        page["Error"]["request"], "PasswordChange",
        "the old password must be right, and the page hears it as its own: {page}"
    );
    let right = session.password_change(&old, &new, None, None);
    let (changed, _, again) = through(&mut c, &mut session, right).await;
    assert!(
        matches!(changed, AccountReply::PasswordChanged),
        "{changed:?}"
    );
    // Every device key went with the old password, this one's too: the
    // session asks to remember this device again.
    assert!(again
        .send
        .iter()
        .any(|m| matches!(m, ClientMessage::Account(AccountRequest::DeviceChallenge))));
    // This connection's token was swapped with l4f's, so it stays.
    crate::accounts::revalidate(&state).await;
    c.send(&ClientMessage::Account(AccountRequest::VaultPut {
        k: "item.still".into(),
        v: b"here".to_vec(),
        expect: 0,
    }))
    .await;
    assert!(matches!(
        c.expect("stored", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultStored { .. })
    ));
    let key = DeviceKey::from_parts(enrol.key.device_id, enrol.key.pkcs8().to_vec()).unwrap();
    let (mut m, first) = SignIn::start(
        "max",
        Method::Device { key, relay_id, dek },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    assert!(
        drive(&mut open_raw(&state, &first).await, &mut m)
            .await
            .is_err(),
        "the old device key is forgotten"
    );
    assert!(password_sign_in(&state, "max", "correct horse battery")
        .await
        .err()
        .unwrap()
        .contains("Wrong"));
    let again = password_sign_in(&state, "max", "another good password")
        .await
        .expect("the new password opens the vault");
    assert_eq!(again.vault.dek(), dek, "the same vault: the DEK stays");
}

/// A password change that l4f refuses after the slot was written puts the
/// old slot back, so the vault still opens with the password that signs in.
#[tokio::test]
async fn a_failed_password_change_puts_the_old_slot_back() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, info, _) = register_with(&state, "ned").await;
    let relay = state.accounts.clone().unwrap();
    let id = l4f_accounts::model::AccountId(info.id);
    let slot = |v: &[VaultBlob]| v.iter().find(|b| b.k == "slot.pass").unwrap().v.clone();
    let before = relay.vault(id).await.unwrap();
    let failed = crate::accounts::replace_pass_slot(&relay, id, &before, &[1u8; 101], || async {
        Err(l4f_accounts::service::Error::Invalid("refused"))
    })
    .await;
    assert_eq!(failed.unwrap_err(), "refused");
    assert_eq!(slot(&relay.vault(id).await.unwrap()), slot(&before));
    password_sign_in(&state, "ned", "correct horse battery")
        .await
        .expect("the old password still opens the vault");
}

async fn open_raw(state: &Arc<ServerState>, first: &ClientMessage) -> Client {
    open_raw_from(state, first, IpAddr::V4(Ipv4Addr::LOCALHOST)).await
}

async fn open_raw_from(state: &Arc<ServerState>, first: &ClientMessage, ip: IpAddr) -> Client {
    let (stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        "raw".into(),
        ip,
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut c = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    c.send(first).await;
    c
}

async fn epoch_put(c: &mut Client, conv: &str, epoch: u32, to: &[[u8; 16]]) -> ServerMessage {
    let wraps = to
        .iter()
        .map(|r| voipc_protocol::messages::WrapIn {
            recipient: *r,
            wrapped: vec![0xAB; 92],
        })
        .collect();
    c.send(&ClientMessage::Account(AccountRequest::EpochPut {
        conv: conv.into(),
        epoch,
        wraps,
    }))
    .await;
    c.expect("an EpochPut answer", |m| {
        matches!(
            m,
            ServerMessage::Account(AccountReply::EpochStored { .. } | AccountReply::Error { .. })
        )
    })
    .await
}

/// H1-03: new epochs per writer and conversation are capped per hour; an
/// epoch already there can still take more wraps.
#[tokio::test]
async fn new_epochs_are_capped_per_hour() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut eve, e) = register(&state, "eve").await;
    let (_bob, b) = register(&state, "bob").await;
    let conv = voipc_protocol::conv::dm_conv(&e.id, &b.id);
    let now = l4f_accounts::util::now();
    for epoch in 0..60 {
        crate::accounts::raw(&relay, &format!(
                "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{conv}', x'{}', {epoch}, x'{}', x'00', {now})",
                hex::encode(e.id), hex::encode(b.id)
            )).await.unwrap();
    }
    let refused = epoch_put(&mut eve, &conv, 1000, &[e.id, b.id]).await;
    assert!(
        matches!(refused, ServerMessage::Account(AccountReply::Error { ref reason, .. }) if reason.contains("Too many new keys")),
        "{refused:?}"
    );
    let known = epoch_put(&mut eve, &conv, 5, &[e.id, b.id]).await;
    assert!(
        matches!(
            known,
            ServerMessage::Account(AccountReply::EpochStored { .. })
        ),
        "{known:?}"
    );
}

/// H1-04: one member minting epochs no longer pushes another writer's key
/// out of what a reader fetches.
#[tokio::test]
async fn one_writer_cannot_crowd_another_out_of_the_wraps() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut alice, a) = register(&state, "alice").await;
    let (mut bob, b) = register(&state, "bob").await;
    let (_eve, e) = register(&state, "eve").await;
    let conv = "c:00112233445566778899aabbccddeeff";
    for id in [a.id, b.id, e.id] {
        crate::accounts::raw(
            &relay,
            &format!(
                "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('{conv}', x'{}', 0)",
                hex::encode(id)
            ),
        )
        .await
        .unwrap();
    }
    let _ = &mut alice;
    crate::accounts::raw(&relay, &format!(
        "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{conv}', x'{}', 1, x'{}', x'00', 1)",
        hex::encode(a.id), hex::encode(b.id)
    )).await.unwrap();
    let later = l4f_accounts::util::now() + 10;
    for epoch in 0..400 {
        crate::accounts::raw(&relay, &format!(
                "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{conv}', x'{}', {epoch}, x'{}', x'00', {later})",
                hex::encode(e.id), hex::encode(b.id)
            )).await.unwrap();
    }
    bob.send(&ClientMessage::Account(AccountRequest::WrapsFetch {
        conv: conv.into(),
    }))
    .await;
    let ServerMessage::Account(AccountReply::Wraps { wraps, .. }) = bob
        .expect("Wraps", |m| {
            matches!(m, ServerMessage::Account(AccountReply::Wraps { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert!(
        wraps.iter().any(|w| w.owner == a.id),
        "alice's key was pushed out"
    );
    assert!(wraps.len() <= 400);
}

/// H1-02: a sign-in waiting for its client holds no permit, so sign-ins
/// that stall (or are made to) cannot lock everybody else out.
#[tokio::test]
async fn stalled_sign_ins_hold_no_permit() {
    use voipc_crypto::account::{Method, SignIn};
    use zeroize::Zeroizing;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let pw = || Zeroizing::new("correct horse battery".to_string());
    let (mut m, first) = SignIn::start(
        "kim",
        Method::Register {
            password: pw(),
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    drive(&mut open_raw(&state, &first).await, &mut m)
        .await
        .unwrap();

    // More stalled sign-ins from this address than it has permits
    let mut stalled = Vec::new();
    for _ in 0..4 + 2 {
        let mut c = open_account(&state, "kim", AccountStart::Login).await;
        assert!(matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { .. }))
        ));
        stalled.push(c);
    }
    let (mut m, first) = SignIn::start(
        "kim",
        Method::Password { password: pw() },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    drive(&mut open_raw(&state, &first).await, &mut m)
        .await
        .expect("signs in beside the stalled ones");
}

#[tokio::test]
async fn the_clients_sign_in_machine_signs_up_remembers_the_device_and_signs_in_both_ways() {
    use voipc_crypto::account::{DeviceEnrol, Method, SignIn};
    use zeroize::Zeroizing;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let pw = || Zeroizing::new("correct horse battery".to_string());

    let (mut m, first) = SignIn::start(
        "jules",
        Method::Register {
            password: pw(),
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    drive(&mut c, &mut m).await.unwrap();
    let signed = m.finish().unwrap();
    assert!(
        signed.recovery.is_some(),
        "a new account gets its recovery key"
    );
    let identity = signed.identity.public_key().serialize().to_vec();

    // Remember this device.
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).expect("a challenge to sign"))
        .await;
    assert!(matches!(
        c.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));
    let dek = signed.vault.dek();

    // A new device: the password opens the same vault and the same identity.
    let (mut m, first) = SignIn::start(
        "jules",
        Method::Password { password: pw() },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c2 = open_raw(&state, &first).await;
    drive(&mut c2, &mut m).await.unwrap();
    assert_eq!(
        m.finish()
            .unwrap()
            .identity
            .public_key()
            .serialize()
            .to_vec(),
        identity
    );

    // The remembered device: no password.
    let key = voipc_crypto::account::DeviceKey::from_parts(
        enrol.key.device_id,
        enrol.key.pkcs8().to_vec(),
    )
    .unwrap();
    let (mut m, first) = SignIn::start(
        "jules",
        Method::Device {
            key,
            relay_id: signed.relay_id,
            dek,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c3 = open_raw(&state, &first).await;
    drive(&mut c3, &mut m).await.unwrap();
    assert_eq!(
        m.finish()
            .unwrap()
            .identity
            .public_key()
            .serialize()
            .to_vec(),
        identity
    );

    // A wrong password does not open the vault the relay would never hand out anyway.
    let (mut m, first) = SignIn::start(
        "jules",
        Method::Password {
            password: Zeroizing::new("wrong wrong wrong".into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c4 = open_raw(&state, &first).await;
    assert!(drive(&mut c4, &mut m).await.unwrap_err().contains("Wrong"));
}

/// Pins past the sign-in frame: their own namespace, their own bound, and neither fills up
/// the other, though l4f adds up all of an account's blobs.
#[tokio::test]
async fn a_pin_page_lies_outside_the_sign_in_frame_and_has_its_own_bound() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info) = register(&state, "kim").await;
    let relay = state.accounts.clone().unwrap();
    let id = l4f_accounts::model::AccountId(info.id);
    // A client's own pace is a page or two at a time, and each has a test of its own
    for mut s in state.sessions.iter_mut() {
        s.account_rate = voipc_relay_rate::RateLimiter::new(1e9, 1e9);
        s.global_rate = voipc_relay_rate::RateLimiter::new(1e9, 1e9);
    }
    let put = async |c: &mut Client, k: &str, v: Vec<u8>, expect: i64| {
        c.send(&ClientMessage::Account(AccountRequest::VaultPut {
            k: k.into(),
            v,
            expect,
        }))
        .await;
        reply(&c.expect("an answer", |m| reply(m).is_some()).await)
            .unwrap()
            .clone()
    };
    let full = vec![7u8; 48 * 1024];
    for n in 0..56 {
        let out = put(&mut c, &format!("pins.{n}"), full.clone(), 0).await;
        assert!(
            matches!(out, AccountReply::VaultStored { version: 1, .. }),
            "{n}: {out:?}"
        );
    }
    // 2.7 MB of them, and the vault is written as before, to its own 56 KiB
    let out = put(&mut c, "item.big", vec![1; 48 * 1024], 0).await;
    assert!(matches!(out, AccountReply::VaultStored { .. }), "{out:?}");
    let out = put(&mut c, "item.more", vec![1; 9 * 1024], 0).await;
    assert!(
        matches!(&out, AccountReply::Error { reason, .. } if reason.contains("full")),
        "{out:?}"
    );
    // And a page is rewritten on top of a full vault
    let out = put(&mut c, "pins.3", full.clone(), 1).await;
    assert!(
        matches!(out, AccountReply::VaultStored { version: 2, .. }),
        "{out:?}"
    );
    // No page by any other name
    for k in ["pins.56", "pins.01", "pins.x", "pins.", "pins.65536"] {
        let out = put(&mut c, k, vec![1], 0).await;
        assert!(matches!(out, AccountReply::Error { .. }), "{k}: {out:?}");
    }
    // A stale write gets what is there
    let out = put(&mut c, "pins.3", vec![1], 1).await;
    let AccountReply::VaultConflict { blob: Some(b), .. } = out else {
        panic!("{out:?}");
    };
    assert_eq!(b.version, 2);

    // Read one at a time, and never in what a sign-in sends
    c.send(&ClientMessage::Account(AccountRequest::VaultPage {
        k: "pins.3".into(),
    }))
    .await;
    let ServerMessage::Account(AccountReply::VaultPageFound { k, blob: Some(b) }) =
        c.expect("a page", |m| reply(m).is_some()).await
    else {
        panic!("a page")
    };
    assert_eq!((k.as_str(), b.v.len(), b.version), ("pins.3", 48 * 1024, 2));
    let vault = relay.vault(id).await.unwrap();
    assert!(
        vault.iter().all(|b| !b.k.starts_with("pins.")),
        "a page in the sign-in frame"
    );
    assert_eq!(
        relay
            .store()
            .blob_count(id, crate::accounts::PINS_NS)
            .await
            .unwrap(),
        56
    );

    c.send(&ClientMessage::Account(AccountRequest::VaultPage {
        k: "pins.99".into(),
    }))
    .await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { request, .. }) if request == "VaultPage"
    ));
}

/// A page nobody wrote is none, not an error: a device new to the account sees the difference
/// from what its index says.
#[tokio::test]
async fn a_pin_page_nobody_wrote_is_none_and_another_accounts_is_not_read() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut a, _) = register(&state, "kim").await;
    let (mut b, _) = register(&state, "lou").await;
    a.send(&ClientMessage::Account(AccountRequest::VaultPut {
        k: "pins.0".into(),
        v: b"kims".to_vec(),
        expect: 0,
    }))
    .await;
    a.expect("stored", |m| reply(m).is_some()).await;
    b.send(&ClientMessage::Account(AccountRequest::VaultPage {
        k: "pins.0".into(),
    }))
    .await;
    assert!(matches!(
        b.expect("none", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultPageFound { blob: None, .. })
    ));
}

#[tokio::test]
async fn vault_items_are_written_compare_and_set() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _) = register(&state, "kim").await;
    let put = |k: &str, v: &[u8], expect: i64| {
        ClientMessage::Account(AccountRequest::VaultPut {
            k: k.into(),
            v: v.to_vec(),
            expect,
        })
    };
    c.send(&put("item.pins", b"one", 0)).await;
    let ServerMessage::Account(AccountReply::VaultStored { version, .. }) =
        c.expect("stored", |m| reply(m).is_some()).await
    else {
        panic!("a new item is stored")
    };
    assert_eq!(version, 1);
    // A second writer that did not see version 1 gets it back to merge with.
    c.send(&put("item.pins", b"two", 0)).await;
    let ServerMessage::Account(AccountReply::VaultConflict { blob: Some(b), .. }) =
        c.expect("conflict", |m| reply(m).is_some()).await
    else {
        panic!("a stale write is refused with what is there")
    };
    assert_eq!((b.v.as_slice(), b.version), (&b"one"[..], 1));
    c.send(&put("item.pins", b"two", 1)).await;
    assert!(matches!(
        c.expect("stored", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultStored { version: 2, .. })
    ));
    c.send(&put("Bad Name!", b"x", 0)).await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    // One item, and the whole vault, stay under the frame a sign-in sends them in.
    c.send(&put("item.big", &vec![0u8; 49 * 1024], 0)).await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    c.send(&put("item.a", &vec![0u8; 40 * 1024], 0)).await;
    assert!(matches!(
        c.expect("stored", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultStored { .. })
    ));
    c.send(&put("item.b", &vec![0u8; 20 * 1024], 0)).await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    // And it still fits the frame at sign-in.
    drop(c);
    let mut again = login(&state, "kim", &IDENTITY, false).await;
    let ServerMessage::AuthStep(AuthStep::Vault { blobs }) = again
        .expect("Vault", |m| matches!(m, ServerMessage::AuthStep(_)))
        .await
    else {
        unreachable!()
    };
    assert!(blobs.iter().any(|b| b.k == "item.a"));
    // A guest has no vault.
    let mut g = connect(&state, "lee#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    g.send(&put("item.pins", b"x", 0)).await;
    assert!(matches!(
        g.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
}

/// Registers `name` with a real identity (so its log key can be endorsed).
async fn register_with(
    state: &Arc<ServerState>,
    name: &str,
) -> (Client, AccountInfo, voipc_crypto::account::SignedIn) {
    use voipc_crypto::account::{Method, SignIn};
    use zeroize::Zeroizing;
    let (mut m, first) = SignIn::start(
        name,
        Method::Register {
            password: Zeroizing::new("correct horse battery".into()),
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    let info = drive(&mut c, &mut m).await.unwrap();
    (c, info, m.finish().unwrap())
}

/// RV r-attackers:2721: an account's kept key (`item.kept`) is taken only as its identity
/// endorsed it, and goes to whoever asks for its log key, right before it: a sharer holds it by
/// the time it seals a newcomer's row of a gk chain's start.
#[tokio::test]
async fn a_kept_key_goes_right_before_the_log_keys_and_only_as_its_identity_endorsed_it() {
    use voipc_crypto::log::{kem_endorsed, KeptKeys, LogKey};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, _, alice_id) = register_with(&state, "alice").await;
    let (mut bob, b, bob_id) = register_with(&state, "bob").await;
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    let lk = LogKey::generate();
    bob.send(&ask(AccountRequest::LogKeyPublish {
        logkey: lk.public(),
        sig: lk.endorse(&bob_id.identity),
    }))
    .await;
    bob.expect("stored", |m| reply(m).is_some()).await;
    let kept = KeptKeys::generate();
    for (sig, ok) in [
        (kept.endorse(&alice_id.identity, &b.id), false),
        (kept.endorse(&bob_id.identity, &[9; 16]), false),
        (kept.endorse(&bob_id.identity, &b.id), true),
    ] {
        bob.send(&ask(AccountRequest::KeptKemPublish {
            kem: kept.kem_public(),
            sig,
        }))
        .await;
        let got = bob.expect("kept", |m| reply(m).is_some()).await;
        assert_eq!(
            matches!(got, ServerMessage::Account(AccountReply::KeptKemStored)),
            ok,
            "{got:?}"
        );
    }
    alice
        .send(&ask(AccountRequest::LogKeys {
            accounts: vec![b.id],
        }))
        .await;
    let ServerMessage::Account(AccountReply::KeptKems { keys }) =
        alice.expect("kems", |m| reply(m).is_some()).await
    else {
        panic!("not the kept keys first")
    };
    assert_eq!((keys.len(), keys[0].account), (1, b.id));
    let ServerMessage::Account(AccountReply::LogKeysFound { keys: found }) =
        alice.expect("keys", |m| reply(m).is_some()).await
    else {
        panic!("then the log keys")
    };
    assert!(kem_endorsed(
        &found[0].identity,
        &b.id,
        &keys[0].kem,
        &keys[0].sig
    ));
    assert_eq!(keys[0].kem, kept.kem_public());
}

/// RV g4 review (accounts.rs:3057): kept keys that could not be read fail the whole `LogKeys`,
/// which the app asks again. Answered with the log keys alone, a sharer asks once more, seals
/// a blank, and the newcomer's wait ends for good with no row.
#[tokio::test]
async fn kept_keys_that_cannot_be_read_fail_the_log_keys_answer() {
    use voipc_crypto::log::LogKey;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, _, _) = register_with(&state, "alice").await;
    let (mut bob, b, bob_id) = register_with(&state, "bob").await;
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    let lk = LogKey::generate();
    bob.send(&ask(AccountRequest::LogKeyPublish {
        logkey: lk.public(),
        sig: lk.endorse(&bob_id.identity),
    }))
    .await;
    bob.expect("stored", |m| reply(m).is_some()).await;
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        "DROP TABLE voipc_log_kems",
    )
    .await
    .unwrap();
    alice
        .send(&ask(AccountRequest::LogKeys {
            accounts: vec![b.id],
        }))
        .await;
    let got = alice.expect("an answer", |m| reply(m).is_some()).await;
    assert!(
        matches!(
            &got,
            ServerMessage::Account(AccountReply::Error { request, reason })
                if request == "LogKeys" && reason.contains("slow down")
        ),
        "{got:?}"
    );
}

#[tokio::test]
async fn a_dm_kept_for_somebody_offline_reaches_them_sealed_end_to_end() {
    use voipc_crypto::log::{
        dm_conv, endorsed, epoch_key, open_entry, seal_entry, unwrap, wrap, LogKey,
    };
    use voipc_protocol::messages::WrapIn;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, alice_id) = register_with(&state, "alice").await;
    let (mut bob, b, bob_id) = register_with(&state, "bob").await;
    let (alice_lk, bob_lk) = (LogKey::generate(), LogKey::generate());
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    for (c, lk, id) in [
        (&mut alice, &alice_lk, &alice_id),
        (&mut bob, &bob_lk, &bob_id),
    ] {
        c.send(&ask(AccountRequest::LogKeyPublish {
            logkey: lk.public(),
            sig: lk.endorse(&id.identity),
        }))
        .await;
        assert!(matches!(
            c.expect("stored", |m| reply(m).is_some()).await,
            ServerMessage::Account(AccountReply::LogKeyStored)
        ));
    }
    // Alice looks bob's log key up and checks it is his identity's.
    alice
        .send(&ask(AccountRequest::LogKeys {
            accounts: vec![b.id],
        }))
        .await;
    let ServerMessage::Account(AccountReply::LogKeysFound { keys }) =
        alice.expect("keys", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert_eq!(keys.len(), 1);
    assert!(
        endorsed(&keys[0].identity, &keys[0].logkey, &keys[0].sig),
        "bob's log key is endorsed by bob's identity"
    );
    let conv = dm_conv(&a.id, &b.id);
    let k = epoch_key();
    let wraps = vec![
        WrapIn {
            recipient: a.id,
            wrapped: wrap(&alice_lk.public(), &k, &conv, &a.id, 1, &a.id).unwrap(),
        },
        WrapIn {
            recipient: b.id,
            wrapped: wrap(&keys[0].logkey, &k, &conv, &a.id, 1, &b.id).unwrap(),
        },
    ];
    alice
        .send(&ask(AccountRequest::EpochPut {
            conv: conv.clone(),
            epoch: 1,
            wraps,
        }))
        .await;
    assert!(matches!(
        alice.expect("epoch", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::EpochStored { epoch: 1, .. })
    ));
    let env = voipc_crypto::envelope::envelope("m1", "while you were away", None);
    let ct = seal_entry(&k, &conv, &a.id, 1, &alice_lk, &env, 1_700_000_000_000);
    alice
        .send(&ask(AccountRequest::LogAppend {
            conv: conv.clone(),
            epoch: 1,
            ct,
            ttl_secs: None,
        }))
        .await;
    let ServerMessage::Account(AccountReply::LogAppended { seq, .. }) =
        alice.expect("appended", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    // A message whose timer is zero is never handed out.
    let gone = seal_entry(
        &k,
        &conv,
        &a.id,
        1,
        &alice_lk,
        &voipc_crypto::envelope::envelope("m0", "gone", Some(1)),
        1,
    );
    alice
        .send(&ask(AccountRequest::LogAppend {
            conv: conv.clone(),
            epoch: 1,
            ct: gone,
            ttl_secs: Some(0),
        }))
        .await;
    alice.expect("appended", |m| reply(m).is_some()).await;

    // Bob, later: the index names the conversation, the wrap and the entry open.
    bob.send(&ask(AccountRequest::LogIndex)).await;
    // (Past the news of alice's key for him, pushed when she filed it.)
    let ServerMessage::Account(AccountReply::LogConvs { convs }) = bob
        .expect("index", |m| {
            matches!(m, ServerMessage::Account(AccountReply::LogConvs { .. }))
        })
        .await
    else {
        panic!()
    };
    assert!(
        convs.iter().any(|(c, last)| *c == conv && *last >= seq),
        "{convs:?}"
    );
    bob.send(&ask(AccountRequest::WrapsFetch { conv: conv.clone() }))
        .await;
    let ServerMessage::Account(AccountReply::Wraps { wraps, .. }) =
        bob.expect("wraps", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert_eq!(wraps.len(), 1, "only the wrap for bob");
    let key = unwrap(
        &bob_lk,
        &wraps[0].wrapped,
        &conv,
        &wraps[0].owner,
        wraps[0].epoch,
        &b.id,
    )
    .unwrap();
    bob.send(&ask(AccountRequest::LogFetch {
        conv: conv.clone(),
        after: 0,
    }))
    .await;
    let ServerMessage::Account(AccountReply::LogPage { entries, more, .. }) =
        bob.expect("page", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert!(!more);
    assert_eq!(entries.len(), 1, "the zero-timer entry is not handed out");
    let (envelope, _) = open_entry(
        &key,
        &conv,
        &entries[0].sender,
        entries[0].epoch,
        &alice_lk.public(),
        &entries[0].ct,
    )
    .unwrap();
    assert_eq!(
        voipc_crypto::envelope::open_envelope(&envelope).text,
        "while you were away"
    );

    // Nobody else reads it, and wraps go to members only.
    let (mut carol, c, _) = register_with(&state, "carol").await;
    carol
        .send(&ask(AccountRequest::LogFetch {
            conv: conv.clone(),
            after: 0,
        }))
        .await;
    assert!(matches!(
        carol.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    let outsider = vec![WrapIn {
        recipient: c.id,
        wrapped: vec![0; 93],
    }];
    alice
        .send(&ask(AccountRequest::EpochPut {
            conv: conv.clone(),
            epoch: 2,
            wraps: outsider,
        }))
        .await;
    assert!(matches!(
        alice.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    let mut guest = connect(&state, "dan#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    guest
        .send(&ask(AccountRequest::LogFetch { conv, after: 0 }))
        .await;
    assert!(matches!(
        guest.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
}

#[tokio::test]
async fn a_relay_that_keeps_no_messages_refuses_them() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    // `cloud = false`, after the fact: the flag the operator sets.
    let mut relay = std::sync::Arc::try_unwrap(state)
        .ok()
        .expect("one owner")
        .accounts
        .take()
        .unwrap();
    std::sync::Arc::get_mut(&mut relay).unwrap().cloud = false;
    let mut s = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "t".into(),
    );
    s.accounts = Some(relay);
    let state = Arc::new(s);
    let (mut a, info) = register(&state, "erin").await;
    let conv = voipc_protocol::conv::dm_conv(&info.id, &[0xff; 16]);
    a.send(&ClientMessage::Account(AccountRequest::LogAppend {
        conv,
        epoch: 1,
        ct: vec![1; 40],
        ttl_secs: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        a.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert!(reason.contains("keeps no messages"), "{reason}");
}

/// Feeds every account reply to `sync` and sends what it answers, until
/// the relay has been quiet for a moment. Returns the events.
async fn pump(
    c: &mut Client,
    sync: &mut voipc_crypto::sync::AccountSync,
    first: Vec<ClientMessage>,
) -> Vec<voipc_crypto::sync::Event> {
    for m in first {
        c.send(&m).await;
    }
    let mut events = Vec::new();
    loop {
        let next = async {
            loop {
                if let Some(payload) = try_decode_frame(&mut c.buf).unwrap() {
                    return Some(decode_server_msg(&payload).unwrap());
                }
                if c.stream.read_buf(&mut c.buf).await.unwrap() == 0 {
                    return None;
                }
            }
        };
        let Ok(Some(msg)) = tokio::time::timeout(Duration::from_millis(400), next).await else {
            return events;
        };
        if let ServerMessage::Account(r) = msg {
            if let Some((out, ev)) = sync.on_reply(&r) {
                for m in out {
                    c.send(&m).await;
                }
                events.extend(ev);
            }
        }
    }
}

async fn sign_in_password(
    state: &Arc<ServerState>,
    name: &str,
) -> (Client, AccountInfo, voipc_crypto::account::SignedIn) {
    use voipc_crypto::account::{Method, SignIn};
    let (mut m, first) = SignIn::start(
        name,
        Method::Password {
            password: zeroize::Zeroizing::new("correct horse battery".into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    let info = drive(&mut c, &mut m).await.unwrap();
    (c, info, m.finish().unwrap())
}

#[tokio::test]
async fn a_dm_written_while_they_were_away_is_read_on_every_device_once() {
    use voipc_crypto::sync::{AccountSync, Event, Prefs};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, alice_signed) = register_with(&state, "alice").await;
    let (mut bob, b, bob_signed) = register_with(&state, "bob").await;
    let (mut sa, first) = AccountSync::start(&alice_signed, a.id, Default::default(), true);
    sa.set_protocol(PROTOCOL_VERSION);
    pump(&mut alice, &mut sa, first).await;
    let (mut sb, first) = AccountSync::start(&bob_signed, b.id, Default::default(), true);
    sb.set_protocol(PROTOCOL_VERSION);
    pump(&mut bob, &mut sb, first).await;
    drop(bob);

    // Off by default: nothing is kept until alice says so.
    let env = voipc_crypto::envelope::envelope("m1", "hi bob, while you were away", None);
    assert!(
        sa.send_dm(b.id, env.clone(), 1_700_000_000_000, None)
            .is_empty(),
        "opt-in"
    );
    let save = sa.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    pump(&mut alice, &mut sa, save).await;
    let out = sa.send_dm(b.id, env, 1_700_000_000_000, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );

    // Bob comes back: it is there, from alice, opened and proven.
    let (mut bob2, _, bob_signed2) = sign_in_password(&state, "bob").await;
    let (mut sb2, first) = AccountSync::start(&bob_signed2, b.id, Default::default(), true);
    sb2.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut bob2, &mut sb2, first).await;
    let got: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Message {
                envelope,
                from_me,
                peer,
                peer_name,
                ..
            } => Some((
                voipc_crypto::envelope::open_envelope(envelope).text,
                *from_me,
                *peer,
                peer_name.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        got,
        vec![(
            "hi bob, while you were away".to_string(),
            false,
            a.id,
            "alice".to_string()
        )]
    );
    // Read once: with this device's cursors it is not handed over again.
    let memory = sb2.memory();
    drop(bob2);
    let (mut bob3, _, bob_signed3) = sign_in_password(&state, "bob").await;
    let (mut sb3, first) = AccountSync::start(&bob_signed3, b.id, memory, true);
    sb3.set_protocol(PROTOCOL_VERSION);
    let again = pump(&mut bob3, &mut sb3, first).await;
    assert!(
        !again.iter().any(|e| matches!(e, Event::Message { .. })),
        "{again:?}"
    );
    // And alice's other device sees her own message as hers.
    drop(alice);
    let (mut alice2, _, alice_signed2) = sign_in_password(&state, "alice").await;
    let (mut sa2, first) = AccountSync::start(&alice_signed2, a.id, Default::default(), true);
    sa2.set_protocol(PROTOCOL_VERSION);
    let mine = pump(&mut alice2, &mut sa2, first).await;
    assert!(
        mine.iter()
            .any(|e| matches!(e, Event::Message { from_me: true, peer, .. } if *peer == b.id)),
        "{mine:?}"
    );
    assert!(
        sa2.prefs().cloud,
        "the choice followed her to the other device"
    );
}

/// Somebody online reads a kept message at once. It is what repairs a live
/// copy that missed them: they had just reloaded, or sit on no list the
/// writer sees.
#[tokio::test]
async fn a_message_kept_for_somebody_online_reaches_them_at_once() {
    use voipc_crypto::sync::{AccountSync, Event, Prefs};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, alice_signed) = register_with(&state, "alice").await;
    let (mut bob, b, bob_signed) = register_with(&state, "bob").await;
    let (mut sa, first) = AccountSync::start(&alice_signed, a.id, Default::default(), true);
    sa.set_protocol(PROTOCOL_VERSION);
    pump(&mut alice, &mut sa, first).await;
    let (mut sb, first) = AccountSync::start(&bob_signed, b.id, Default::default(), true);
    sb.set_protocol(PROTOCOL_VERSION);
    pump(&mut bob, &mut sb, first).await;
    let save = sa.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    pump(&mut alice, &mut sa, save).await;

    for text in ["one", "two"] {
        let env = voipc_crypto::envelope::envelope(text, text, None);
        let out = sa.send_dm(b.id, env, 1_700_000_000_000, None);
        pump(&mut alice, &mut sa, out).await;
        let events = pump(&mut bob, &mut sb, Vec::new()).await;
        let got: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                Event::Message { envelope, .. } => {
                    Some(voipc_crypto::envelope::open_envelope(envelope).text)
                }
                _ => None,
            })
            .collect();
        assert_eq!(got, vec![text.to_string()], "{events:?}");
    }
}

/// Appends an entry whose bytes the relay cannot read anyway.
async fn append_raw(c: &mut Client, conv: &str, size: usize) -> AccountReply {
    c.send(&ClientMessage::Account(AccountRequest::LogAppend {
        conv: conv.to_string(),
        epoch: 1,
        ct: vec![7; size],
        ttl_secs: None,
    }))
    .await;
    let ServerMessage::Account(r) = c.expect("answer", |m| reply(m).is_some()).await else {
        panic!()
    };
    r
}

async fn fetch_raw(c: &mut Client, conv: &str, after: i64) -> (Vec<i64>, bool) {
    c.send(&ClientMessage::Account(AccountRequest::LogFetch {
        conv: conv.to_string(),
        after,
    }))
    .await;
    let ServerMessage::Account(AccountReply::LogPage { entries, more, .. }) = c
        .expect("page", |m| {
            matches!(m, ServerMessage::Account(AccountReply::LogPage { .. }))
        })
        .await
    else {
        panic!()
    };
    (entries.iter().map(|e| e.seq).collect(), more)
}

/// A browser reads back what it holds after every reload, not a year's log.
#[tokio::test]
async fn a_negative_fetch_starts_at_the_newest_entries_and_pages_on() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, _) = register_with(&state, "alice").await;
    let conv = voipc_protocol::conv::dm_conv(&a.id, &[0xee; 16]);
    let mut seqs = Vec::new();
    for _ in 0..5 {
        // Big enough that a page holds two
        let AccountReply::LogAppended { seq, .. } = append_raw(&mut alice, &conv, 16 * 1024).await
        else {
            panic!("appended")
        };
        seqs.push(seq);
    }
    let (first, more) = fetch_raw(&mut alice, &conv, -4).await;
    assert_eq!(first, seqs[1..3], "the oldest of the newest four, in order");
    assert!(more);
    let (rest, more) = fetch_raw(&mut alice, &conv, *first.last().unwrap()).await;
    assert_eq!(rest, seqs[3..5]);
    assert!(!more);
    // Fewer than asked for, or the most anybody could ask for: from the start
    for after in [-100, i64::MIN, 0] {
        assert_eq!(
            fetch_raw(&mut alice, &conv, after).await.0,
            seqs[..2],
            "{after}"
        );
    }
}

/// A kept copy carries the writer's account, and the live message goes out
/// under the alias: together they would tie the two for its reader.
#[tokio::test]
async fn nothing_is_kept_for_a_direct_message_written_under_a_pseudonym() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, _) = register_with(&state, "alice").await;
    let conv = voipc_protocol::conv::dm_conv(&a.id, &[0xee; 16]);
    assert!(matches!(
        append_raw(&mut alice, &conv, 8).await,
        AccountReply::LogAppended { .. }
    ));
    alice
        .send(&ClientMessage::CreateChannel {
            name: "masks".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: true,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: channel.channel_id,
            password: None,
        })
        .await;
    alice
        .expect("in the channel", |m| {
            matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == channel.channel_id)
        })
        .await;
    assert!(matches!(
        append_raw(&mut alice, &conv, 8).await,
        AccountReply::Error { request, reason } if request == "LogAppend" && reason.contains("pseudonym")
    ));
}

/// Reading a long log back must not refuse a message being written, nor the
/// other way round.
#[tokio::test]
async fn reading_the_log_has_its_own_budget() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, _) = register_with(&state, "alice").await;
    let conv = voipc_protocol::conv::dm_conv(&a.id, &[0xee; 16]);
    let limiter = || voipc_relay_rate::RateLimiter::new(0.0, 0.0);
    for mut s in state.sessions.iter_mut() {
        s.account_rate = limiter();
    }
    assert!(
        matches!(append_raw(&mut alice, &conv, 8).await, AccountReply::Error { request, reason } if request == "LogAppend" && reason.contains("slow down"))
    );
    assert!(
        fetch_raw(&mut alice, &conv, 0).await.0.is_empty(),
        "still read"
    );
    for mut s in state.sessions.iter_mut() {
        s.account_rate = voipc_relay_rate::RateLimiter::new(30.0, 10.0);
        s.log_read_rate = limiter();
    }
    assert!(matches!(
        append_raw(&mut alice, &conv, 8).await,
        AccountReply::LogAppended { .. }
    ));
    alice
        .send(&ClientMessage::Account(AccountRequest::LogFetch {
            conv: conv.clone(),
            after: 0,
        }))
        .await;
    assert!(matches!(
        alice.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { request, reason }) if request == "LogFetch" && reason.contains("slow down")
    ));
}

// ── channel logs ──

/// A relay with accounts and one persistent text channel (id 1), which
/// keeps a log; returns the log's conversation id too.
async fn relay_with_log() -> (Arc<ServerState>, TempDb, String) {
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    // The kept path before the group key (0010 chains), as `relay_state_then`
    config.group_key = false;
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let lounge = crate::channels::ChannelEntry {
        name: "lounge".into(),
        text: true,
        ..Default::default()
    };
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        vec![lounge],
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let log = state.channels.get_mut()[&1].info.log.clone();
    assert!(
        log.starts_with("c:"),
        "a persistent channel on a relay with accounts keeps a log: {log:?}"
    );
    (Arc::new(state), db, log)
}

/// Puts the session `account` has into channel 1.
async fn into_lounge(state: &Arc<ServerState>, account: &[u8; 16]) {
    let sid = *state.account_sessions.get(account).unwrap();
    let uid = state.sessions.get(&sid).unwrap().user_id;
    crate::state::test_support::put_in_channel(state, 1, &[(uid, sid)]).await;
}

/// Signs `name` up with cloud copies on, in channel 1, keeping its log.
async fn member(
    state: &Arc<ServerState>,
    log: &str,
    name: &str,
    share: bool,
) -> (Client, AccountInfo, voipc_crypto::sync::AccountSync) {
    use voipc_crypto::sync::{AccountSync, Prefs};
    // Sharing takes the privilege, as in an app: whoever shares here is given it first
    if share {
        let relay = state.accounts.clone().unwrap();
        let user = relay.store().role_by_name("user").await.unwrap().unwrap();
        relay
            .store()
            .set_role_scopes(user.id, &[voipc_protocol::types::SHARE_HISTORY.to_string()])
            .await
            .unwrap();
    }
    let (mut c, info, signed) = register_with(state, name).await;
    let (mut s, first) = AccountSync::start(&signed, info.id, Default::default(), share);
    s.set_protocol(PROTOCOL_VERSION);
    pump(&mut c, &mut s, first).await;
    let save = s.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    pump(&mut c, &mut s, save).await;
    c.send(&ClientMessage::SetHistorySharing { enabled: share })
        .await;
    into_lounge(state, &info.id).await;
    let out = s.enter(log);
    pump(&mut c, &mut s, out).await;
    (c, info, s)
}

/// (writer, text) of each stored channel message among `events`.
fn channel_texts(events: &[voipc_crypto::sync::Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            voipc_crypto::sync::Event::ChannelMessage {
                sender_name,
                envelope,
                ..
            } => Some((
                sender_name.clone(),
                voipc_crypto::envelope::open_envelope(envelope).text,
            )),
            _ => None,
        })
        .collect()
}

/// The names in each `Readers` event, and whether it came with history.
fn readers(events: &[voipc_crypto::sync::Event]) -> Vec<(Vec<String>, bool)> {
    events
        .iter()
        .filter_map(|e| match e {
            voipc_crypto::sync::Event::Readers {
                accounts, history, ..
            } => Some((accounts.iter().map(|(_, n)| n.clone()).collect(), *history)),
            _ => None,
        })
        .collect()
}

fn say(id: &str, text: &str) -> Vec<u8> {
    voipc_crypto::envelope::envelope(id, text, None)
}

/// The channel-log tests here and the layouts' restarts are the kept path before the group key
/// (0010 chains): they hold to it whatever `group_key`'s default is (plan part 7, K2), and
/// passing on with the key on would no longer test it. `mod kept_group_key` has it on.
#[tokio::test]
async fn the_kept_log_tests_run_with_the_group_key_off() {
    let (state, _db, _) = relay_with_log().await;
    assert!(!state.gk.on, "relay_with_log");
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    assert!(!state.gk.on, "relay_state");
    let state = layouts::restart(&db, Vec::new()).await;
    assert!(!state.gk.on, "layouts::restart");
}

#[tokio::test]
async fn a_channel_log_is_read_by_members_who_were_away() {
    use voipc_crypto::sync::{AccountSync, Event};
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, mut sa) = member(&state, &log, "alice", true).await;
    let (bob, b, _) = member(&state, &log, "bob", true).await;
    drop(bob);

    // Nobody else is here: alice writes for whoever reads it later, and is
    // told who that is.
    let out = sa.send_channel(&log, say("m1", "for later"), 1_700_000_000_000, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    assert_eq!(readers(&events), vec![(vec!["bob".to_string()], false)]);

    // Bob, on another device and not in the channel: it is there for him.
    let (mut bob2, _, signed) = sign_in_password(&state, "bob").await;
    let (mut sb2, first) = AccountSync::start(&signed, b.id, Default::default(), true);
    sb2.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut bob2, &mut sb2, first).await;
    assert_eq!(
        channel_texts(&events),
        vec![("alice".to_string(), "for later".to_string())]
    );
    // Read once.
    let memory = sb2.memory();
    drop(bob2);
    let (mut bob3, _, signed) = sign_in_password(&state, "bob").await;
    let (mut sb3, first) = AccountSync::start(&signed, b.id, memory, true);
    sb3.set_protocol(PROTOCOL_VERSION);
    assert!(channel_texts(&pump(&mut bob3, &mut sb3, first).await).is_empty());

    // Somebody who never kept the channel reads nothing of it, and cannot
    // start keeping it from outside.
    let (mut carol, _, _) = register_with(&state, "carol").await;
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    carol
        .send(&ask(AccountRequest::LogFetch {
            conv: log.clone(),
            after: 0,
        }))
        .await;
    assert!(matches!(
        carol.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    carol
        .send(&ask(AccountRequest::LogJoin { conv: log.clone() }))
        .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        carol.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert!(reason.contains("Join the channel"), "{reason}");
}

/// The shell is another process: what it ends in the database reaches a
/// connection that is already open at the next check.
#[tokio::test]
async fn a_session_ended_from_the_shell_ends_the_connection_too() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info) = register(&state, "sam").await;
    crate::accounts::revalidate(&state).await;
    assert!(
        state.account_sessions.contains_key(&info.id),
        "nothing changed, nothing ends"
    );
    // What `voipc-server admin reset-2fa` does to the account's sessions.
    let relay = state.accounts.clone().unwrap();
    relay
        .store()
        .delete_sessions_of(l4f_accounts::model::AccountId(info.id), None)
        .await
        .unwrap();
    crate::accounts::revalidate(&state).await;
    let msg = c
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await;
    assert!(matches!(msg, ServerMessage::Disconnected { reason } if reason.contains("signed out")));
}

/// A role given from the shell to an account without codes changes none of
/// its rights yet, so no scope changes; the account is still asked to set
/// codes up at the next check, not at its next sign-in.
#[tokio::test]
async fn a_role_given_from_the_shell_asks_for_codes_at_the_next_check() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info) = register(&state, "rita").await;
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, l4f_accounts::model::AccountId(info.id), "moderator")
        .await
        .unwrap();
    crate::accounts::revalidate(&state).await;
    let ServerMessage::Account(AccountReply::Info(now)) = c
        .expect("Info", |m| {
            matches!(m, ServerMessage::Account(AccountReply::Info(_)))
        })
        .await
    else {
        unreachable!()
    };
    assert!(now.needs_2fa && now.scopes.is_empty(), "{now:?}");
    // Told once: the next check finds nothing new.
    crate::accounts::revalidate(&state).await;
    c.send(&ClientMessage::Account(AccountRequest::LogKeys {
        accounts: Vec::new(),
    }))
    .await;
    let msg = c.expect("a reply", |m| reply(m).is_some()).await;
    assert!(
        matches!(
            msg,
            ServerMessage::Account(AccountReply::LogKeysFound { .. })
        ),
        "{msg:?}"
    );
}

/// Codes are the account's first second factor: l4f ends its other
/// sessions and gives this one a new token, which the connection keeps.
#[tokio::test]
async fn turning_codes_on_keeps_the_connection_signed_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _) = register(&state, "tess").await;
    totp_on(&mut c).await;
    crate::accounts::revalidate(&state).await;
    c.send(&ClientMessage::Account(AccountRequest::LogKeys {
        accounts: Vec::new(),
    }))
    .await;
    let msg = c
        .expect("a reply", |m| {
            matches!(
                m,
                ServerMessage::Account(AccountReply::LogKeysFound { .. })
                    | ServerMessage::Disconnected { .. }
            )
        })
        .await;
    assert!(matches!(msg, ServerMessage::Account(_)), "{msg:?}");
}

/// An account id is as good as the name (any account can look the name
/// up), so it goes where the name goes and no further.
#[tokio::test]
async fn an_account_goes_only_where_the_name_goes() {
    let (state, _db, _log) = relay_with_log().await;
    let (mut out, _) = register(&state, "outsider").await;
    let (mut inside, i) = register(&state, "insider").await;
    let (_joiner, j) = register(&state, "joiner").await;
    let sid = |a: &[u8; 16]| *state.account_sessions.get(a).unwrap();
    let uid = |s: u32| state.sessions.get(&s).unwrap().user_id;
    let (si, sj) = (sid(&i.id), sid(&j.id));
    crate::state::test_support::put_in_channel(&state, 1, &[(uid(si), si)]).await;
    let joined_one =
        |m: &ServerMessage| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == 1);
    for hide in [false, true] {
        state
            .channels
            .write()
            .await
            .get_mut(&1)
            .unwrap()
            .info
            .hide_members = hide;
        broadcast_user_joined(&state, user_info_for(&state, uid(sj), sj, 1)).await;
        let ServerMessage::UserJoined { user } = out.expect("UserJoined", joined_one).await else {
            unreachable!()
        };
        assert_eq!(
            (user.account, user.username.as_str()),
            (None, ""),
            "an outsider gets the count, no account (hide_members={hide})"
        );
        let ServerMessage::UserJoined { user } = inside.expect("UserJoined", joined_one).await
        else {
            unreachable!()
        };
        assert_eq!(
            user.account,
            Some(j.id),
            "a member sees who joined (hide_members={hide})"
        );
    }
}

#[tokio::test]
async fn one_address_holds_only_a_few_of_the_sign_in_slots() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let a: IpAddr = "203.0.113.5".parse().unwrap();
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(relay.pending_slot(a).await.expect("a share"));
    }
    assert!(
        relay.pending_slot(a).await.is_none(),
        "that address's share is used up"
    );
    assert!(
        relay
            .pending_slot("203.0.113.6".parse().unwrap())
            .await
            .is_some(),
        "another address still gets in"
    );
    let mut v6 = Vec::new();
    for i in 0..4 {
        let ip = format!("2001:db8::{i}").parse().unwrap();
        v6.push(relay.pending_slot(ip).await.expect("a share"));
    }
    assert!(
        relay
            .pending_slot("2001:db8::99".parse().unwrap())
            .await
            .is_none(),
        "one /64 is one address"
    );
    drop((held, v6));
    assert!(
        relay.pending_slot(a).await.is_some(),
        "given back when they end"
    );
}

#[tokio::test]
async fn a_sign_in_waits_its_turn_on_a_busy_relay_and_only_so_long() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    // Every slot in use, from addresses of their own
    let mut held = Vec::new();
    for i in 0..32 {
        let ip = format!("198.51.100.{i}").parse().unwrap();
        held.push(relay.pending_slot(ip).await.expect("a slot"));
    }
    let waiter = {
        let relay = relay.clone();
        tokio::spawn(async move { relay.pending_slot("203.0.113.9".parse().unwrap()).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !waiter.is_finished(),
        "it waits rather than being told the relay is busy"
    );
    held.pop();
    let slot = waiter.await.unwrap();
    assert!(slot.is_some(), "and takes the slot that comes free");
    // Nothing comes free: told so after the wait (300 ms in tests), not held for good
    assert!(relay
        .pending_slot("203.0.113.10".parse().unwrap())
        .await
        .is_none());
}

#[tokio::test]
async fn an_open_sign_up_needs_its_puzzle_solved() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut c = open_account(&state, "gus", AccountStart::Register { invite: None }).await;
    let Some(ServerMessage::AuthStep(AuthStep::Salt { pow: Some(pow), .. })) = c.next().await
    else {
        panic!("an open relay hands out a proof of work");
    };
    let register = AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha: String::new(),
        ts: pow.ts,
        vault: vec![reset_slot()],
    };
    c.send(&ClientMessage::AuthContinue(register)).await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("puzzle"))
    );
}

/// 1.0 (A5): bans with accounts. The account goes wherever it signs in
/// from; the address keeps out guests and accounts without a role, but
/// not someone holding one there (H1-07). The list names no address and
/// lives in the database.
#[tokio::test]
async fn account_bans_follow_the_account_and_roles_pass_address_bans() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (mut gina, _) = register(&state, "gina").await;
    gina.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    gina.expect("Info", |m| reply(m).is_some()).await;
    let secret = totp_on(&mut gina).await;
    gina.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    let (mut hank, hi) = register(&state, "hank").await;
    let hank_uid = state
        .sessions
        .get(&*state.account_sessions.get(&hi.id).unwrap())
        .unwrap()
        .user_id;
    let bans_reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminBansPaged { .. } | ServerMessage::AdminError { .. }
        )
    };

    gina.send(&ClientMessage::AdminBan {
        user_id: hank_uid,
        reason: "spam".into(),
        duration_secs: 0,
        account: true,
    })
    .await;
    hank.expect(
        "Disconnected",
        |m| matches!(m, ServerMessage::Disconnected { reason } if reason.contains("spam")),
    )
    .await;
    let ServerMessage::AdminBansPaged { bans, .. } = gina.expect("the list", bans_reply).await
    else {
        panic!("refused")
    };
    assert_eq!(bans.len(), 2, "{bans:?}");
    assert!(
        bans[0].account
            && bans[0].label == "hank"
            && bans[0].by == "gina"
            && bans[0].expires_in_secs.is_none(),
        "accounts first: {bans:?}"
    );
    assert!(!bans[1].account && bans[1].label == "hank", "{bans:?}");
    let gina_sid = *state
        .account_sessions
        .get(
            &state
                .sessions
                .iter()
                .find(|e| e.value().username == "gina")
                .unwrap()
                .account
                .as_ref()
                .unwrap()
                .user
                .id
                .0,
        )
        .unwrap();
    assert!(
        state.sessions.contains_key(&gina_sid),
        "the admin on the same address stays"
    );
    assert!(
        refusal(&state, "lee#1234").await.contains("You are banned"),
        "a guest from the address is kept out"
    );

    // The admin signs in again from the banned address: password, code, in.
    let mut c = open_account(&state, "gina", AccountStart::Login).await;
    password_answer(&mut c, &state, "gina").await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::NeedTotp))
    ));
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    c.send(&ClientMessage::AuthContinue(AuthContinue::Totp { code }))
        .await;
    c.expect("Vault", |m| {
        matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
    })
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    c.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;

    // The address lifted, the account still goes, from anywhere.
    c.send(&ClientMessage::AdminUnban { id: bans[1].id }).await;
    let ServerMessage::AdminBansPaged { bans: left, .. } = c.expect("the list", bans_reply).await
    else {
        panic!("refused")
    };
    assert_eq!(left.len(), 1);
    let mut again = login(&state, "hank", &IDENTITY, false).await;
    let ServerMessage::AuthError { reason } = again
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(
        reason.contains("This account is banned") && reason.contains("spam"),
        "{reason}"
    );
    drop(connect(&state, "lee#1234", lo).await); // guests are back

    // Kept in the database: a restarted relay reads it back.
    let mut restarted = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "t".into(),
    );
    restarted.accounts = state.accounts.clone();
    crate::bans::load(&restarted).await.unwrap();
    assert!(crate::bans::refusal(
        &restarted,
        "198.51.100.1".parse().unwrap(),
        Some((hi.id, false))
    )
    .is_some());

    // An account that is not here, by name.
    let (ivy, _) = register(&state, "ivy").await;
    drop(ivy);
    c.send(&ClientMessage::AdminBanAccount {
        name: "Ivy".into(),
        reason: "later".into(),
        duration_secs: 3600,
    })
    .await;
    let ServerMessage::AdminBansPaged { bans, .. } = c.expect("the list", bans_reply).await else {
        panic!("refused")
    };
    assert!(
        bans.iter()
            .any(|b| b.account && b.label == "ivy" && b.expires_in_secs.is_some_and(|s| s <= 3600)),
        "{bans:?}"
    );
    c.send(&ClientMessage::AdminBanAccount {
        name: "nobody".into(),
        reason: String::new(),
        duration_secs: 0,
    })
    .await;
    assert!(matches!(
        c.expect("refused", bans_reply).await,
        ServerMessage::AdminError { .. }
    ));
}

/// A ban by name spares whom a kick spares, online or not.
#[tokio::test]
async fn a_ban_by_name_spares_those_with_privileges() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "mods", None, &["voipc:kick"]).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut molly, mi) = register(&state, "molly").await;
    let (_vic, vi) = register(&state, "vic").await;
    let (_ivy, _) = register(&state, "ivy").await;
    give(&state, vi.id, "mods", true).await;
    let molly_sid = *state.account_sessions.get(&mi.id).unwrap();
    grant(&state, molly_sid, &["voipc:bans"]);
    let reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
        )
    };
    let ban = |name: &str| ClientMessage::AdminBanAccount {
        name: name.into(),
        reason: String::new(),
        duration_secs: 0,
    };

    for name in ["boss", "vic"] {
        molly.send(&ban(name)).await;
        let r = molly.expect("refused", reply).await;
        assert!(
            matches!(r, ServerMessage::AdminError { .. }),
            "{name}: {r:?}"
        );
    }
    assert!(crate::bans::list(&state).is_empty());

    // Someone without any is banned as before, and an admin may ban the moderator
    molly.send(&ban("ivy")).await;
    let r = molly.expect("the list", reply).await;
    assert!(
        matches!(&r, ServerMessage::AdminBansPaged { bans, .. } if bans.iter().any(|b| b.label == "ivy")),
        "{r:?}"
    );
    boss.send(&ban("vic")).await;
    let r = boss.expect("the list", reply).await;
    assert!(
        matches!(&r, ServerMessage::AdminBansPaged { bans, .. } if bans.iter().any(|b| b.label == "vic")),
        "{r:?}"
    );
}

/// What a moderator's ban keeps is the name they may see: whoever reads the ban
/// list next must not learn who a pseudonym was. An admin sees both anyway.
#[tokio::test]
async fn a_moderators_ban_keeps_the_pseudonym() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut owner = connect(&state, "owner", lo).await; // user 1
    let mut masked = connect(&state, "masked", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7))).await; // 2
    let mut second = connect(&state, "second", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8))).await; // 3
    let mut banner = connect(&state, "banner", lo).await; // 4
    grant(&state, 1, &["*"]);
    grant(&state, 4, &["voipc:ban"]);
    owner
        .send(&ClientMessage::CreateChannel {
            name: "masks".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: true,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = owner
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let channel_id = channel.channel_id;
    for member in [&mut masked, &mut second] {
        member
            .send(&ClientMessage::JoinChannel {
                channel_id,
                password: None,
            })
            .await;
        member
            .expect(
                "UserList",
                |m| matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == channel_id),
            )
            .await;
    }
    let gone = |m: &ServerMessage| matches!(m, ServerMessage::Disconnected { .. });

    banner
        .send(&ClientMessage::AdminBan {
            user_id: 2,
            reason: String::new(),
            duration_secs: 60,
            account: false,
        })
        .await;
    masked.expect("Disconnected", gone).await;
    let bans = crate::bans::list(&state);
    assert_eq!(bans.len(), 1, "{bans:?}");
    assert!(bans[0].label.starts_with("Guest-"), "{bans:?}");

    owner
        .send(&ClientMessage::AdminBan {
            user_id: 3,
            reason: String::new(),
            duration_secs: 60,
            account: false,
        })
        .await;
    second.expect("Disconnected", gone).await;
    let bans = crate::bans::list(&state);
    assert!(bans.iter().any(|b| b.label == "second"), "{bans:?}");

    // To anyone but an admin that ban goes by the pseudonym, as its log row does
    grant(&state, 4, &["voipc:ban", "voipc:bans"]);
    banner.send(&ClientMessage::AdminListBans).await;
    let ServerMessage::AdminBansPaged { bans, .. } = banner
        .expect("the list", |m| {
            matches!(m, ServerMessage::AdminBansPaged { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(bans.len(), 2, "{bans:?}");
    assert!(
        bans.iter().all(|b| b.label.starts_with("Guest-")),
        "{bans:?}"
    );
}

/// A banned account is out of every channel's log, so the writers stop wrapping
/// new keys to it. Nobody else's place changes, and an address ban moves nobody.
#[tokio::test]
async fn an_account_ban_takes_it_out_of_the_channel_logs() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_bob, bi) = register(&state, "bob").await;
    let (_cat, ci) = register(&state, "cat").await;
    let (_dan, di) = register(&state, "dan").await;
    let relay = state.accounts.clone().unwrap();
    let (bob, cat, dan) = (hex::encode(bi.id), hex::encode(ci.id), hex::encode(di.id));
    for sql in [
        format!("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{bob}', 1)"),
        format!("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{cat}', 1)"),
        format!("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', X'{bob}', X'{cat}', 1)"),
        format!("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', X'{dan}', X'{bob}', 1)"),
        format!("INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', X'{cat}', X'{dan}', 1)"),
    ] {
        crate::accounts::raw(&relay, &sql).await.unwrap();
    }
    let count = |sql: &'static str| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, sql).await.unwrap() }
    };
    let members = "SELECT COUNT(*) FROM voipc_members";
    let pending = "SELECT COUNT(*) FROM voipc_pending";

    crate::bans::add(
        &state,
        crate::bans::Target::Addr("203.0.113.9".parse().unwrap()),
        "somebody",
        "spam",
        "admin",
        None,
    )
    .await
    .unwrap();
    assert_eq!((count(members).await, count(pending).await), (2, 3));

    crate::bans::add(
        &state,
        crate::bans::Target::Account(bi.id),
        "bob",
        "spam",
        "admin",
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        (count(members).await, count(pending).await),
        (1, 1),
        "bob's rows went, and cat's and dan's stayed"
    );
}

/// Moderators moderate people: not admins, not each other, and never with
/// the addresses the ban list is made of.
#[tokio::test]
async fn a_moderator_cannot_touch_admins_or_see_addresses() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut m, mi) = register(&state, "molly").await;
    let (mut boss, bi) = register(&state, "boss").await;
    let sid = |a: &[u8; 16]| *state.account_sessions.get(a).unwrap();
    {
        let mut molly = state.sessions.get_mut(&sid(&mi.id)).unwrap();
        molly.is_moderator = true;
        molly.powers = crate::accounts::Powers::of(&[
            "voipc:ban".into(),
            "voipc:channels".into(),
            "voipc:kick".into(),
        ]);
    }
    state.sessions.get_mut(&sid(&bi.id)).unwrap().is_admin = true;
    let boss_uid = state.sessions.get(&sid(&bi.id)).unwrap().user_id;
    let admin_reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
        )
    };
    m.send(&ClientMessage::AdminKick {
        user_id: boss_uid,
        reason: String::new(),
    })
    .await;
    let ServerMessage::AdminError { reason } = m.expect("refused", admin_reply).await else {
        panic!("refused")
    };
    assert!(reason.contains("only an admin"), "{reason}");
    assert!(state.sessions.contains_key(&sid(&bi.id)), "the admin stays");
    m.send(&ClientMessage::AdminListBans).await;
    assert!(
        matches!(
            m.expect("refused", admin_reply).await,
            ServerMessage::AdminError { .. }
        ),
        "no addresses for a moderator"
    );
    // A guest from elsewhere: banned, and the moderator is told no address.
    let mut pat = connect(&state, "pat#1234", "203.0.113.9".parse().unwrap()).await;
    let pat_uid = state
        .sessions
        .iter()
        .find(|e| e.value().username == "pat#1234")
        .map(|e| e.value().user_id)
        .unwrap();
    // Out of a channel, too: the admin stays, the guest goes. Both past their
    // auto-join first, which would take them back out of the channel.
    settled(&mut boss).await;
    settled(&mut pat).await;
    let uid = |a: &[u8; 16]| state.sessions.get(&sid(a)).unwrap().user_id;
    let pat_sid = pat_uid;
    crate::state::test_support::put_in_channel(
        &state,
        1,
        &[
            (uid(&mi.id), sid(&mi.id)),
            (boss_uid, sid(&bi.id)),
            (pat_uid, pat_sid),
        ],
    )
    .await;
    m.send(&ClientMessage::KickUser {
        channel_id: 1,
        user_id: boss_uid,
    })
    .await;
    let ServerMessage::ChannelError { reason } = m
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("only an admin"), "{reason}");
    assert!(
        state.channels.read().await[&1].members.contains(&boss_uid),
        "the admin stays in the channel"
    );
    m.send(&ClientMessage::KickUser {
        channel_id: 1,
        user_id: pat_uid,
    })
    .await;
    let ServerMessage::Kicked { reason, .. } = pat
        .expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("by a moderator"), "{reason}");
    m.send(&ClientMessage::AdminBan {
        user_id: pat_uid,
        reason: String::new(),
        duration_secs: 60,
        account: true,
    })
    .await;
    m.send(&ClientMessage::AdminListBans).await;
    assert!(
        matches!(
            m.expect("refused", admin_reply).await,
            ServerMessage::AdminError { .. }
        ),
        "the ban came back without the list"
    );
    assert!(crate::bans::refusal(&state, "203.0.113.9".parse().unwrap(), None).is_some());
    drop(pat);
}

/// At boot, a channel that was locked in channels.json while the relay was
/// down keeps none of the members its log had.
#[tokio::test]
async fn a_channel_locked_while_the_relay_was_down_starts_its_log_members_over() {
    let (state, _db, log) = relay_with_log().await;
    let (_alice, _, _) = member(&state, &log, "alice", true).await;
    let relay = state.accounts.clone().unwrap();
    let members = || async {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap()
    };
    crate::accounts::locked_logs_at_boot(&state).await.unwrap();
    assert_eq!(members().await, 1, "an open channel keeps its members");
    state.channels.write().await.get_mut(&1).unwrap().password = Some(zeroize::Zeroizing::new(
        crate::channels::hash_password("s3cret").unwrap(),
    ));
    crate::accounts::locked_logs_at_boot(&state).await.unwrap();
    assert_eq!(
        members().await,
        0,
        "nobody showed they know the new password"
    );
    let (_bob, _, _) = member(&state, &log, "bob", true).await;
    crate::accounts::locked_logs_at_boot(&state).await.unwrap();
    assert_eq!(
        members().await,
        1,
        "the same password again changes nothing"
    );
}

/// The stored copy of a channel post keeps to the channel's rules, as the
/// post does: a log member could otherwise announce, flood a slow channel,
/// or write from outside it.
#[tokio::test]
async fn a_channels_stored_copy_keeps_to_its_announce_and_slow_mode_rules() {
    use crate::state::{PostStamp, Poster};
    use voipc_crypto::sync::Event;
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, a, mut sa) = member(&state, &log, "alice", true).await;
    let (_bob, _, _) = member(&state, &log, "bob", true).await;
    let not_kept = |events: &[Event]| {
        events.iter().find_map(|e| match e {
            Event::NotKept { reason } => Some(reason.clone()),
            _ => None,
        })
    };
    // Alice manages nothing here: in an announcement channel her copy is
    // refused like her post would be.
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .info
        .announce = true;
    let out = sa.send_channel(&log, say("a1", "not an announcement"), 1, None);
    let reason = not_kept(&pump(&mut alice, &mut sa, out).await).expect("refused");
    assert!(reason.contains("only moderators"), "{reason}");

    // Slow mode: one stored copy per interval, on a clock of its own.
    {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&1).unwrap();
        c.info.announce = false;
        c.info.slow_mode_secs = 60;
    }
    let out = sa.send_channel(&log, say("s1", "first"), 2, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    let out = sa.send_channel(&log, say("s2", "too soon"), 3, None);
    let reason = not_kept(&pump(&mut alice, &mut sa, out).await).expect("held back");
    assert!(reason.contains("slow mode"), "{reason}");
    let sid = *state.account_sessions.get(&a.id).unwrap();
    let uid = state.sessions.get(&sid).unwrap().user_id;
    assert!(
        state.post_rules(sid, uid, 1, PostStamp::Live).await.is_ok(),
        "the post itself is not held back by its copy"
    );
    assert!(state
        .post_rules(sid, uid, 1, PostStamp::Live)
        .await
        .is_err());
    assert!(
        state
            .post_marks
            .contains_key(&(1, Poster::Account(a.id), PostStamp::Live)),
        "an account's clock, which a reconnect does not reset"
    );

    // From outside the channel: refused too.
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .info
        .slow_mode_secs = 0;
    state.leave_text_channel(uid, 1).await;
    let out = sa.send_channel(&log, say("o1", "from outside"), 4, None);
    let reason = not_kept(&pump(&mut alice, &mut sa, out).await).expect("refused");
    assert!(reason.contains("not in that channel"), "{reason}");
}

/// A copy answered with a rekey files nothing and comes straight back: the clock starts with
/// what was filed, or a busy slow channel loses a copy for every arrival.
#[tokio::test]
async fn a_copy_that_needed_a_rekey_is_not_held_back_by_slow_mode() {
    use voipc_crypto::sync::Event;
    let (state, _db, log) = relay_with_log().await;
    // Not sharing, so nothing tells her of a joiner but the answer to her post
    let (mut alice, _, mut sa) = member(&state, &log, "alice", false).await;
    let (_bob, _, _) = member(&state, &log, "bob", false).await;
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .info
        .slow_mode_secs = 60;
    let out = sa.send_channel(&log, say("s1", "first"), 1, None);
    pump(&mut alice, &mut sa, out).await;
    state.post_marks.clear();
    let relay = state.accounts.clone().unwrap();
    let steps = async || {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_chain_steps")
            .await
            .unwrap()
    };
    assert_eq!(steps().await, 0);

    let (_cat, _, _) = member(&state, &log, "cat", false).await;
    let out = sa.send_channel(&log, say("s2", "to the newcomer too"), 2, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    assert_eq!(steps().await, 1, "it did take a rekey");

    let out = sa.send_channel(&log, say("s3", "too soon"), 3, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::NotKept { reason } if reason.contains("slow mode"))),
        "what was filed started it: {events:?}"
    );
}

#[tokio::test]
async fn joiners_read_older_messages_only_from_writers_who_share() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, mut sa) = member(&state, &log, "alice", true).await;
    let (mut bob, _, mut sb) = member(&state, &log, "bob", false).await;
    let out = sa.send_channel(&log, say("a1", "from alice, before"), 1, None);
    pump(&mut alice, &mut sa, out).await;
    let out = sb.send_channel(&log, say("b1", "from bob, before"), 2, None);
    pump(&mut bob, &mut sb, out).await;

    // Carol joins: both writers are here and answer her.
    let (mut carol, _, mut sc) = member(&state, &log, "carol", true).await;
    let from_alice = pump(&mut alice, &mut sa, Vec::new()).await;
    assert_eq!(
        readers(&from_alice),
        vec![(vec!["carol".to_string()], true)],
        "alice shares what she wrote before"
    );
    let from_bob = pump(&mut bob, &mut sb, Vec::new()).await;
    assert!(readers(&from_bob).is_empty(), "bob is told nothing yet");
    let got = channel_texts(&pump(&mut carol, &mut sc, Vec::new()).await);
    assert_eq!(
        got,
        vec![("alice".to_string(), "from alice, before".to_string())],
        "bob's earlier message stays closed to her"
    );

    // What bob writes now, she reads, and that is when he names her.
    let out = sb.send_channel(&log, say("b2", "from bob, after"), 3, None);
    let from_bob = pump(&mut bob, &mut sb, out).await;
    assert_eq!(
        readers(&from_bob),
        vec![(vec!["carol".to_string()], false)],
        "bob only lets her read what comes next"
    );
    let out = sc.enter(&log);
    let got = channel_texts(&pump(&mut carol, &mut sc, out).await);
    assert_eq!(
        got,
        vec![("bob".to_string(), "from bob, after".to_string())]
    );
}

#[tokio::test]
async fn who_leaves_reads_nothing_after_and_every_new_reader_is_named() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, mut sa) = member(&state, &log, "alice", true).await;
    let (mut bob, b, _) = member(&state, &log, "bob", true).await;
    let out = sa.send_channel(&log, say("m1", "both of us"), 1, None);
    pump(&mut alice, &mut sa, out).await;

    // Bob leaves: alice's next message needs a key he does not have.
    bob.send(&ClientMessage::Account(AccountRequest::LogLeave {
        conv: log.clone(),
    }))
    .await;
    // (Past the news of alice's key for him, which came first.)
    bob.expect("left", |m| {
        matches!(m, ServerMessage::Account(AccountReply::LogLeft { .. }))
    })
    .await;
    let out = sa.send_channel(&log, say("m2", "just me"), 2, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, voipc_crypto::sync::Event::Kept { .. })),
        "kept after a new key: {events:?}"
    );
    let relay = state.accounts.clone().unwrap();
    let bobs = crate::accounts::raw(
            &relay,
            &format!("SELECT COUNT(*) FROM voipc_seats t JOIN voipc_seals s ON s.bucket = t.bucket AND t.version >= s.version WHERE t.recipient = x'{}' AND s.chain_id = (SELECT MAX(id) FROM voipc_chains)", hex::encode(b.id)),
        )
        .await
        .unwrap();
    assert_eq!(
        bobs, 0,
        "the key of what came after he left is not wrapped to him"
    );
    bob.send(&ClientMessage::Account(AccountRequest::LogFetch {
        conv: log.clone(),
        after: 0,
    }))
    .await;
    bob.expect("refused", |m| matches!(m, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "LogFetch")).await;

    // A relay that makes up a member (eve, never in the channel) cannot
    // slip her in unseen: alice's client names her before her key is used.
    let (_eve, e, eve_signed) = register_with(&state, "eve").await;
    let (mut se, first) =
        voipc_crypto::sync::AccountSync::start(&eve_signed, e.id, Default::default(), true);
    let mut eve = _eve;
    pump(&mut eve, &mut se, first).await; // publishes her log key
    crate::accounts::log::join(&relay, l4f_accounts::model::AccountId(e.id), &log, true)
        .await
        .unwrap();
    let out = sa.send_channel(&log, say("m3", "who reads this?"), 3, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        readers(&events)
            .iter()
            .any(|(names, _)| names.contains(&"eve".to_string())),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_new_password_keeps_only_who_is_there_and_a_kick_removes_one() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, _, _) = member(&state, &log, "alice", true).await;
    let (mut bob, b, _) = member(&state, &log, "bob", true).await;
    // Bob steps out; the channel gets a password.
    let uid = state
        .sessions
        .get(&*state.account_sessions.get(&b.id).unwrap())
        .unwrap()
        .user_id;
    state
        .channels
        .write()
        .await
        .get_mut(&1)
        .unwrap()
        .members
        .remove(&uid);
    crate::accounts::locked_log(&state, 1).await;
    let fetch = ClientMessage::Account(AccountRequest::LogFetch {
        conv: log.clone(),
        after: 0,
    });
    bob.send(&fetch).await;
    assert!(matches!(
        bob.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    alice.send(&fetch).await;
    assert!(matches!(
        alice.expect("page", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::LogPage { .. })
    ));
    // Alice is kicked from it.
    let sid = *state
        .account_sessions
        .get(
            &state
                .sessions
                .iter()
                .find(|s| s.username == "alice")
                .unwrap()
                .account
                .as_ref()
                .unwrap()
                .user
                .id
                .0,
        )
        .unwrap();
    crate::accounts::out_of_log(&state, 1, sid).await;
    alice.send(&fetch).await;
    assert!(matches!(
        alice.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
}

/// 1.0 (D10): leaving a text channel takes its account out of the log
/// there, the relay doing it; a rejoin keeps it again.
#[tokio::test]
async fn leaving_a_text_channel_ends_its_readership() {
    let (state, _db, log) = relay_with_log().await;
    let (_alice, _, _) = member(&state, &log, "alice", true).await;
    let (mut bob, b, mut sb) = member(&state, &log, "bob", true).await;
    let fetch = ClientMessage::Account(AccountRequest::LogFetch {
        conv: log.clone(),
        after: 0,
    });
    bob.send(&ClientMessage::LeaveChannel { channel_id: 1 })
        .await;
    bob.expect("left", |m| {
        matches!(m, ServerMessage::UserLeft { channel_id: 1, .. })
    })
    .await;
    bob.send(&fetch).await;
    assert!(
        matches!(
            bob.expect("refused", |m| reply(m).is_some()).await,
            ServerMessage::Account(AccountReply::Error { .. })
        ),
        "no reader any more"
    );
    // His client forgets what this run knew of it, so a rejoin asks again.
    assert!(
        sb.leave(&log, false).is_empty(),
        "the relay did it: nothing to send"
    );
    into_lounge(&state, &b.id).await;
    let out = sb.enter(&log);
    assert!(
        out.iter()
            .any(|m| matches!(m, ClientMessage::Account(AccountRequest::LogJoin { .. }))),
        "{out:?}"
    );
    pump(&mut bob, &mut sb, out).await;
    bob.send(&fetch).await;
    assert!(matches!(
        bob.expect("page", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::LogPage { .. })
    ));
}

/// 1.0 (A6): a writer deletes what they kept in a conversation; a
/// tombstone tells the readers' devices to drop their copies too.
#[tokio::test]
async fn a_purge_deletes_what_i_wrote_and_a_tombstone_tells_the_readers() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, a, mut sa) = member(&state, &log, "alice", true).await;
    let (mut bob, _, mut sb) = member(&state, &log, "bob", true).await;
    for (id, text) in [("m1", "one"), ("m2", "two")] {
        let out = sa.send_channel(&log, say(id, text), 1, None);
        pump(&mut alice, &mut sa, out).await;
    }
    let out = sb.send_channel(&log, say("b1", "bob's"), 2, None);
    pump(&mut bob, &mut sb, out).await;
    let relay = state.accounts.clone().unwrap();
    let mine = format!(
        "SELECT COUNT(*) FROM voipc_log WHERE sender = x'{}'",
        hex::encode(a.id)
    );
    assert_eq!(crate::accounts::raw(&relay, &mine).await.unwrap(), 2);

    alice
        .send(&ClientMessage::Account(AccountRequest::LogPurge {
            conv: Some(log.clone()),
        }))
        .await;
    let ServerMessage::Account(r) = alice
        .expect("purged", |m| {
            matches!(reply(m), Some(AccountReply::LogPurged { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert!(
        matches!(&r, AccountReply::LogPurged { entries: 2, .. }),
        "{r:?}"
    );
    assert_eq!(
        crate::accounts::raw(&relay, &mine).await.unwrap(),
        0,
        "hers are gone"
    );
    assert_eq!(
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_log")
            .await
            .unwrap(),
        1,
        "bob's stays: it is his"
    );
    assert!(sa.on_reply(&r).is_none(), "the front end hears of it too");
    // The tombstone, on a new key (the old one went with the purge).
    let out = sa.send_channel(
        &log,
        voipc_crypto::envelope::purge_envelope("t1", 9_000_000_000_000),
        9,
        None,
    );
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, voipc_crypto::sync::Event::Kept { .. })
                || matches!(e, voipc_crypto::sync::Event::Readers { .. })),
        "{events:?}"
    );
    // Bob's device fetches it: a purge for alice, never past when the relay filed it.
    let out = sb.enter(&log);
    let events = pump(&mut bob, &mut sb, out).await;
    let wire: Vec<_> = events
        .iter()
        .filter_map(|e| e.to_wire())
        .filter(|(n, _)| *n == "stored-purge")
        .collect();
    assert_eq!(wire.len(), 1, "{events:?}");
    assert_eq!(wire[0].1["account"], hex::encode(a.id));
    assert!(
        wire[0].1["before"].as_u64().unwrap() < 9_000_000_000_000,
        "clamped to the relay's time"
    );
}

/// 1.0 (A6): an account deletes itself with its password; its rows go
/// with it and its name is free again. The last admin cannot.
#[tokio::test]
async fn an_account_deletes_itself_and_its_name_is_free() {
    let (state, _db, log) = relay_with_log().await;
    let (mut dora, d, mut sd) = member(&state, &log, "dora", true).await;
    let out = sd.send_channel(&log, say("d1", "bye"), 1, None);
    pump(&mut dora, &mut sd, out).await;
    let relay = state.accounts.clone().unwrap();
    let key = |pw: &str| {
        voipc_crypto::account::LoginKey::from_master(&voipc_crypto::account::stretch(
            pw,
            &relay.relay_id,
            "dora",
        ))
    };
    let delete = ClientMessage::Account(AccountRequest::DeleteAccount {
        secret: Vec::new(),
        totp: None,
        recovery_code: None,
    });
    let msg = step_up_with(&mut dora, &state, "dora", &key("not her password"), None).await;
    assert!(
        matches!(&msg, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "KeyStepUp"),
        "{msg:?}"
    );
    dora.send(&delete).await;
    let msg = dora.expect("refused", |m| reply(m).is_some()).await;
    assert!(
        matches!(&msg, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "DeleteAccount"),
        "{msg:?}"
    );
    dora.send(&ClientMessage::Account(AccountRequest::VaultPut {
        k: "pins.0".into(),
        v: b"who she met".to_vec(),
        expect: 0,
    }))
    .await;
    dora.expect("stored", |m| reply(m).is_some()).await;
    let msg = step_up_with(
        &mut dora,
        &state,
        "dora",
        &key("correct horse battery"),
        None,
    )
    .await;
    assert!(
        matches!(msg, ServerMessage::Account(AccountReply::SteppedUp)),
        "{msg:?}"
    );
    dora.send(&delete).await;
    assert!(matches!(
        dora.expect("deleted", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::AccountDeleted)
    ));
    dora.expect("closed", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    let id = hex::encode(d.id);
    for table in [
        "voipc_identity WHERE account",
        "voipc_logkeys WHERE account",
        "voipc_members WHERE account",
        "voipc_log WHERE sender",
        "voipc_wraps WHERE owner",
        "acct_blobs WHERE user_id",
    ] {
        assert_eq!(
            crate::accounts::raw(&relay, &format!("SELECT COUNT(*) FROM {table} = x'{id}'"))
                .await
                .unwrap(),
            0,
            "{table}"
        );
    }
    let (_again, d2, _) = register_with(&state, "dora").await;
    assert_ne!(d2.id, d.id, "the name is free: a new account under it");

    // The only admin stays.
    let (mut gina, _) = register(&state, "gina").await;
    gina.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    gina.expect("Info", |m| reply(m).is_some()).await;
    let secret = totp_on(&mut gina).await;
    gina.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    step_up(&mut gina, &state, "gina", Some(code)).await;
    gina.send(&ClientMessage::Account(AccountRequest::DeleteAccount {
        secret: Vec::new(),
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        gina.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!("deleted the last admin")
    };
    assert!(reason.contains("last admin"), "{reason}");
}

#[tokio::test]
async fn the_sweep_drops_keys_nothing_uses_any_more() {
    let (state, _db, log) = relay_with_log().await;
    let (mut alice, a, mut sa) = member(&state, &log, "alice", true).await;
    let (_bob, b, _) = member(&state, &log, "bob", true).await;
    let out = sa.send_dm(b.id, say("m1", "kept"), 1, None);
    pump(&mut alice, &mut sa, out).await;
    let relay = state.accounts.clone().unwrap();
    let me = hex::encode(a.id);
    // A key minted long ago that no entry uses, beside one that is used.
    crate::accounts::raw(&relay, &format!("INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{log}', x'{me}', 99, x'{me}', x'00', 0)")).await.unwrap();
    crate::accounts::raw(&relay, "UPDATE voipc_wraps SET created_at = 0")
        .await
        .unwrap();
    crate::accounts::log::sweep(&relay).await.unwrap();
    let count = |sql: String| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, &sql).await.unwrap() }
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM voipc_wraps WHERE epoch = 99".into()).await,
        0,
        "the unused key went"
    );
    assert!(
        count("SELECT COUNT(*) FROM voipc_wraps".into()).await > 0,
        "the used one stayed"
    );
    assert_eq!(count("SELECT COUNT(*) FROM voipc_log".into()).await, 1);
}

/// An accounts database as 0.12.0 left it (tests/fixtures/0.12.0, written
/// once by 0.12.0's own code, see its README): this version opens it with
/// its key file and migrates it, bob signs in with his password, and he
/// still reads the DM alice kept for him then.
#[tokio::test]
async fn a_0_12_accounts_database_opens_signs_in_and_keeps_its_messages() {
    use voipc_crypto::log::{open_entry, unwrap, LogKey};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/0.12.0");
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("accounts.json")).unwrap()).unwrap();
    let tmp = std::env::temp_dir().join(format!(
        "voipc-upgrade-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    for f in ["voipc.db", "accounts.key"] {
        std::fs::copy(dir.join(f), tmp.join(f)).unwrap();
    }
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    config.accounts.database = format!("sqlite://{}", tmp.join("voipc.db").display());
    config.accounts.key_file = tmp.join("accounts.key").display().to_string();
    let relay = crate::accounts::Relay::open(&config.accounts)
        .await
        .unwrap();
    assert_eq!(hex::encode(relay.relay_id), meta["relay_id"]);
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    let state = Arc::new(state);

    let (mut bob, b, _) = sign_in_password(&state, "bob").await;
    assert_eq!(hex::encode(b.id), meta["bob"]);
    let conv = meta["conv"].as_str().unwrap().to_string();
    bob.send(&ClientMessage::Account(AccountRequest::WrapsFetch {
        conv: conv.clone(),
    }))
    .await;
    let ServerMessage::Account(AccountReply::Wraps { wraps, .. }) =
        bob.expect("wraps", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    let bob_lk =
        LogKey::from_bytes(&hex::decode(meta["bob_logkey"].as_str().unwrap()).unwrap()).unwrap();
    let key = unwrap(
        &bob_lk,
        &wraps[0].wrapped,
        &conv,
        &wraps[0].owner,
        wraps[0].epoch,
        &b.id,
    )
    .unwrap();
    bob.send(&ClientMessage::Account(AccountRequest::LogFetch {
        conv: conv.clone(),
        after: 0,
    }))
    .await;
    let ServerMessage::Account(AccountReply::LogPage { entries, .. }) =
        bob.expect("page", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    let alice_lk = hex::decode(meta["alice_logkey_public"].as_str().unwrap()).unwrap();
    let (envelope, _) = open_entry(
        &key,
        &conv,
        &entries[0].sender,
        entries[0].epoch,
        &alice_lk,
        &entries[0].ct,
    )
    .unwrap();
    assert_eq!(
        voipc_crypto::envelope::open_envelope(&envelope).text,
        meta["text"]
    );
    drop(bob);
    drop(state);
    let _ = std::fs::remove_dir_all(&tmp);
}

// ── Files (protocol v13) ─────────────────────────────────────────────

use crate::files::test_support::{blob, path_of, state_with_files};

const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// One whole-blob `PUT` through the HTTP handler both carriers share.
async fn put_blob(state: &Arc<ServerState>, hash: &[u8; 32], ticket: &str, bytes: &[u8]) -> u16 {
    let target = format!("{}?offset=0", path_of(hash));
    let auth = format!("Bearer {ticket}");
    let body = Bytes::copy_from_slice(bytes);
    crate::files::http(state, HERE, "PUT", &target, Some(&auth), None, body)
        .await
        .status
}

async fn get_blob(state: &Arc<ServerState>, hash: &[u8; 32], ticket: &str) -> (u16, Bytes) {
    let auth = format!("Bearer {ticket}");
    let reply = crate::files::http(
        state,
        HERE,
        "GET",
        &path_of(hash),
        Some(&auth),
        None,
        Bytes::new(),
    )
    .await;
    (reply.status, reply.body)
}

async fn upload_ready(client: &mut Client) -> String {
    match client
        .expect("FileUploadReady", |m| {
            matches!(m, ServerMessage::FileUploadReady { .. })
        })
        .await
    {
        ServerMessage::FileUploadReady { ticket, .. } => ticket,
        _ => unreachable!(),
    }
}

async fn ready(client: &mut Client) -> (String, u64) {
    match client
        .expect("FileReady", |m| {
            matches!(m, ServerMessage::FileReady { .. })
        })
        .await
    {
        ServerMessage::FileReady { ticket, size, .. } => (ticket, size),
        _ => unreachable!(),
    }
}

async fn refused(client: &mut Client) -> String {
    match client
        .expect("FileRefused", |m| {
            matches!(m, ServerMessage::FileRefused { .. })
        })
        .await
    {
        ServerMessage::FileRefused { reason, .. } => reason,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn a_relay_with_files_says_so_and_one_without_refuses_them() {
    let (state, _dir) = state_with_files(|c| c.max_size_mb = 3);
    let mut alice = open(&state, "alice", HERE).await;
    let ServerMessage::Authenticated { files, .. } = alice
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(files.map(|f| f.max_bytes), Some(3 * 1024 * 1024));

    let state = admin_state();
    let mut bob = open(&state, "bob", HERE).await;
    let ServerMessage::Authenticated { files, .. } = bob
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(files.is_none());
    let (_, hash) = blob(10, 1);
    bob.send(&ClientMessage::FileFetch {
        conv: FileConv::Channel(1),
        hash,
    })
    .await;
    assert!(refused(&mut bob).await.contains("keeps no files"));
}

#[tokio::test]
async fn a_file_posted_in_a_channel_reaches_its_members_only() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let mut carol = connect(&state, "carol", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 2);

    // Carol is not in it: she may neither post nor fetch there
    carol
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    refused(&mut carol).await;
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);
    alice
        .expect("FileStored", |m| {
            matches!(m, ServerMessage::FileStored { .. })
        })
        .await;

    bob.send(&ClientMessage::FileFetch { conv, hash }).await;
    let (ticket, size) = ready(&mut bob).await;
    assert_eq!(size, 3000);
    assert_eq!(
        get_blob(&state, &hash, &ticket).await,
        (206, Bytes::from(bytes))
    );
    carol.send(&ClientMessage::FileFetch { conv, hash }).await;
    refused(&mut carol).await;
    assert_eq!(get_blob(&state, &hash, "not-a-ticket").await.0, 401);
}

/// Protocol 14: a member who is not an admin cannot add one; an admin adds
/// one and uploads its file, every member gets the new list, and fetches
/// the file with the bearer its `Authenticated` carried.
#[tokio::test]
async fn an_admin_adds_an_emote_and_every_member_gets_it() {
    use sha2::{Digest, Sha256};
    use voipc_protocol::conv::hex;
    let dir = std::env::temp_dir().join(format!(
        "voipc-emotes-tcp-{}",
        hex(&rand::random::<[u8; 8]>())
    ));
    let mut s = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    let cfg = crate::config::EmotesConfig {
        dir: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    s.emotes = Some(Arc::new(crate::emotes::EmoteStore::open(&cfg).unwrap()));
    let state = Arc::new(s);
    let mut admin = connect(&state, "admin", HERE).await;
    let mut bob = open(&state, "bob", HERE).await;
    let ServerMessage::Authenticated {
        emotes: Some(access),
        ..
    } = bob
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        panic!("no emote access in Authenticated")
    };
    bob.expect(
        "the list on join",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if emotes.is_empty()),
    )
    .await;
    let png = b"\x89PNG\r\n\x1a\nthe relay never decodes this".to_vec();
    let emote = Emote {
        name: "pog".into(),
        hash: Sha256::digest(&png).into(),
        sticker: false,
        pack: String::new(),
        len: png.len() as u32,
        w: 64,
        h: 32,
    };
    let path = format!("/e/v1/{}", hex(&emote.hash));

    bob.send(&ClientMessage::EmoteAdd {
        emote: emote.clone(),
    })
    .await;
    bob.expect("EmoteError", |m| {
        matches!(m, ServerMessage::EmoteError { .. })
    })
    .await;

    admin
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    admin
        .expect("AdminStatus", |m| {
            matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
        })
        .await;
    admin
        .send(&ClientMessage::EmoteAdd {
            emote: emote.clone(),
        })
        .await;
    let ServerMessage::EmoteTicket { ticket, .. } = admin
        .expect("EmoteTicket", |m| {
            matches!(m, ServerMessage::EmoteTicket { .. })
        })
        .await
    else {
        unreachable!()
    };
    let auth = format!("Bearer {ticket}");
    let put = crate::files::http(
        &state,
        HERE,
        "PUT",
        &path,
        Some(&auth),
        None,
        Bytes::from(png.clone()),
    )
    .await;
    assert_eq!(put.status, 201);
    let want = vec![emote.clone()];
    bob.expect(
        "the new list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if *emotes == want),
    )
    .await;
    let auth = format!("Bearer {}", access.token.0);
    let got = crate::files::http(&state, HERE, "GET", &path, Some(&auth), None, Bytes::new()).await;
    assert_eq!((got.status, &got.body[..]), (200, &png[..]));

    // A rename: the same file under a new name, no upload
    let renamed = Emote {
        name: "poggers".into(),
        ..emote.clone()
    };
    admin
        .send(&ClientMessage::EmoteRename {
            from: "pog".into(),
            to: "poggers".into(),
        })
        .await;
    let want = vec![renamed.clone()];
    bob.expect(
        "the renamed list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if *emotes == want),
    )
    .await;

    // v15: many at once, one list each
    admin
        .send(&ClientMessage::EmoteMove {
            names: vec!["poggers".into()],
            pack: Some("Cats".into()),
            sticker: Some(true),
        })
        .await;
    let want = vec![Emote {
        pack: "Cats".into(),
        sticker: true,
        ..renamed
    }];
    bob.expect(
        "the moved list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if *emotes == want),
    )
    .await;
    admin
        .send(&ClientMessage::EmoteRemove {
            names: vec!["poggers".into(), "nope".into()],
        })
        .await;
    admin
        .expect(
            "the unknown name, said",
            |m| matches!(m, ServerMessage::EmoteError { reason, .. } if reason.contains(":nope:")),
        )
        .await;
    bob.expect(
        "the emptied list",
        |m| matches!(m, ServerMessage::EmoteList { emotes, .. } if emotes.is_empty()),
    )
    .await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_file_in_a_direct_conversation_is_for_its_two_parties() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let mut carol = connect(&state, "carol", HERE).await;
    let id = |name: &str| *state.username_to_session.get(name).unwrap();
    let (alice_id, bob_id) = (id("alice"), id("bob"));
    let (bytes, hash) = blob(3000, 3);

    alice
        .send(&ClientMessage::FileUpload {
            conv: FileConv::Direct(bob_id),
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);

    // Bob names the same conversation from his end
    bob.send(&ClientMessage::FileFetch {
        conv: FileConv::Direct(alice_id),
        hash,
    })
    .await;
    ready(&mut bob).await;
    // Carol's conversation with Alice is another one: the file is sought
    // there, and Alice's app answers only for a message there that names it
    carol
        .send(&ClientMessage::FileFetch {
            conv: FileConv::Direct(alice_id),
            hash,
        })
        .await;
    carol
        .expect("FileSeeking", |m| {
            matches!(m, ServerMessage::FileSeeking { .. })
        })
        .await;
    let carol_id = id("carol");
    alice
            .expect("FileWanted in carol's conversation", |m| {
                matches!(m, ServerMessage::FileWanted { conv: FileConv::Direct(who), .. } if *who == carol_id)
            })
            .await;
    // Nobody has a conversation with themselves
    alice
        .send(&ClientMessage::FileFetch {
            conv: FileConv::Direct(alice_id),
            hash,
        })
        .await;
    refused(&mut alice).await;
}

/// The blob has gone: the channel's other members are asked, without a
/// word about who asked; the one who has it uploads it again, and the
/// asker is served.
#[tokio::test]
async fn a_member_who_has_the_file_brings_it_back() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 4);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    put_blob(&state, &hash, &ticket, &bytes).await;
    alice
        .expect("FileStored", |m| {
            matches!(m, ServerMessage::FileStored { .. })
        })
        .await;
    // Long enough later for the blob to have gone
    let store = state.files.clone().unwrap();
    crate::files::deliver(
        &state,
        store.sweep(Instant::now() + Duration::from_secs(25 * 3600)),
    )
    .await;

    bob.send(&ClientMessage::FileFetch { conv, hash }).await;
    bob.expect("FileSeeking", |m| {
        matches!(m, ServerMessage::FileSeeking { .. })
    })
    .await;
    let wanted = alice
        .expect("FileWanted", |m| {
            matches!(m, ServerMessage::FileWanted { .. })
        })
        .await;
    assert!(matches!(
        wanted,
        ServerMessage::FileWanted { conv: FileConv::Channel(c), hash: h } if c == channel && h == hash
    ));
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);
    let (ticket, _) = ready(&mut bob).await;
    assert_eq!(get_blob(&state, &hash, &ticket).await.1, Bytes::from(bytes));
}

/// An uploader who leaves hands the upload to the next member with it.
#[tokio::test]
async fn an_upload_left_behind_passes_to_the_next_member() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 5);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    upload_ready(&mut alice).await;
    bob.send(&ClientMessage::FileUpload {
        conv,
        size: 3000,
        hash,
    })
    .await;
    // A session's messages are handled in order: past the Pong, Bob is
    // queued behind Alice. Then Alice goes.
    bob.send(&ClientMessage::Ping { timestamp: 7 }).await;
    bob.expect("Pong", |m| {
        matches!(m, ServerMessage::Pong { timestamp: 7 })
    })
    .await;
    drop(alice);
    let ticket = upload_ready(&mut bob).await;
    assert_eq!(put_blob(&state, &hash, &ticket, &bytes).await, 201);
    bob.expect("FileStored", |m| {
        matches!(m, ServerMessage::FileStored { .. })
    })
    .await;
}

#[tokio::test]
async fn a_cancel_spends_the_ticket() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 6);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    alice.send(&ClientMessage::FileCancel { hash }).await;
    tokio::time::timeout(HANG, async {
        while put_blob(&state, &hash, &ticket, &bytes).await != 401 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the ticket is spent");
}

/// A kept conversation is between two accounts that exist: a made-up
/// one is refused, and so is a guest naming one.
#[tokio::test]
async fn a_file_for_an_away_account_needs_a_real_account() {
    let dir = crate::files::test_support::TempDir::new();
    let files = crate::files::test_support::config_in(&dir);
    let (state, _db) = relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        s.files = Some(Arc::new(crate::files::FileStore::open(&files).unwrap()));
    })
    .await;
    let (mut alice, _) = register(&state, "alice").await;
    let (away, bob) = register(&state, "bob").await;
    drop(away);
    let (_, hash) = blob(3000, 8);
    alice
        .send(&ClientMessage::FileUpload {
            conv: FileConv::Account([0x42; 16]),
            size: 3000,
            hash,
        })
        .await;
    refused(&mut alice).await;
    alice
        .send(&ClientMessage::FileUpload {
            conv: FileConv::Account(bob.id),
            size: 3000,
            hash,
        })
        .await;
    upload_ready(&mut alice).await;

    let mut guest = connect(&state, "dave#1234", HERE).await;
    guest
        .send(&ClientMessage::FileFetch {
            conv: FileConv::Account(bob.id),
            hash,
        })
        .await;
    refused(&mut guest).await;
}

/// Asking for a blob that has gone reaches the channel's other members,
/// and nobody outside it.
#[tokio::test]
async fn only_members_are_asked_for_a_file() {
    let (state, _dir) = state_with_files(|_| {});
    let mut alice = connect(&state, "alice", HERE).await;
    let mut bob = connect(&state, "bob", HERE).await;
    let mut carol = connect(&state, "carol", HERE).await;
    let channel = text_channel_with_two(&mut alice, &mut bob, "files").await;
    let conv = FileConv::Channel(channel);
    let (bytes, hash) = blob(3000, 9);
    alice
        .send(&ClientMessage::FileUpload {
            conv,
            size: 3000,
            hash,
        })
        .await;
    let ticket = upload_ready(&mut alice).await;
    put_blob(&state, &hash, &ticket, &bytes).await;
    let store = state.files.clone().unwrap();
    crate::files::deliver(
        &state,
        store.sweep(Instant::now() + Duration::from_secs(25 * 3600)),
    )
    .await;
    bob.send(&ClientMessage::FileFetch { conv, hash }).await;
    bob.expect("FileSeeking", |m| {
        matches!(m, ServerMessage::FileSeeking { .. })
    })
    .await;
    alice
        .expect("FileWanted", |m| {
            matches!(m, ServerMessage::FileWanted { .. })
        })
        .await;
    // Carol's connection is in order: past her Pong, any FileWanted for
    // her would have arrived
    carol.send(&ClientMessage::Ping { timestamp: 9 }).await;
    loop {
        match carol.next().await {
            Some(ServerMessage::Pong { timestamp: 9 }) => break,
            Some(ServerMessage::FileWanted { .. }) => panic!("a non-member was asked"),
            Some(_) => {}
            None => panic!("carol's connection closed"),
        }
    }
}

// ── Groups, gates and the admin pages (1.7) ──────────────────────────────

use l4f_accounts::model::AccountId;
use voipc_protocol::messages::{AdminOp, AdminReply};

/// A group of the relay's, made from the shell.
async fn group(state: &ServerState, name: &str, badge: Option<&str>, scopes: &[&str]) {
    let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
    state
        .accounts
        .as_ref()
        .unwrap()
        .store()
        .create_role_with_scopes(name, "", badge, &scopes)
        .await
        .unwrap();
}

/// Gives (or takes) `group` from the shell, and has the relay see it now.
async fn give(state: &Arc<ServerState>, account: [u8; 16], group: &str, on: bool) {
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    let id = AccountId(account);
    if on {
        relay
            .accounts
            .grant_role_as_host(&ctx, id, group)
            .await
            .unwrap();
    } else {
        relay
            .accounts
            .revoke_role_as_host(&ctx, id, group)
            .await
            .unwrap();
    }
    let sid = *state.account_sessions.get(&account).unwrap();
    crate::accounts::refresh(state, &relay, sid, id)
        .await
        .unwrap();
}

/// An admin with codes on, and its authenticator's secret.
async fn admin_account(state: &Arc<ServerState>, name: &str) -> (Client, AccountInfo, Vec<u8>) {
    let (mut c, info) = register(state, name).await;
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, AccountId(info.id), "admin")
        .await
        .unwrap();
    let secret = totp_on(&mut c).await;
    c.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    (c, info, secret)
}

fn admin_op(op: AdminOp, code: Option<String>) -> ClientMessage {
    ClientMessage::Account(AccountRequest::Admin { op, code })
}

fn admin_answer(m: &ServerMessage) -> bool {
    match m {
        ServerMessage::Account(AccountReply::Admin(_)) => true,
        ServerMessage::Account(AccountReply::Error { request, .. }) => request == "Admin",
        _ => false,
    }
}

async fn create(c: &mut Client, name: &str, text: bool) -> ChannelId {
    c.send(&ClientMessage::CreateChannel {
        name: name.into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: false,
        text,
    })
    .await;
    let ServerMessage::ChannelCreated { channel } = c
        .expect(
            "ChannelCreated",
            |m| matches!(m, ServerMessage::ChannelCreated { channel } if channel.name == name),
        )
        .await
    else {
        unreachable!()
    };
    channel.channel_id
}

/// A gate that takes someone's speech stops their share and tells them: their
/// app would otherwise go on capturing for nobody. What they watch goes on.
#[tokio::test]
async fn a_sharer_who_loses_speech_is_told() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "leads", Some("lead"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, ci) = register(&state, "cat").await;
    give(&state, bi.id, "leads", true).await;
    give(&state, ci.id, "leads", true).await;
    let deck = create(&mut ann, "deck", false).await;
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: Vec::new(),
                speakers: vec!["leads".into()],
            },
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    let share = ClientMessage::StartScreenShare {
        source: "portal".into(),
        resolution: 720,
        codec: VideoCodec::Vp9,
    };
    for c in [&mut bob, &mut cat] {
        c.send(&ClientMessage::JoinChannel {
            channel_id: deck,
            password: None,
        })
        .await;
        c.expect(
            "UserList",
            |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == deck),
        )
        .await;
        c.send(&share).await;
        c.expect("ScreenShareStarted", |m| {
            matches!(m, ServerMessage::ScreenShareStarted { .. })
        })
        .await;
    }
    let bob_sid = *state.account_sessions.get(&bi.id).unwrap();
    let cat_uid = state
        .sessions
        .get(state.account_sessions.get(&ci.id).unwrap().value())
        .unwrap()
        .user_id;
    bob.send(&ClientMessage::WatchScreenShare {
        sharer_user_id: cat_uid,
    })
    .await;
    bob.expect("watching cat", |m| {
        matches!(m, ServerMessage::WatchingScreenShare { .. })
    })
    .await;
    assert!(state.sessions.get(&bob_sid).unwrap().is_screen_sharing);

    give(&state, bi.id, "leads", false).await;
    bob.expect("ScreenShareError", |m| {
        matches!(m, ServerMessage::ScreenShareError { .. })
    })
    .await;
    let s = state.sessions.get(&bob_sid).unwrap();
    assert!(!s.is_screen_sharing);
    assert_eq!(s.watching_screenshare, Some(cat_uid));
}

#[tokio::test]
async fn a_gate_hides_its_channel_and_lets_only_its_speakers_speak() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    group(&state, "leads", Some("lead"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, _) = register(&state, "cat").await;
    let mut dan = connect(&state, "dan#1234", "203.0.113.4".parse().unwrap()).await;
    give(&state, bi.id, "crew", true).await;
    let deck = create(&mut ann, "deck", false).await;

    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: vec!["crew".into()],
                speakers: vec!["leads".into()],
            },
        },
        None,
    ))
    .await;
    let r = ann.expect("Gate", admin_answer).await;
    assert!(
        matches!(&r, ServerMessage::Account(AccountReply::Admin(AdminReply::Gate { gate, groups, .. }))
            if gate.groups == ["crew"] && groups.iter().any(|g| g == "leads")),
        "{r:?}"
    );
    // Outside the crew it goes, for an account and a guest alike
    let gone = |m: &ServerMessage| matches!(m, ServerMessage::ChannelDeleted { channel_id } if *channel_id == deck);
    cat.expect("ChannelDeleted", gone).await;
    dan.expect("ChannelDeleted", gone).await;
    cat.send(&ClientMessage::JoinChannel {
        channel_id: deck,
        password: None,
    })
    .await;
    let ServerMessage::ChannelError { reason } = cat
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("does not exist"), "{reason}");
    cat.send(&ClientMessage::RequestChannelUsers { channel_id: deck })
        .await;
    cat.expect("an empty preview", |m| {
        matches!(m, ServerMessage::ChannelUsers { channel_id, users } if *channel_id == deck && users.is_empty())
    })
    .await;
    cat.send(&ClientMessage::RequestChannelList).await;
    let ServerMessage::ChannelList { channels } = cat
        .expect("ChannelList", |m| {
            matches!(m, ServerMessage::ChannelList { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(channels.iter().all(|c| c.channel_id != deck));

    // In the crew: in, but only to listen
    bob.send(&ClientMessage::JoinChannel {
        channel_id: deck,
        password: None,
    })
    .await;
    bob.expect(
        "ListenOnly",
        |m| matches!(m, ServerMessage::ListenOnly { channel_id, on: true } if *channel_id == deck),
    )
    .await;
    ann.expect(
        "UserJoined",
        |m| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == deck),
    )
    .await;
    // An outsider is not even told the count moved
    cat.send(&ClientMessage::Ping { timestamp: 99 }).await;
    loop {
        match cat.next().await.unwrap() {
            ServerMessage::Pong { timestamp: 99 } => break,
            ServerMessage::UserJoined { user } => assert_ne!(user.channel_id, deck),
            _ => {}
        }
    }
    let bob_sid = *state.account_sessions.get(&bi.id).unwrap();
    let bob_uid = state.sessions.get(&bob_sid).unwrap().user_id;
    let err = state
        .post_rules(bob_sid, bob_uid, deck, crate::state::PostStamp::Kept)
        .await
        .unwrap_err();
    assert!(err.contains("only read"), "{err}");

    // A lead speaks, and the room sees the badge
    give(&state, bi.id, "leads", true).await;
    bob.expect(
        "ListenOnly off",
        |m| matches!(m, ServerMessage::ListenOnly { channel_id, on: false } if *channel_id == deck),
    )
    .await;
    assert!(state
        .post_rules(bob_sid, bob_uid, deck, crate::state::PostStamp::Live)
        .await
        .is_ok());
    ann.expect(
        "UserUpdated",
        |m| matches!(m, ServerMessage::UserUpdated { user } if user.badges == ["lead"]),
    )
    .await;

    // Out of the crew, out of the channel, and still signed in
    give(&state, bi.id, "crew", false).await;
    bob.expect("ChannelDeleted", gone).await;
    assert!(!state.channels.read().await[&deck]
        .members
        .contains(&bob_uid));
    assert!(
        state.sessions.contains_key(&bob_sid),
        "a group without privileges signs nobody out"
    );
}

#[tokio::test]
async fn admin_steps_that_hand_out_power_ask_for_a_fresh_code() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, _) = register(&state, "cat").await;
    let save = |name: &str, badge: &str, scopes: &[&str]| AdminOp::GroupSave {
        create: true,
        group: GroupInfo {
            name: name.into(),
            description: String::new(),
            badge: badge.into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            builtin: false,
        },
    };
    let error = |m: &ServerMessage| matches!(m, ServerMessage::Account(AccountReply::Error { .. }));

    ann.send(&admin_op(save("vip", "VIP", &["voipc:kick"]), None))
        .await;
    assert!(matches!(
        ann.expect("StepUp", admin_answer).await,
        ServerMessage::Account(AccountReply::Admin(AdminReply::StepUp))
    ));
    ann.send(&admin_op(
        save("vip", "VIP", &["voipc:kick"]),
        Some("000000".into()),
    ))
    .await;
    assert!(error(&ann.expect("a wrong code", admin_answer).await));
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    ann.send(&admin_op(save("vip", "VIP", &["voipc:kick"]), Some(code)))
        .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Groups { groups })) =
        ann.expect("Groups", admin_answer).await
    else {
        panic!("the group is made")
    };
    assert!(groups
        .iter()
        .any(|g| g.name == "vip" && g.scopes == ["voipc:kick"] && g.badge == "VIP"));
    // The code holds for ten minutes
    ann.send(&admin_op(save("fans", "fan", &[]), None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Groups { groups })) =
        ann.expect("Groups", admin_answer).await
    else {
        panic!("no second code")
    };
    assert!(groups.iter().any(|g| g.name == "fans"));

    ann.send(&admin_op(
        AdminOp::Users {
            search: "bo".into(),
            offset: 0,
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Users { users, total, .. })) =
        ann.expect("Users", admin_answer).await
    else {
        panic!("Users")
    };
    assert_eq!((total, users[0].name.as_str()), (1, "bob"));

    // A group without privileges counts at once, badge and all
    ann.send(&admin_op(
        AdminOp::Grant {
            id: bi.id,
            group: "fans".into(),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::User { groups, .. })) =
        ann.expect("User", admin_answer).await
    else {
        panic!("User")
    };
    assert!(groups.contains(&"fans".to_string()));
    let bob_sid = *state.account_sessions.get(&bi.id).unwrap();
    let badges = |state: &ServerState| {
        state
            .sessions
            .get(&bob_sid)
            .unwrap()
            .account
            .as_ref()
            .unwrap()
            .standing
            .badges
            .clone()
    };
    assert_eq!(badges(&state), ["fan"]);
    // One with privileges waits for codes, and does not show yet
    ann.send(&admin_op(
        AdminOp::Grant {
            id: bi.id,
            group: "vip".into(),
        },
        None,
    ))
    .await;
    ann.expect("User", admin_answer).await;
    bob.expect(
        "Info",
        |m| matches!(m, ServerMessage::Account(AccountReply::Info(i)) if i.needs_2fa),
    )
    .await;
    assert_eq!(badges(&state), ["fan"]);
    ann.send(&admin_op(AdminOp::User { id: bi.id }, None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::User { audit, .. })) =
        ann.expect("User", admin_answer).await
    else {
        panic!("User")
    };
    assert!(
        audit
            .iter()
            .any(|e| e.event == "role_grant" && e.actor.as_deref() == Some("ann")),
        "{audit:?}"
    );
    ann.send(&admin_op(
        AdminOp::GroupMembers {
            name: "fans".into(),
            offset: 0,
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Members { users, total, .. })) =
        ann.expect("Members", admin_answer).await
    else {
        panic!("Members")
    };
    assert_eq!((total, users[0].name.as_str()), (1, "bob"));

    // A group a gate names stays
    let club = create(&mut ann, "club", false).await;
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: club,
            gate: ChannelGate {
                groups: vec!["fans".into()],
                speakers: vec![],
            },
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    ann.send(&admin_op(
        AdminOp::GroupDelete {
            name: "fans".into(),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        ann.expect("refused", admin_answer).await
    else {
        panic!("refused")
    };
    assert!(reason.contains("Change that channel first"), "{reason}");

    // Taking away privileges signs the account out
    ann.send(&admin_op(
        AdminOp::Revoke {
            id: bi.id,
            group: "vip".into(),
        },
        None,
    ))
    .await;
    bob.expect("Disconnected", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    ann.expect("User", admin_answer).await;

    // Nobody else reads the user list
    cat.send(&admin_op(
        AdminOp::Users {
            search: String::new(),
            offset: 0,
        },
        None,
    ))
    .await;
    assert!(error(&cat.expect("refused", admin_answer).await));

    // Invites: made, listed, revoked
    ann.send(&admin_op(
        AdminOp::InviteNew {
            name: None,
            days: 7,
        },
        None,
    ))
    .await;
    let r = ann.expect("InviteCode", admin_answer).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::InviteCode { code })) = r else {
        panic!("InviteCode: {r:?}")
    };
    assert!(!code.is_empty());
    ann.send(&admin_op(AdminOp::Invites, None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Invites { invites })) =
        ann.expect("Invites", admin_answer).await
    else {
        panic!("Invites")
    };
    assert_eq!(invites.len(), 1);
    assert_eq!(invites[0].created_by.as_deref(), Some("ann"));
    let id = invites[0].id.clone();
    ann.send(&admin_op(AdminOp::InviteRevoke { id: id.clone() }, None))
        .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Invites { invites })) =
        ann.expect("Invites", admin_answer).await
    else {
        panic!("Invites")
    };
    assert!(invites.iter().all(|i| i.id != id));
}

#[tokio::test]
async fn a_channel_editor_reaches_only_channels_it_may_see() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "staff", None, &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut eve, ei) = register(&state, "eve").await;
    let eve_sid = *state.account_sessions.get(&ei.id).unwrap();
    grant(&state, eve_sid, &["voipc:channels"]);
    let room = create(&mut ann, "staffroom", false).await;
    let gate = |groups: &[&str]| ChannelGate {
        groups: groups.iter().map(|g| g.to_string()).collect(),
        speakers: vec![],
    };
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&["staff"]),
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    // Too long or naming no real group, the same: those answers would say the channel is there
    let long: Vec<String> = (0..17).map(|i| format!("g{i}")).collect();
    let too_long = ChannelGate {
        groups: long,
        speakers: vec![],
    };
    for op in [
        AdminOp::GateGet { channel_id: room },
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&[]),
        },
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&["no-such-group"]),
        },
        AdminOp::GateSet {
            channel_id: room,
            gate: too_long.clone(),
        },
        AdminOp::GateSet {
            channel_id: 99_999,
            gate: gate(&["no-such-group"]),
        },
        AdminOp::GateSet {
            channel_id: 99_999,
            gate: too_long.clone(),
        },
    ] {
        eve.send(&admin_op(op, None)).await;
        let ServerMessage::Account(AccountReply::Error { reason, .. }) =
            eve.expect("refused", admin_answer).await
        else {
            panic!("refused")
        };
        assert!(reason.contains("does not exist"), "{reason}");
    }
    assert_eq!(state.channels.read().await[&room].gate.groups, ["staff"]);
    // The control: who passes hears why
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&["no-such-group"]),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        ann.expect("refused", admin_answer).await
    else {
        panic!("refused")
    };
    assert_eq!(reason, "There is no group named no-such-group.");
    // Nor shuts itself out of one it may
    let open = create(&mut eve, "lobby2", false).await;
    eve.send(&admin_op(
        AdminOp::GateSet {
            channel_id: open,
            gate: gate(&["staff"]),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        eve.expect("refused", admin_answer).await
    else {
        panic!("refused")
    };
    assert!(reason.contains("shut you out"), "{reason}");
}

#[tokio::test]
async fn a_persistent_channels_gate_outlives_a_restart() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    crate::state::test_support::put_in_channel(&state, 7, &[]).await;
    state.channels.write().await.get_mut(&7).unwrap().gate_key = "c:feedfeed".into();
    let set = |groups: Vec<String>| {
        admin_op(
            AdminOp::GateSet {
                channel_id: 7,
                gate: ChannelGate {
                    groups,
                    speakers: vec![],
                },
            },
            None,
        )
    };
    ann.send(&set(vec!["crew".into()])).await;
    ann.expect("Gate", admin_answer).await;
    let relay = state.accounts.clone().unwrap();
    assert_eq!(
        relay.gates().await.unwrap(),
        [(
            "c:feedfeed".to_string(),
            ChannelGate {
                groups: vec!["crew".into()],
                speakers: vec![]
            }
        )]
    );
    state.channels.write().await.get_mut(&7).unwrap().gate = ChannelGate::default();
    crate::gates::load(&state).await.unwrap();
    assert_eq!(state.channels.read().await[&7].gate.groups, ["crew"]);
    // An open gate keeps no row
    ann.send(&set(vec![])).await;
    ann.expect("Gate", admin_answer).await;
    assert!(relay.gates().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_gated_channels_log_keeps_only_who_passes() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    let (_cat, ci) = register(&state, "cat").await;
    give(&state, bi.id, "crew", true).await;
    let relay = state.accounts.clone().unwrap();
    for a in [bi.id, ci.id] {
        crate::accounts::raw(
            &relay,
            &format!(
                "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{}', 1)",
                hex::encode(a)
            ),
        )
        .await
        .unwrap();
    }
    relay
        .prune_gated(&[("c:aa".into(), vec!["crew".into()])])
        .await;
    let count = |sql: String| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, &sql).await.unwrap() }
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM voipc_members WHERE conv = 'c:aa'".into()).await,
        1
    );
    assert_eq!(
        count(format!(
            "SELECT COUNT(*) FROM voipc_members WHERE account = X'{}'",
            hex::encode(bi.id)
        ))
        .await,
        1,
        "the one in the crew stays"
    );
}

/// The same people sit in every gated log: a pass decides each account once, and keeps it to
/// each log's own groups (W2-1).
#[tokio::test]
async fn a_pass_decides_each_account_once_however_many_logs_it_sits_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    group(&state, "band", None, &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    let (_cat, ci) = register(&state, "cat").await;
    let (_dan, di) = register(&state, "dan").await;
    give(&state, bi.id, "crew", true).await;
    give(&state, ci.id, "band", true).await;
    let relay = state.accounts.clone().unwrap();
    for conv in ["c:aa", "c:bb", "c:cc"] {
        for a in [bi.id, ci.id, di.id] {
            seat_in_log(&relay, conv, a).await;
        }
    }
    let seated = async |conv: &str| {
        let mut who = Vec::new();
        for (name, id) in [("bob", bi.id), ("cat", ci.id), ("dan", di.id)] {
            let n = crate::accounts::raw(
                &relay,
                &format!(
                    "SELECT COUNT(*) FROM voipc_members WHERE conv = '{conv}' AND account = X'{}'",
                    hex::encode(id)
                ),
            )
            .await
            .unwrap();
            if n == 1 {
                who.push(name);
            }
        }
        who
    };
    let gated = |groups: &[&str]| groups.iter().map(|g| g.to_string()).collect::<Vec<_>>();
    relay
        .prune_gated(&[
            ("c:aa".into(), gated(&["crew"])),
            ("c:bb".into(), gated(&["band"])),
            ("c:cc".into(), gated(&["band", "crew"])),
        ])
        .await;
    assert_eq!(seated("c:aa").await, ["bob"]);
    assert_eq!(seated("c:bb").await, ["cat"]);
    assert_eq!(seated("c:cc").await, ["bob", "cat"]);
    // The next pass reads again
    give(&state, bi.id, "crew", false).await;
    relay
        .prune_gated(&[("c:cc".into(), gated(&["band", "crew"]))])
        .await;
    assert_eq!(seated("c:cc").await, ["cat"]);
}

async fn seat_in_log(relay: &crate::accounts::Relay, conv: &str, account: [u8; 16]) {
    crate::accounts::raw(
        relay,
        &format!(
            "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('{conv}', X'{}', 1)",
            hex::encode(account)
        ),
    )
    .await
    .unwrap();
}

/// A channel 7 with a kept log and a gate.
async fn gated_log(state: &ServerState, conv: &str, groups: &[&str]) {
    crate::state::test_support::put_in_channel(state, 7, &[]).await;
    let mut channels = state.channels.write().await;
    let c = channels.get_mut(&7).unwrap();
    c.log_conv = conv.into();
    c.gate.groups = groups.iter().map(|g| g.to_string()).collect();
}

/// An admin's group change does not wait in its own frame for a pass over the whole relay,
/// and an ask while one runs is not lost.
#[tokio::test]
async fn a_pass_runs_beside_the_frame_that_asked_one_at_a_time() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (_cat, ci) = register(&state, "cat").await;
    let relay = state.accounts.clone().unwrap();
    gated_log(&state, "c:aa", &["crew"]).await;
    let seats = async || {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap()
    };
    async fn until_empty(relay: &crate::accounts::Relay) {
        for _ in 0..500 {
            let left = crate::accounts::raw(relay, "SELECT COUNT(*) FROM voipc_members")
                .await
                .unwrap();
            if left == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the pass never came");
    }
    seat_in_log(&relay, "c:aa", ci.id).await;
    // The channel map held: a pass cannot start, and whoever asked goes on all the same
    let held = state.channels.write().await;
    crate::gates::prune_soon(&state);
    tokio::task::yield_now().await;
    crate::gates::prune_soon(&state);
    assert_eq!(seats().await, 1);
    drop(held);
    until_empty(&relay).await;

    // And it ended, so a later ask runs too
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    seat_in_log(&relay, "c:aa", ci.id).await;
    crate::gates::prune_soon(&state);
    until_empty(&relay).await;
}

/// A group taken from the shell while they are away, and they are back before the hourly
/// pass: a seat is all a read of the log asks for, so it goes as they sign in.
#[tokio::test]
async fn someone_back_before_the_pass_is_out_of_a_gate_they_lost_away() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "crew", true).await;
    let relay = state.accounts.clone().unwrap();
    gated_log(&state, "c:aa", &["crew"]).await;
    seat_in_log(&relay, "c:aa", bi.id).await;
    let seats = async || {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap()
    };
    let away = async |c: Client| {
        drop(c);
        for _ in 0..500 {
            if !state.account_sessions.contains_key(&bi.id) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("still connected");
    };
    away(bob).await;

    // Still in the group: the seat stays
    let mut c = login(&state, "bob", &IDENTITY, false).await;
    c.expect("Authenticated", |m| {
        matches!(m, ServerMessage::Authenticated { .. })
    })
    .await;
    assert_eq!(seats().await, 1);
    away(c).await;

    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .revoke_role_as_host(&ctx, AccountId(bi.id), "crew")
        .await
        .unwrap();
    assert_eq!(seats().await, 1, "nothing has looked yet");
    let mut c = login(&state, "bob", &IDENTITY, false).await;
    c.expect("Authenticated", |m| {
        matches!(m, ServerMessage::Authenticated { .. })
    })
    .await;
    assert_eq!(seats().await, 0);
}

/// Eviction goes by the channels someone is in. A seat in the log of one they are not in
/// goes with the same change.
#[tokio::test]
async fn a_lost_group_takes_the_seat_of_a_channel_they_were_not_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "crew", true).await;
    let relay = state.accounts.clone().unwrap();
    gated_log(&state, "c:aa", &["crew"]).await;
    seat_in_log(&relay, "c:aa", bi.id).await;
    give(&state, bi.id, "crew", false).await;
    assert_eq!(
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn a_group_given_from_the_shell_reaches_the_connection_at_the_next_check() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", Some("crew"), &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, AccountId(bi.id), "crew")
        .await
        .unwrap();
    let sid = *state.account_sessions.get(&bi.id).unwrap();
    let groups = |state: &ServerState| {
        state
            .sessions
            .get(&sid)
            .unwrap()
            .account
            .as_ref()
            .unwrap()
            .standing
            .groups
            .clone()
    };
    assert!(!groups(&state).contains(&"crew".to_string()));
    // No scope moved: only the standing tells the check something changed
    crate::accounts::revalidate(&state).await;
    assert!(groups(&state).contains(&"crew".to_string()));
}

// ── Sign-in with a provider ──────────────────────────────────────────────

mod providers;

// ── Channels made in the app, and where channels sit ─────────────────────

mod layouts;

/// Group colours and order (1.9).
mod group_styles;

/// Display names and pictures (1.9).
mod profiles;

/// What the review of 1.9's layouts found.
mod layout_limits;

/// The slower of two reads of an account's scopes must not undo the newer one: a
/// grant at the moment codes go on came out with no privilege at all, until the next
/// pass of `revalidate`.
#[tokio::test]
async fn a_slower_read_of_an_accounts_scopes_does_not_undo_a_newer_one() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "keepers", None, &["roles:admin"]).await;
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    let relay = state.accounts.clone().unwrap();
    let sid = *state.account_sessions.get(&ki.id).unwrap();
    let scopes_now = || {
        state
            .sessions
            .get(&sid)
            .and_then(|s| s.account.as_ref().map(|a| a.scopes.clone()))
            .unwrap()
    };
    let kim_user = relay
        .store()
        .user_by_id(AccountId(ki.id))
        .await
        .unwrap()
        .unwrap();

    // Started first, and it read before the grant
    let slow = crate::accounts::scope_read(&state, sid);
    let stale = relay.accounts.effective_scopes(&kim_user).await.unwrap();
    assert!(!stale.contains(&"roles:admin".to_string()));

    give(&state, ki.id, "keepers", true).await;
    assert!(
        scopes_now().contains(&"roles:admin".to_string()),
        "the grant"
    );

    // Finishes last
    crate::accounts::apply_scopes(&state, &relay, sid, kim_user.clone(), stale.clone(), slow)
        .await
        .unwrap();
    assert!(
        scopes_now().contains(&"roles:admin".to_string()),
        "the older answer is dropped"
    );

    // A read that wrote nothing cancels nothing: `revalidate` starts one for every
    // session on its round, and most find nothing to do
    let quiet = crate::accounts::scope_read(&state, sid);
    let _ = crate::accounts::scope_read(&state, sid);
    crate::accounts::apply_scopes(&state, &relay, sid, kim_user.clone(), scopes_now(), quiet)
        .await
        .unwrap();
    assert!(scopes_now().contains(&"roles:admin".to_string()));

    // The latest read does count, whatever it says
    let last = crate::accounts::scope_read(&state, sid);
    crate::accounts::apply_scopes(&state, &relay, sid, kim_user, stale, last)
        .await
        .unwrap();
    assert!(!scopes_now().contains(&"roles:admin".to_string()));
}

/// `@everyone`, `@here`, `@&badge`: who the relay says may use them (1.9).
mod mention_power;

/// Moderation and safety (1.10).
mod moderation;

/// Reusable invite links (1.9).
mod invite_links;

/// Mute, timeouts and the new-member wait (1.10).
mod restriction;

mod share_history;

/// Protocol 21's live path: being in a text channel is one frame, nobody is told, nobody holds
/// a key until somebody writes, and a post goes only to people its writer has keyed.
mod live_path;

/// The app's side of the live path (`voipc_crypto::ChannelKeying`), with real keys, against
/// the real relay: what an app does with each frame, and what comes of it at the other app.
mod live_keys;

/// Kept channel messages on chains and buckets: the relay's half. The rows are opaque here,
/// of the sizes `voipc_crypto::log` makes: what is tested is what the relay holds a writer
/// to and what it serves a reader. Opening them is `voipc_crypto::log`'s tests and `sync.rs`'s.
mod kept_chains;

/// W2-17: a deleted channel goes at once, its rows a batch at a time; a purge a stop cut
/// short is finished at the next start, and one whose channel is back stops and keeps its rows.
#[tokio::test]
async fn a_channel_purge_goes_in_batches_and_a_restart_finishes_it() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (reader_c, info) = register(&state, "owner").await;
    let relay = state.accounts.clone().unwrap();
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("SQLite"),
    };
    let count = |conv: &'static str| {
        let pool = pool.clone();
        async move {
            let mut n = 0i64;
            for t in ["voipc_log", "voipc_writers", "voipc_purging"] {
                n += sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                    "SELECT COUNT(*) FROM {t} WHERE conv = $1"
                )))
                .bind(conv)
                .fetch_one(&pool)
                .await
                .unwrap();
            }
            n += sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM voipc_chain_steps s JOIN voipc_chains c ON c.id = s.chain_id
                 JOIN voipc_writers w ON w.id = c.writer WHERE w.conv = $1",
            )
            .bind(conv)
            .fetch_one(&pool)
            .await
            .unwrap();
            n
        }
    };
    let fill = |conv: &'static str, rows: i64| {
        let (pool, owner) = (pool.clone(), info.id);
        async move {
            sqlx::query("INSERT INTO voipc_writers (conv, owner) VALUES ($1, $2)")
                .bind(conv)
                .bind(&owner[..])
                .execute(&pool)
                .await
                .unwrap();
            let writer: i64 = sqlx::query_scalar("SELECT id FROM voipc_writers WHERE conv = $1")
                .bind(conv)
                .fetch_one(&pool)
                .await
                .unwrap();
            for c in 0..rows / 100 {
                sqlx::query("INSERT INTO voipc_chains (writer, chain, top, self_wrap, created_at) VALUES ($1, $2, 99, x'00', 0)")
                    .bind(writer).bind(c).execute(&pool).await.unwrap();
                let id: i64 = sqlx::query_scalar(
                    "SELECT id FROM voipc_chains WHERE writer = $1 AND chain = $2",
                )
                .bind(writer)
                .bind(c)
                .fetch_one(&pool)
                .await
                .unwrap();
                for i in 0..100i16 {
                    sqlx::query("INSERT INTO voipc_chain_steps (chain_id, idx, sealed) VALUES ($1, $2, x'01')")
                        .bind(id).bind(i).execute(&pool).await.unwrap();
                }
            }
            for i in 0..rows {
                sqlx::query("INSERT INTO voipc_log (conv, sender, epoch, ct, server_at, keep_until) VALUES ($1, $2, 0, x'02', $3, 9999999999999)")
                    .bind(conv).bind(&owner[..]).bind(i).execute(&pool).await.unwrap();
            }
        }
    };
    // More than a batch of each, and another channel's rows beside them
    fill("c:gone", 4500).await;
    fill("c:stays", 300).await;
    relay.channel_purge("c:gone").await.unwrap();
    assert_eq!(
        count("c:gone").await,
        0,
        "every row, and the purge's own note"
    );
    assert_eq!(count("c:stays").await, 300 + 1 + 300);

    // Its readers are out with the channel, before the first row goes: nobody reads what is
    // left of it while the rows go
    fill("c:read", 300).await;
    sqlx::query("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:read', $1, 1)")
        .bind(&info.id[..])
        .execute(&pool)
        .await
        .unwrap();
    relay.purge_begin("c:read").await.unwrap();
    let members: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM voipc_members WHERE conv = 'c:read'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(members, 0);
    assert!(count("c:read").await > 300, "the rows are still to go");
    let mut reader = reader_c;
    reader
        .send(&ClientMessage::Account(AccountRequest::LogFetch {
            conv: "c:read".into(),
            after: 0,
        }))
        .await;
    let r = reader.expect("refused", |m| reply(m).is_some()).await;
    assert!(
        matches!(&r, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "LogFetch"),
        "{r:?}"
    );
    assert_eq!(relay.purge_unfinished().await.unwrap(), 1);
    assert_eq!(count("c:read").await, 0);

    // A stop after the channel went: its note and rows are there at the next start
    fill("c:cut", 2500).await;
    sqlx::query("INSERT INTO voipc_purging (conv, at) VALUES ('c:cut', 1)")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(relay.purge_unfinished().await.unwrap(), 1);
    assert_eq!(count("c:cut").await, 0);
    // A channel of that log back before the purge ran: what is there is its own
    fill("c:back", 200).await;
    sqlx::query("INSERT INTO voipc_purging (conv, at) VALUES ('c:back', 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO voipc_channels (conv, entry, position) VALUES ('c:back', '{}', 0)")
        .execute(&pool)
        .await
        .unwrap();
    relay.purge_unfinished().await.unwrap();
    assert_eq!(
        count("c:back").await,
        200 + 1 + 200,
        "kept, and the note gone"
    );
}

/// Round C measurement (W2-17), not a check: how long deleting a channel holding `N` kept posts
/// takes on SQLite, and how long another writer waits meanwhile. Run on a disk:
/// `TMPDIR=target/scratch/tmpdisk ROUND_C_N=100000 cargo test -p voipc-server --bin voipc-server
/// -- --ignored measure_channel_purge --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_channel_purge() {
    let n: i64 = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100_000);
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, info) = register(&state, "owner").await;
    let relay = state.accounts.clone().unwrap();
    let conv = "c:big";
    let filled = std::time::Instant::now();
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("INSERT INTO voipc_writers (conv, owner) VALUES ($1, $2)")
            .bind(conv)
            .bind(&info.id[..])
            .execute(&mut *tx)
            .await
            .unwrap();
        let writer: i64 = sqlx::query_scalar("SELECT id FROM voipc_writers WHERE conv = $1")
            .bind(conv)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // 200 steps a chain, as a chain's top allows
        let chains = n / 200 + 1;
        for c in 0..chains {
            sqlx::query("INSERT INTO voipc_chains (writer, chain, top, self_wrap, created_at) VALUES ($1, $2, 199, $3, 0)")
                .bind(writer).bind(c).bind(vec![1u8; 80]).execute(&mut *tx).await.unwrap();
        }
        let first: i64 = sqlx::query_scalar("SELECT MIN(id) FROM voipc_chains WHERE writer = $1")
            .bind(writer)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        for i in 0..n {
            sqlx::query(
                "INSERT INTO voipc_chain_steps (chain_id, idx, sealed) VALUES ($1, $2, $3)",
            )
            .bind(first + i / 200)
            .bind((i % 200) as i16)
            .bind(vec![7u8; 300])
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        // And as many rows kept before 1.11, in the old log
        for i in 0..n {
            sqlx::query("INSERT INTO voipc_log (conv, sender, epoch, ct, server_at, keep_until) VALUES ($1, $2, 0, $3, $4, 9999999999999)")
                .bind(conv).bind(&info.id[..]).bind(vec![9u8; 300]).bind(i)
                .execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    eprintln!("filled {n} steps + {n} old rows in {:?}", filled.elapsed());
    // Another writer, every 50 ms, as a sign-in or a post would be
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (pool, stop) = (pool.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            let mut failed = 0;
            let mut i = 0i64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                let r = sqlx::query("INSERT INTO voipc_log_floors (conv, floor) VALUES ($1, 0) ON CONFLICT (conv) DO UPDATE SET floor = excluded.floor")
                    .bind(format!("c:other{i}")).execute(&pool).await;
                if r.is_err() {
                    failed += 1;
                }
                worst = worst.max(t.elapsed());
                i += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            (worst, failed)
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    relay.channel_purge(conv).await.unwrap();
    let took = t.elapsed();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (worst, failed) = waits.await.unwrap();
    eprintln!("ROUND-C W2-17 n={n}: purge {took:?}; another writer waited at most {worst:?}, {failed} failed");
}

/// Round C measurement (W2-3), not a check: a tidy pass over `ROUND_C_N` archive rows with
/// `ROUND_C_W` delete wishes already done (what every later pass repeats), and how long another
/// writer waits meanwhile. `TMPDIR=target/scratch/tmpdisk ROUND_C_N=2000000 cargo test -p
/// voipc-server --bin voipc-server -- --ignored measure_archive_tidy --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_archive_tidy() {
    let n: i64 = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2_000_000);
    let w: i64 = std::env::var("ROUND_C_W")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("SQLite"),
    };
    let filled = std::time::Instant::now();
    {
        let mut tx = pool.begin().await.unwrap();
        for ch in 1..=4i64 {
            sqlx::query("INSERT INTO voipc_channels (conv, entry, position) VALUES ($1, '{}', 0)")
                .bind(format!("c:dc-{ch}"))
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let per = n / 4;
        for ch in 1..=4i64 {
            let mut i = 0;
            while i < per {
                let mut q = String::from("INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, import_id) VALUES ");
                let chunk = (per - i).min(500);
                for j in 0..chunk {
                    let id = 1_000_000 + ch * 10_000_000_000 + (i + j) * 1000;
                    if j > 0 {
                        q.push(',');
                    }
                    q.push_str(&format!("({ch}, 0, {id}, {}, 'name', 'some words of a message, as people write them', 1)", (i + j) % 997 + 1));
                }
                sqlx::query(sqlx::AssertSqlSafe(q))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                i += chunk;
            }
        }
        // Wishes whose rows are gone already: single messages by anyone, and spans by an author
        for k in 0..w {
            let id = 1_000_000 + 10_000_000_000 + k * 1000 + 1;
            sqlx::query("INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) VALUES (0, 1, $1, $1, TRUE, 0)")
                .bind(id).execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) VALUES (5000, 0, $1, $2, TRUE, 0)")
                .bind(id).bind(id + 500).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    eprintln!(
        "filled {n} rows, {} wishes in {:?}",
        2 * w,
        filled.elapsed()
    );
    for q in crate::accounts::archive::PLANNED {
        let plan: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {q}")))
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .bind(1i64)
                .fetch_all(&pool)
                .await
                .unwrap_or_default();
        eprintln!(
            "PLAN {}…\n  {}",
            &q[..60.min(q.len())],
            plan.iter()
                .map(|p| p.3.clone())
                .collect::<Vec<_>>()
                .join("\n  ")
        );
    }
    crate::accounts::archive::tidy(&state, &relay)
        .await
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (pool, stop) = (pool.clone(), stop.clone());
        tokio::spawn(async move {
            let (mut worst, mut failed, mut i) = (std::time::Duration::ZERO, 0, 0i64);
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                let r = sqlx::query("INSERT INTO voipc_log_floors (conv, floor) VALUES ($1, 0) ON CONFLICT (conv) DO UPDATE SET floor = excluded.floor")
                    .bind(format!("c:other{i}")).execute(&pool).await;
                if r.is_err() {
                    failed += 1;
                }
                worst = worst.max(t.elapsed());
                i += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            (worst, failed)
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    crate::accounts::archive::tidy(&state, &relay)
        .await
        .unwrap();
    let took = t.elapsed();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (worst, failed) = waits.await.unwrap();
    eprintln!("ROUND-C W2-3 n={n} wishes={}: a repeated pass {took:?}; another writer waited at most {worst:?}, {failed} failed", 2 * w);
}

/// Round C measurement (W2-1), not a check: a pass of `prune_logs` over `ROUND_C_G` gated logs
/// of 256 members each, every member another account, a quarter of them outside the gate.
/// `TMPDIR=$PWD/target/scratch/tmpdisk ROUND_C_G=50 cargo test -p voipc-server --bin
/// voipc-server -- --ignored measure_gate_pass --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_gate_pass() {
    let g: usize = std::env::var("ROUND_C_G")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let per = 256usize;
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let entries: Vec<_> = (0..g)
        .map(|i| crate::channels::ChannelEntry {
            name: format!("g{i}"),
            text: true,
            ..Default::default()
        })
        .collect();
    let mut state = ServerState::new(&config, ServerSettings::default(), entries, "t".into());
    state.accounts = Some(Arc::new(relay));
    let convs: Vec<String> = state
        .channels
        .get_mut()
        .values_mut()
        .filter(|c| !c.log_conv.is_empty())
        .map(|c| {
            c.gate.groups = vec!["crew".into()];
            c.log_conv.clone()
        })
        .collect();
    assert_eq!(convs.len(), g);
    let state = Arc::new(state);
    let relay = state.accounts.clone().unwrap();
    group(&state, "crew", Some("C"), &[]).await;
    group(&state, "other", Some("O"), &[]).await;
    let crew = relay
        .store()
        .role_by_name("crew")
        .await
        .unwrap()
        .unwrap()
        .id;
    let other = relay
        .store()
        .role_by_name("other")
        .await
        .unwrap()
        .unwrap()
        .id;
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    let filled = std::time::Instant::now();
    let mut outside = 0;
    for (ci, conv) in convs.iter().enumerate() {
        for m in 0..per {
            let id = l4f_accounts::model::AccountId::new();
            let new = l4f_accounts::model::NewUser {
                id,
                username: format!("u{ci}x{m}"),
                display_name: format!("u{ci}x{m}"),
                email_pending: None,
                password_hash: None,
                created_at: 0,
            };
            relay.store().create_user(&new, Some("user")).await.unwrap();
            relay.store().grant_role(id, other, None).await.unwrap();
            if m % 4 != 0 {
                relay.store().grant_role(id, crew, None).await.unwrap();
            } else {
                outside += 1;
            }
            sqlx::query("INSERT INTO voipc_members (conv, account, joined_at) VALUES ($1, $2, 0)")
                .bind(conv)
                .bind(&id.0[..])
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    eprintln!("filled {g} logs x {per} in {:?}", filled.elapsed());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (pool, stop) = (pool.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            let mut failed = 0;
            let mut i = 0i64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                let r = sqlx::query("INSERT INTO voipc_log_floors (conv, floor) VALUES ($1, 0) ON CONFLICT (conv) DO UPDATE SET floor = excluded.floor")
                    .bind(format!("c:other{i}")).execute(&pool).await;
                if r.is_err() {
                    failed += 1;
                }
                worst = worst.max(t.elapsed());
                i += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            (worst, failed)
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let t = std::time::Instant::now();
    crate::gates::prune_logs(&state).await;
    let first = t.elapsed();
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM voipc_members")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left as usize, g * per - outside);
    let t = std::time::Instant::now();
    crate::gates::prune_logs(&state).await;
    let again = t.elapsed();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (worst, failed) = waits.await.unwrap();
    eprintln!("ROUND-C W2-1 g={g} members={}: first pass {first:?} ({outside} out), a pass with nobody out {again:?}; another writer waited at most {worst:?}, {failed} failed", g * per);
}

/// Round C measurement (W2-2), not a check: a group of `ROUND_C_H` privilege holders away and
/// `ROUND_C_O` online (at most 10: sign-ups from one address) gains a scope that changes how
/// they are listed; `revalidate` as the group edit runs it, and the longest a connect waits for
/// the list (`chat_mods_at_connect`). `TMPDIR=$PWD/target/scratch/tmpdisk ROUND_C_PAGE=500
/// ROUND_C_H=2990 ROUND_C_O=10 cargo test -p voipc-server --bin voipc-server -- --ignored
/// measure_group_edit --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_group_edit() {
    let var = |k: &str, d: usize| {
        std::env::var(k)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(d)
    };
    let (h, o) = (var("ROUND_C_H", 200), var("ROUND_C_O", 20));
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "mods", None, &["voipc:kick"]).await;
    let relay = state.accounts.clone().unwrap();
    let mods = relay
        .store()
        .role_by_name("mods")
        .await
        .unwrap()
        .unwrap()
        .id;
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    let filled = std::time::Instant::now();
    for i in 0..h {
        let id = l4f_accounts::model::AccountId::new();
        let new = l4f_accounts::model::NewUser {
            id,
            username: format!("away{i}"),
            display_name: format!("away{i}"),
            email_pending: None,
            password_hash: None,
            created_at: 0,
        };
        relay.store().create_user(&new, Some("user")).await.unwrap();
        relay.store().grant_role(id, mods, None).await.unwrap();
        sqlx::query("UPDATE acct_users SET totp_enc = X'00' WHERE id = $1")
            .bind(&id.0[..])
            .execute(&pool)
            .await
            .unwrap();
    }
    let mut here = Vec::new();
    for i in 0..o {
        let (mut c, info) = register(&state, &format!("here{i}")).await;
        totp_on(&mut c).await;
        give(&state, info.id, "mods", true).await;
        here.push(c);
    }
    crate::accounts::refresh_chat_mods(&state).await;
    assert_eq!(state.chat_mods.read().await.len(), h + o);
    eprintln!("{h} away, {o} here in {:?}", filled.elapsed());
    // Each of them now hides too: how every one of them is listed changes
    sqlx::query("INSERT INTO acct_role_scopes (role_id, scope) VALUES ($1, 'voipc:hide')")
        .bind(&mods.0[..])
        .execute(&pool)
        .await
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waits = {
        let (state, stop) = (state.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                drop(state.chat_mods.read().await);
                worst = worst.max(t.elapsed());
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            worst
        })
    };
    let t = std::time::Instant::now();
    crate::accounts::revalidate(&state).await;
    let took = t.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst = waits.await.unwrap();
    assert!(state.chat_mods.read().await.iter().all(|m| m.hide));
    eprintln!("ROUND-C W2-2 holders={h} away + {o} here: the group edit's pass {took:?}; a connect waited at most {worst:?} for the list");
}

/// Round C measurement (W2-14), not a check: `ROUND_C_N` kept channels put in the reverse
/// order (`layout_set`), and 200 categories with the first deleted (`category_delete`); the
/// longest a connect waits for the layout meanwhile. `TMPDIR=$PWD/target/scratch/tmpdisk
/// ROUND_C_N=2000 cargo test -p voipc-server --bin voipc-server -- --ignored
/// measure_layout_moves --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_layout_moves() {
    let n: usize = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(500);
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let entries: Vec<_> = (0..n)
        .map(|i| crate::channels::ChannelEntry {
            name: format!("c{i}"),
            text: true,
            ..Default::default()
        })
        .collect();
    let mut state = ServerState::new(&config, ServerSettings::default(), entries, "t".into());
    state.accounts = Some(Arc::new(relay));
    let state = Arc::new(state);
    let relay = state.accounts.clone().unwrap();
    let t = std::time::Instant::now();
    crate::layout::load(&state, relay.layout_rows().await.unwrap(), &[]).await;
    eprintln!("first start placed {n} in {:?}", t.elapsed());
    let mut ids: Vec<u32> = state
        .channels
        .read()
        .await
        .values()
        .filter(|c| c.persistent && c.info.channel_id != 0)
        .map(|c| c.info.channel_id)
        .collect();
    ids.sort_unstable();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let waiting = || {
        let (state, stop) = (state.clone(), stop.clone());
        tokio::spawn(async move {
            let mut worst = std::time::Duration::ZERO;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let t = std::time::Instant::now();
                drop(state.layout.read().await);
                worst = worst.max(t.elapsed());
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
            worst
        })
    };
    let waits = waiting();
    let wanted: Vec<(u32, Option<u32>)> = ids.iter().rev().map(|id| (*id, None)).collect();
    let t = std::time::Instant::now();
    crate::layout::layout_set(&state, 0, &[], &wanted)
        .await
        .unwrap();
    let moved = t.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst_moved = waits.await.unwrap();
    for i in 0..200 {
        crate::layout::category_save(&state, 0, None, &format!("k{i}"))
            .await
            .unwrap();
    }
    stop.store(false, std::sync::atomic::Ordering::Relaxed);
    let waits = waiting();
    let first = state.layout.read().await.categories[0].id;
    let t = std::time::Instant::now();
    crate::layout::category_delete(&state, 0, first)
        .await
        .unwrap();
    let deleted = t.elapsed();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let worst_deleted = waits.await.unwrap();
    let rows = relay.layout_rows().await.unwrap();
    assert_eq!(rows.categories.len(), 199);
    // The rows read back in the order the list now has
    let kept = state.layout.read().await.places.clone();
    let mut by_place: Vec<&String> = kept.keys().collect();
    by_place.sort_by_key(|c| kept[*c].position);
    let read: Vec<&String> = rows.rows.iter().map(|r| &r.conv).collect();
    assert_eq!(read, by_place);
    eprintln!("ROUND-C W2-14 n={n}: reversed in {moved:?} (a connect waited at most {worst_moved:?}); a category of 200 deleted in {deleted:?} (waited at most {worst_deleted:?})");
}

/// Round C measurement (W2-16), not a check: what a connect reads before its join (group
/// styles, the server's profile, removal marks) with 400 styled groups and 2000 marks, once
/// and for `ROUND_C_N` connects at once. `TMPDIR=$PWD/target/scratch/tmpdisk ROUND_C_N=500
/// cargo test -p voipc-server --bin voipc-server -- --ignored measure_connect_reads
/// --nocapture`.
#[tokio::test]
#[ignore]
async fn measure_connect_reads() {
    let n: usize = std::env::var("ROUND_C_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    for i in 0..400 {
        group(&state, &format!("g{i}"), Some(&format!("B{i}")), &[]).await;
        let id = relay
            .store()
            .role_by_name(&format!("g{i}"))
            .await
            .unwrap()
            .unwrap()
            .id;
        relay.group_style_put(id, Some(i), true).await.unwrap();
    }
    let pool = match relay.store() {
        l4f_accounts::store::Store::Lite(b) => b.0.clone(),
        _ => panic!("a SQLite measurement"),
    };
    for i in 0..2000i64 {
        sqlx::query("INSERT INTO voipc_modlog (at, action, actor_name, target, target_name, since_ms, before_ms) VALUES ($1, 'remove_posts', 'mod', $2, 'someone', 1, 2)")
            .bind(i)
            .bind(vec![(i % 251) as u8; 16])
            .execute(&pool)
            .await
            .unwrap();
    }
    let reads = |state: Arc<ServerState>| async move {
        let (tx, _rx) = voipc_relay_control::control_queue(Arc::new(tokio::sync::Notify::new()));
        let t = std::time::Instant::now();
        crate::layout::send_styles(&state, &tx).await;
        crate::accounts::profile::send_server_profile(&state, &tx).await;
        crate::accounts::modlog::send_marks(&state, &tx).await;
        t.elapsed()
    };
    reads(state.clone()).await;
    let one = reads(state.clone()).await;
    // The crowd comes to nothing kept, as after a start
    relay.at_connect.styles.changed();
    relay.at_connect.profile.changed();
    relay.at_connect.marks.changed();
    let t = std::time::Instant::now();
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..n {
        all.spawn(reads(state.clone()));
    }
    let mut worst = std::time::Duration::ZERO;
    while let Some(r) = all.join_next().await {
        worst = worst.max(r.unwrap());
    }
    eprintln!("ROUND-C W2-16: one connect's reads {one:?}; {n} at once {:?} in all, the slowest {worst:?}", t.elapsed());
}

/// The lobby on a big relay (protocol v25): not sent whole.
mod big_lobby;

/// The admin's Load view (protocol v25): an admin is told what the relay carries; nobody else.
mod load_view;

/// What a sharer hears of its viewers (protocol v26): the count at most once a second, and at
/// once when it goes to nobody or from nobody; above 8 viewers, the loss as one summary a
/// second, kept beside the fan and not under `channels`.
mod sharer_news;

/// The media edge pool (`[pool]`, protocol v26), with edges that are queues in the test
/// (`pool::test_edge`): who is placed where, what each edge is told, and that every way out
/// of a share gives back what it took on its edge.
mod edge_pool;

/// An edge is fed only a share this relay placed a viewer on it for: asking for any other
/// gets it nothing (THREAT-MODEL, "An edge relay").
#[tokio::test]
async fn subscribe_without_a_placement_is_ignored() {
    use edge_pool::*;
    let state = pool_state(0, 100, 1000);
    let (link, _e1) = edge(&state, "e1", roomy()).await;
    let (mut alice, alice_uid, room) = a_share(&state).await;
    crate::pool::on_edge_msg(&state, "e1", link, EdgeMsg::Subscribe { share: alice_uid }).unwrap();
    let pool = state.pool.as_ref().unwrap();
    assert!(!pool.feeds("e1", alice_uid));
    assert_eq!(
        state.limits.take_counts()[&("edge", "unbound subscribe")],
        1
    );
    assert!(state.share_fans.get(&alice_uid).unwrap().feeds.is_empty());

    // Once a viewer is placed there, the same ask is fed, and a keyframe asked for it
    let mut bob = joined(&state, "bob", room).await;
    watch_on_edge(&mut bob, alice_uid).await;
    drained(&mut alice).await;
    crate::pool::on_edge_msg(&state, "e1", link, EdgeMsg::Subscribe { share: alice_uid }).unwrap();
    assert!(pool.feeds("e1", alice_uid));
    assert!(drained(&mut alice)
        .await
        .iter()
        .any(|m| matches!(m, ServerMessage::KeyframeRequested)));
    let mut feed = pool.take_feed("e1", alice_uid).unwrap();
    let packet = Bytes::from(
        voipc_protocol::video::VideoPacket::encrypted_fragment(
            true,
            alice_uid,
            1,
            0,
            1,
            0,
            1,
            0x5EED,
            vec![7; 100],
        )
        .to_bytes(),
    );
    crate::media::handle_packet(alice_uid, packet.clone(), &state).await;
    assert_eq!(
        feed.try_recv().unwrap(),
        packet,
        "the share's video goes to the edge"
    );
}

/// A viewer whose edge fails it is moved off it, and that edge is avoided for it
/// (THREAT-MODEL, "An edge relay").
#[tokio::test]
async fn edge_failed_moves_and_avoids() {
    edge_pool::moves_and_avoids().await;
}

// ── The group key (plan 2k, 1b, 1f) ────────────────────────────────

mod group_key;

/// The kept path under the group key (C4, K2): the accounts side of a relay with the switch
/// on, through real sessions. The legacy kept tests hold to `group_key = false`
/// (`relay_state_then`).
mod kept_group_key;

/// One post's size, wherever it goes (owner, 2026-11-19): at most `MAX_TEXT_POST` sealed, in
/// a text channel, a voice room and under the key alike, refused as `POST_TOO_LARGE`; and the
/// composer's own count (chat-rules.ts `tooLongToSend`) never lets one by that is refused.
mod post_cap;

// ── An accounts database as 1.14.0 left it (upgrade fixture) ─────────────

mod upgrade_1_14;
