//! Tests of a session: one connection's life here; the test client and the fixtures the topic
//! modules in `tests/` share. Each topic is a child module, most named for the session module
//! (`session/<topic>.rs`) whose rules it tests.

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

// ── The test client, and what every topic shares ───────────────────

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

/// H1-08: a connection task that ends without its own cleanup (a panic)
/// still takes its session out, through the guard.
#[tokio::test]
async fn a_connection_task_that_dies_still_cleans_up() {
    let state = admin_state();
    let _alice = connect(&state, "alice", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    assert_eq!(state.user_count(), 1);
    drop(CleanupGuard::new(
        &state,
        1,
        1,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    ));
    everyone_gone(&state).await;
}

async fn everyone_gone(state: &ServerState) {
    tokio::time::timeout(HANG, async {
        while state.user_count() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the session was cleaned up");
}

/// A connection stopped from outside while it waits for its session's cleanup (a transport
/// waits ten seconds for it) does not leave the cleanup half done, and its slot is back in the
/// pre pool once its task is gone, where the transport takes it out.
#[tokio::test]
async fn a_connection_stopped_during_its_cleanup_leaves_nothing_behind() {
    use std::sync::atomic::Ordering;
    let state = admin_state();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let slot = state.limits.acquire_slot(ip).unwrap();
    let mut alice = connect(&state, "alice", ip).await;
    settled(&mut alice).await;
    let in_all = || {
        let limits = &state.limits;
        (
            limits.pre_total.load(Ordering::Relaxed),
            limits.total.load(Ordering::Relaxed),
        )
    };
    assert_eq!(in_all(), (0, 1), "signed in, it counts in the main pool");

    // Its cleanup cannot get past the channels
    let held = state.channels.write().await;
    let Client {
        stream, handler, ..
    } = alice;
    drop(stream);
    tokio::time::timeout(HANG, async {
        while in_all().1 > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the cleanup started");
    assert!(!handler.is_finished());
    handler.abort();
    assert!(handler.await.unwrap_err().is_cancelled());
    assert_eq!(in_all(), (1, 0));
    drop(slot);
    assert_eq!(in_all(), (0, 0));

    drop(held);
    everyone_gone(&state).await;
    assert_eq!(in_all(), (0, 0));
}

/// A session is listed before its sign-in has returned: whoever drops what the sign-in gives
/// takes the session out again.
#[tokio::test]
async fn a_sign_in_nobody_goes_on_with_is_taken_out_again() {
    let state = admin_state();
    let (mut stream, mut server) = tokio::io::duplex(65536);
    let hello = ClientMessage::Authenticate {
        username: "alice".into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    stream
        .write_all(&encode_client_msg(&hello).unwrap())
        .await
        .unwrap();
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let admitted = authenticate(
        &mut server,
        &mut BytesMut::new(),
        &state,
        "alice",
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        Some(TEST_BIND),
    )
    .await
    .unwrap();
    assert_eq!(state.user_count(), 1);
    drop(admitted);
    everyone_gone(&state).await;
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

/// Give a connected session these scopes, as a sign-in would.
fn grant(state: &ServerState, sid: SessionId, scopes: &[&str]) {
    let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
    let mut s = state.sessions.get_mut(&sid).unwrap();
    s.is_admin = crate::accounts::is_star(&scopes);
    s.is_moderator = crate::accounts::holds_power(&scopes);
    s.powers = crate::accounts::Powers::of(&scopes);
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

async fn totp_on(c: &mut Client) -> Vec<u8> {
    c.send(&ClientMessage::Account(AccountRequest::TotpSetup))
        .await;
    let ServerMessage::Account(AccountReply::TotpSetup { secret, sealed, .. }) =
        // An `Info` may come first: a role given since the connect is told at any time
        c.expect("TotpSetup", |m| {
            reply(m).is_some_and(|r| !matches!(r, AccountReply::Info(_)))
        })
        .await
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

fn say(id: &str, text: &str) -> Vec<u8> {
    voipc_crypto::envelope::envelope(id, text, None)
}

// ── Files (protocol v13) ─────────────────────────────────────────────

use crate::files::test_support::{blob, path_of, state_with_files};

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

mod account_changes;
mod accounts;
mod admin;
mod auth;
mod camera;
mod channel_admin;
mod channel_logs;
mod e2e;
mod files;
mod groups;
mod invites;
mod measures;
mod membership;
mod relay;
mod self_state;
mod share;
