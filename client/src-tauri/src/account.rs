//! Relay accounts on the desktop: the sign-in on a fresh control stream, the
//! code the person types in mid-way, and the commands the front end manages
//! its account with.
//!
//! The rules are shared with the browser: the sign-in is
//! `voipc_crypto::account::SignIn`, and what follows it — the stored log, the
//! pins, remembering this device — is `voipc_crypto::account_session`. This
//! file only moves their messages, asks the person, and keeps what they hand
//! over in the local archive.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use bytes::BytesMut;
use serde::{Deserialize, Serialize};
use tauri::{Manager, State};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;
use tracing::{info, warn};
use voipc_crypto::account::{
    normalize_name, password_ok, provider_ask, provider_page_ok, recovery_parse, sign_in_version,
    stretch_salted, DeviceKey, Method, SignIn, Step, Zeroizing,
};
use voipc_crypto::account_session::{memory_key, AccountSession, Actions};
use voipc_crypto::sync::Prefs;
use voipc_protocol::codec::{try_decode_frame, APP_VERSION};
use voipc_protocol::compat::{decode_server_msg_from, encode_client_msg_for};
use voipc_protocol::conv::{hex, unhex16};
use voipc_protocol::messages::AuthStep;
use voipc_protocol::messages::{AccountReply, AccountRequest, ClientMessage, ServerMessage};
use voipc_protocol::types::{AccountStart, EmoteAccess, FileLimits, ProviderKind};

use crate::app_state::{AppState, SignalState};
use crate::crypto::DeviceRecord;
use crate::network::emit_server;
use crate::transport::CONNECT_TIMEOUT;

/// While the relay waits for the other device: its own wait for a person, and a margin.
const PAIR_READ_WAIT: Duration = Duration::from_secs(125);

/// What a guest is told by a relay that takes none. connect.ts looks for it.
pub const ACCOUNT_REQUIRED: &str = "This server needs an account: sign in or create one.";

/// How the front end wants this connection to sign in.
#[derive(Deserialize, Clone)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AccountArgs {
    /// With the password (a device the relay does not know yet).
    Login { password: String },
    /// Make the account.
    Register {
        password: String,
        invite: Option<String>,
    },
    /// With the key this device was given here before. `auto`: the app's own reconnect, which
    /// leaves another device in use alone.
    Device {
        #[serde(default)]
        auto: bool,
    },
    /// A forgotten password: the recovery key (as shown) and the new one.
    /// Ends with the error `RESET_DONE`, never signed in.
    Reset { recovery: String, password: String },
    /// Back from a provider's page, with the relay's ticket.
    Provider {
        ticket: Vec<u8>,
        #[serde(default)]
        invite: Option<String>,
    },
}

/// What a sign-in through a provider asks the person.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ProviderAnswer {
    /// The name to take here (a first sign-in on an open relay).
    Name { name: String },
    /// "First time here": open this account.
    Claim,
    /// The recovery key, as it was shown.
    Recovery { key: String },
    /// Ask another device of this account.
    Pair,
    /// Sign in with the password instead.
    Password,
    /// Whether they typed the code on their other device (`account-pair-same`).
    Same { yes: bool },
    /// The first vault's key is written down (`account-provider-key`).
    KeySaved,
}

/// The refusal of a page no provider's, or nothing (W3-10: the check was tested as a function,
/// and the command that must call it was not). The command goes through here.
fn page_to_open(url: &str) -> Result<(), String> {
    if provider_page_ok(url) {
        Ok(())
    } else {
        Err("This server named a page that is no provider's: not opening it.".into())
    }
}

/// A provider's page whose address is not as the relay writes it: its code cannot be trusted.
const PAGE_NOT_EXACT: &str = voipc_crypto::account::PAGE_NOT_EXACT;

/// What this ends with when the person chose their password; the name follows.
pub const USE_PASSWORD: &str = "Sign in with your password: ";

/// A question for a relay that ends with its answer.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ProviderAsk {
    Providers,
    Open { provider: ProviderKind },
    Status { ticket: Vec<u8> },
}

/// The provider's page a question opens is checked: the relay names it.
#[tauri::command]
pub async fn account_open_page(app: tauri::AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    page_to_open(&url)?;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("Could not open the browser: {e}"))
}

/// Asks the relay at `address` something about provider sign-in, on a connection
/// of its own: which ones it offers, a page to open, whether a ticket is ready.
#[tauri::command]
pub async fn account_provider_ask(
    address: String,
    accept_invalid_certs: Option<bool>,
    ask: ProviderAsk,
) -> Result<serde_json::Value, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (host, port) = crate::network::parse_address(&address)?;
    let (mut link, _) =
        crate::transport::connect(&host, port, accept_invalid_certs.unwrap_or(false)).await?;
    let start = match ask {
        ProviderAsk::Providers => AccountStart::Providers,
        ProviderAsk::Open { provider } => AccountStart::Provider { kind: provider },
        ProviderAsk::Status { ticket } => AccountStart::ProviderStatus { ticket },
    };
    let proto = voipc_protocol::codec::PROTOCOL_VERSION;
    write(
        &mut link.control_send,
        &provider_ask(start, proto, APP_VERSION),
        proto,
    )
    .await?;
    let mut buf = BytesMut::with_capacity(1024);
    loop {
        let msg = read(&mut link.control_recv, &mut buf, proto, CONNECT_TIMEOUT).await?;
        // An older relay has no providers
        if crate::network::older_relay(&msg, proto).is_some() {
            return Ok(serde_json::json!({ "providers": [] }));
        }
        match msg {
            ServerMessage::AuthStep(AuthStep::Providers { kinds }) => {
                return Ok(serde_json::json!({ "providers": kinds }))
            }
            // The code this app shows is its own, from its end of this connection: through
            // a server that passes the flow on, the relay's page shows another (W1-24)
            ServerMessage::AuthStep(AuthStep::OpenBrowser { url, ticket, .. }) => {
                let x = link
                    .binding
                    .ok_or("This connection cannot be checked. Nothing was opened.")?;
                // Only from l4f's own form of the address: anything else could be a server in
                // between trying addresses until the two codes agree
                if !voipc_crypto::account::provider_page_exact(&url) {
                    return Err(PAGE_NOT_EXACT.into());
                }
                let code = voipc_crypto::bind::provider_code(&x, url.as_bytes());
                return Ok(serde_json::json!({ "url": url, "code": code, "ticket": ticket }));
            }
            ServerMessage::AuthStep(AuthStep::ProviderReady) => {
                return Ok(serde_json::json!({ "ready": true }))
            }
            ServerMessage::AuthStep(AuthStep::ProviderPending) => {
                return Ok(serde_json::json!({ "ready": false }))
            }
            ServerMessage::AuthError { reason } => return Err(reason),
            ServerMessage::Refused { text, .. } => return Err(text),
            _ => {}
        }
    }
}

/// The person's answer to what a provider's sign-in asks: `account-provider-signup`,
/// `account-provider-choice`, `account-provider-key` or `account-pair-same`.
#[tauri::command]
pub async fn account_provider_answer(
    state: State<'_, AppState>,
    server: String,
    answer: ProviderAnswer,
) -> Result<(), String> {
    let waiting = state
        .provider_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&server);
    match waiting {
        Some(tx) => tx
            .send(answer)
            .map_err(|_| "That sign-in is over.".to_string()),
        None => Err("No sign-in is waiting for that.".into()),
    }
}

/// The person agreed to look at `account-pair-look`.
#[tauri::command]
pub async fn account_pair_look(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    pair: u64,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().pair_look(pair);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// What the person typed at `account-pair-ask`: the session compares it.
#[tauri::command]
pub async fn account_pair_answer(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    pair: u64,
    code: String,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().pair_answer(pair, &code);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// The person said no, at `account-pair-look` or `account-pair-ask`.
#[tauri::command]
pub async fn account_pair_decline(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    pair: u64,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().pair_decline(pair);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// Asks the front end and waits for `account_provider_answer`. The relay waits
/// five minutes for a person; this a little less.
async fn ask_provider(
    state: &AppState,
    app: &tauri::AppHandle,
    server: &str,
    event: &str,
    payload: serde_json::Value,
) -> Result<ProviderAnswer, String> {
    let (tx, rx) = oneshot::channel();
    state
        .provider_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(server.to_string(), tx);
    emit_server(app, server, event, payload);
    let answer = tokio::time::timeout(std::time::Duration::from_secs(290), rx).await;
    state
        .provider_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(server);
    match answer {
        Ok(Ok(a)) => Ok(a),
        Ok(Err(_)) => Err("Sign-in cancelled.".into()),
        Err(_) => Err("Nothing was chosen in time.".into()),
    }
}

impl AccountArgs {
    /// Wipes the secrets it holds: a connect keeps them for a second try at
    /// an older relay's protocol, and lets go of them with this.
    pub fn wipe(self) {
        match self {
            AccountArgs::Login { password } | AccountArgs::Register { password, .. } => {
                drop(Zeroizing::new(password))
            }
            AccountArgs::Reset { recovery, password } => {
                drop((Zeroizing::new(recovery), Zeroizing::new(password)))
            }
            AccountArgs::Device { .. } | AccountArgs::Provider { .. } => {}
        }
    }
}

/// What a reset ends with: the relay closes that connection, and the front
/// end signs in with the new password (connect.ts `RESET_DONE`).
pub const RESET_DONE: &str = "Your password was reset. Sign in with the new one.";

/// What an account connection keeps: the shared session, fed and carried
/// out here.
pub struct AccountLink {
    session: std::sync::Mutex<AccountSession>,
}

impl AccountLink {
    /// The session, for one call; what it returns goes to `run`.
    pub fn session(&self) -> std::sync::MutexGuard<'_, AccountSession> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the session asked for: its messages out, its events to the front
/// end, and what this device keeps of it in the local archive (only in memory
/// while the archive is switched off).
pub async fn run(
    app: &tauri::AppHandle,
    server: &str,
    tcp_tx: &crate::network::ControlTx,
    a: Actions,
) {
    for m in &a.send {
        crate::network::send_tcp_message_sync(tcp_tx, m);
    }
    for (name, payload) in a.emit {
        emit_server(app, server, name, payload);
    }
    if a.remember.is_none() && a.memory.is_none() {
        return;
    }
    let state = app.state::<AppState>();
    let mut chat = state.chat.write().await;
    // After the posts of this read, which the front end files as they come: when it saves
    // with this number, they are on disk, and the cursors may follow
    if let Some((key, memory)) = a.memory {
        let gen = chat.read_moved(key, memory);
        emit_server(
            app,
            server,
            "log-read-upto",
            serde_json::json!({ "gen": gen }),
        );
    }
    if a.remember.is_none() {
        return;
    }
    if let Some(r) = a.remember {
        chat.archive
            .devices
            .retain(|d| !(d.relay_id == r.relay_id && d.name == r.name));
        chat.archive.devices.push(DeviceRecord {
            server: server.to_string(),
            relay_id: r.relay_id,
            name: r.name,
            device_id: r.device_id,
            device_key: r.device_key.to_vec(),
            dek: *r.dek,
        });
        info!(server, "this device is remembered");
    }
    chat.dirty = true;
}

/// The person's answer to "a code from your authenticator app".
pub struct TotpAnswer {
    pub code: String,
    pub recovery: bool,
}

async fn write<S: AsyncWrite + Unpin>(
    send: &mut S,
    msg: &ClientMessage,
    proto: u32,
) -> Result<(), String> {
    for data in encode_client_msg_for(msg, proto).map_err(|e| format!("encode: {e}"))? {
        send.write_all(&data)
            .await
            .map_err(|e| format!("Connection lost during sign-in: {e}"))?;
    }
    Ok(())
}

/// How long one read of a sign-in may wait. The relay sends nothing while the other
/// device waits for a person, so the usual bound would end every pairing.
fn read_wait(machine: &SignIn) -> Duration {
    if machine.pairing() {
        PAIR_READ_WAIT
    } else {
        CONNECT_TIMEOUT
    }
}

/// `work`, unless `account_cancel` drops the other end of `cancel` first.
async fn or_cancelled<T>(
    work: impl std::future::Future<Output = Result<T, String>>,
    cancel: oneshot::Receiver<ProviderAnswer>,
) -> Result<T, String> {
    tokio::select! {
        done = work => done,
        _ = cancel => Err("Sign-in cancelled.".into()),
    }
}

async fn read<R: AsyncRead + Unpin>(
    recv: &mut R,
    buf: &mut BytesMut,
    proto: u32,
    wait: Duration,
) -> Result<ServerMessage, String> {
    loop {
        if let Some(payload) =
            try_decode_frame(buf).map_err(|e| format!("Frame decode error: {e}"))?
        {
            return decode_server_msg_from(&payload, proto)
                .map_err(|e| format!("Failed to decode response: {e}"));
        }
        let n = tokio::time::timeout(wait, recv.read_buf(buf))
            .await
            .map_err(|_| "Timed out waiting for the server during sign-in".to_string())?
            .map_err(|e| format!("Failed to read from the server: {e}"))?;
        if n == 0 {
            return Err("Server closed connection during sign-in".into());
        }
    }
}

/// Signs in on a connection that has not sent `Authenticate` yet. Makes the
/// connection's Signal stores (with the account's identity) on the way.
#[allow(clippy::too_many_arguments)]
pub async fn sign_in<S: AsyncWrite + Unpin, R: AsyncRead + Unpin>(
    state: &AppState,
    app: &tauri::AppHandle,
    server: &str,
    username: &str,
    args: AccountArgs,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    send: &mut S,
    recv: &mut R,
    buf: &mut BytesMut,
    proto: u32,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) -> Result<
    (
        u32,
        u32,
        Arc<AccountLink>,
        Option<FileLimits>,
        Option<EmoteAccess>,
    ),
    crate::network::Refusal,
> {
    // A provider's answer decides the account
    let name = if matches!(args, AccountArgs::Provider { .. }) {
        String::new()
    } else {
        normalize_name(username)?
    };
    let version = sign_in_version(
        APP_VERSION,
        matches!(args, AccountArgs::Device { auto: true }),
    );
    let method = match args {
        AccountArgs::Provider { ticket, invite } => Method::Provider { ticket, invite },
        AccountArgs::Login { password } => Method::Password {
            password: Zeroizing::new(password),
        },
        AccountArgs::Register { password, invite } => {
            password_ok(&password)?;
            Method::Register {
                password: Zeroizing::new(password),
                invite,
            }
        }
        AccountArgs::Device { .. } => {
            let chat = state.chat.read().await;
            let rec = chat
                .archive
                .devices
                .iter()
                .find(|d| d.server == server && d.name == name)
                .ok_or(
                    "This device is not remembered on this server. Sign in with your password.",
                )?;
            let key = DeviceKey::from_parts(rec.device_id, rec.device_key.clone())
                .ok_or("This device's key is damaged. Sign in with your password.")?;
            Method::Device {
                key,
                relay_id: rec.relay_id,
                dek: rec.dek,
            }
        }
        AccountArgs::Reset { recovery, password } => {
            password_ok(&password)?;
            let recovery = recovery_parse(&recovery)
                .ok_or("That is not a recovery key: 52 letters and digits, as it was shown.")?;
            Method::Reset {
                recovery: Zeroizing::new(recovery),
                password: Zeroizing::new(password),
            }
        }
    };
    let password_based = !matches!(method, Method::Device { .. });
    let (mut machine, first) = SignIn::start(&name, method, proto, &version);
    // Without one, a relay at 22 or later gets no proof (W1-24)
    if let Some(x) = binding {
        machine.bind(voipc_crypto::bind::Binding::Tls(x));
    }
    let known_here = {
        let cfg = state.config();
        let here = cfg.relay_ids.get(server).and_then(|h| unhex16(h));
        let elsewhere = cfg
            .relay_ids
            .iter()
            .filter(|(s, _)| s.as_str() != server)
            .filter_map(|(s, h)| Some((unhex16(h)?, s.clone())))
            .collect();
        machine.expect_relay(here, elsewhere);
        here
    };
    let remembered = state
        .chat
        .read()
        .await
        .archive
        .devices
        .iter()
        .filter(|d| d.server == server)
        .map(|d| (d.name.clone(), d.dek))
        .collect();
    machine.remembered_here(remembered);
    write(send, &first, proto).await?;

    let mut asked = 0u32;
    // What the person is asked at a provider's sign-in, kept for asking again
    let mut choice: Option<serde_json::Value> = None;
    let (user_id, session_id, info, files, emotes) = loop {
        let wait = read_wait(&machine);
        let msg = if machine.pairing() {
            // No prompt is waiting here, so nothing else could hear a Cancel
            let (tx, rx) = oneshot::channel();
            state
                .provider_answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(server.to_string(), tx);
            let msg = or_cancelled(read(recv, buf, proto, wait), rx).await;
            state
                .provider_answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(server);
            msg?
        } else {
            read(recv, buf, proto, wait).await?
        };
        if let ServerMessage::Authenticated {
            user_id,
            session_id,
            account: Some(info),
            accounts,
            files,
            emotes,
        } = msg
        {
            if let Some(accounts) = accounts {
                emit_server(app, server, "relay-accounts", accounts);
            }
            break (user_id, session_id, info, files, emotes);
        }
        // During a pairing the machine answers a refusal in its own words: the update
        // panel would show the version text the relay wrote.
        if !machine.mid_pairing() {
            // Before `note_refusal`: an older relay is no reason to offer an update
            if let Some(older) = crate::network::older_relay(&msg, proto) {
                return Err(older);
            }
            crate::network::note_refusal(app, server, &msg);
        }
        // The password's stretching runs here: half a second of CPU, kept
        // off the other tasks on this worker.
        let mut steps: std::collections::VecDeque<Step> =
            tokio::task::block_in_place(|| machine.on_message(&msg))?.into();
        while let Some(step) = steps.pop_front() {
            match step {
                Step::Send(out) => write(send, &out, proto).await?,
                Step::Keys => {
                    let identity = *machine.identity().ok_or("no identity")?;
                    let bundle = crate::network::init_signal(signal, &identity)?;
                    write(send, &machine.keys(bundle), proto).await?;
                }
                Step::NeedTotp => {
                    let answer = ask_totp(state, app, server, asked > 0).await?;
                    asked += 1;
                    let out = if answer.recovery {
                        machine.recovery_code(&answer.code)
                    } else {
                        machine.totp(&answer.code)
                    };
                    write(send, &out, proto).await?;
                }
                Step::ResetDone => {
                    info!(server, "account password reset with the recovery key");
                    // The seat keys rotate at the next sign-in that reaches the group key (3e)
                    state
                        .gk_rotate
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert((server.to_string(), name.clone()));
                    return Err(RESET_DONE.into());
                }
                // Only the browser stretches outside the machine
                Step::Stretch { .. } => return Err("unexpected sign-in step".into()),
                // The front end asked `account_provider_ask` before coming here
                Step::ProviderPending => return Err("Not finished in the browser yet.".into()),
                Step::ProviderSignup {
                    suggestion,
                    problem,
                } => {
                    let payload =
                        serde_json::json!({ "suggestion": suggestion, "problem": problem });
                    let ProviderAnswer::Name { name } =
                        ask_provider(state, app, server, "account-provider-signup", payload)
                            .await?
                    else {
                        return Err("unexpected sign-in step".into());
                    };
                    let out = tokio::task::block_in_place(|| machine.provider_signup(&name))?;
                    write(send, &out, proto).await?;
                }
                Step::ProviderChoice {
                    name,
                    claim,
                    has_password,
                    known_as,
                } => {
                    choice = Some(serde_json::json!({
                        "name": name, "claim": claim, "has_password": has_password, "problem": "",
                        "known_as": known_as,
                    }));
                    steps.extend(
                        choose(state, app, server, &mut machine, send, proto, &mut choice).await?,
                    );
                }
                Step::PairCode { code } => {
                    emit_server(app, server, "account-pair-code", code);
                }
                Step::PairSame { code, known_as } => {
                    let payload = serde_json::json!({ "code": code, "known_as": known_as });
                    let ProviderAnswer::Same { yes } =
                        ask_provider(state, app, server, "account-pair-same", payload).await?
                    else {
                        return Err("unexpected sign-in step".into());
                    };
                    steps.extend(machine.pair_same(yes)?);
                }
                Step::PairRefused { reason } => {
                    if let Some(c) = choice.as_mut() {
                        c["problem"] = reason.into();
                    }
                    steps.extend(
                        choose(state, app, server, &mut machine, send, proto, &mut choice).await?,
                    );
                }
                Step::Ignore => {}
            }
        }
    };

    let signed = machine.finish()?;
    let relay_id = signed.relay_id;
    if known_here != Some(signed.relay_id) {
        let mut cfg = state.config();
        cfg.relay_ids
            .insert(server.to_string(), hex(&signed.relay_id));
        if let Err(e) = crate::config::save_config(&cfg) {
            warn!(server, "could not remember the relay id: {e}");
        }
    }
    let (memory, held) = {
        let chat = state.chat.read().await;
        let held = chat
            .archive
            .devices
            .iter()
            .find(|d| d.relay_id == signed.relay_id && d.name == signed.name)
            .map(|d| d.device_id.to_vec());
        (
            chat.log_memory(&memory_key(&signed.relay_id, &signed.name)),
            held,
        )
    };
    // Joiners of a channel's log get our older keys on the same consent as
    // handing them the channel's history in person.
    let share = state.config().share_channel_history;
    info!(server, account = %signed.name, "signed in to account");
    let (mut session, started) =
        AccountSession::start(signed, &info, memory, share, password_based, proto);
    // Remembered again, the device drops the key its record named
    if let Some(id) = held {
        session.set_held_device(id);
    }
    // What this device keeps of the group key here: by the relay this account is on
    signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .gk
        .set_scope((hex(&relay_id), Some(session.account_id())));
    // Nothing to send yet (the sync's first asks wait for `after_connect`);
    // the front end hears it signed in, its choices along with it.
    for (name, payload) in started.emit {
        emit_server(app, server, name, payload);
    }
    Ok((
        user_id,
        session_id,
        Arc::new(AccountLink {
            session: std::sync::Mutex::new(session),
        }),
        files,
        emotes,
    ))
}

/// What opens the account, as the person says: the steps that follow, or none
/// where the relay answers first (a pairing).
async fn choose<S: AsyncWrite + Unpin>(
    state: &AppState,
    app: &tauri::AppHandle,
    server: &str,
    machine: &mut SignIn,
    send: &mut S,
    proto: u32,
    choice: &mut Option<serde_json::Value>,
) -> Result<Vec<Step>, String> {
    loop {
        let payload = choice.clone().ok_or("unexpected sign-in step")?;
        match ask_provider(state, app, server, "account-provider-choice", payload).await? {
            ProviderAnswer::Claim => {
                let payload = serde_json::json!({ "key": machine.provider_claim_key()? });
                let ProviderAnswer::KeySaved =
                    ask_provider(state, app, server, "account-provider-key", payload).await?
                else {
                    return Err("unexpected sign-in step".into());
                };
                return machine.provider_claim();
            }
            ProviderAnswer::Pair => {
                voipc_crypto::pair::pairs_on(proto)?;
                write(send, &machine.pair_start()?, proto).await?;
                return Ok(Vec::new());
            }
            ProviderAnswer::Password => {
                let name = choice
                    .as_ref()
                    .and_then(|c| c["name"].as_str())
                    .unwrap_or_default();
                return Err(format!("{USE_PASSWORD}{name}"));
            }
            ProviderAnswer::Recovery { key } => {
                let opened = recovery_parse(&key)
                    .ok_or_else(|| {
                        "That is not a recovery key: 52 letters and digits, as it was shown."
                            .to_string()
                    })
                    .and_then(|key| machine.provider_recovery(&Zeroizing::new(key)));
                match opened {
                    Ok(steps) => return Ok(steps),
                    // A mistyped key costs nothing: ask again
                    Err(problem) => {
                        if let Some(c) = choice.as_mut() {
                            c["problem"] = problem.into();
                        }
                    }
                }
            }
            ProviderAnswer::Name { .. }
            | ProviderAnswer::Same { .. }
            | ProviderAnswer::KeySaved => return Err("unexpected sign-in step".into()),
        }
    }
}

/// Asks the front end for a code and waits for `account_totp`. The relay
/// waits two minutes; so does this.
async fn ask_totp(
    state: &AppState,
    app: &tauri::AppHandle,
    server: &str,
    retry: bool,
) -> Result<TotpAnswer, String> {
    let (tx, rx) = oneshot::channel();
    state
        .totp_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(server.to_string(), tx);
    emit_server(app, server, "account-need-totp", retry);
    let answer = tokio::time::timeout(std::time::Duration::from_secs(115), rx).await;
    state
        .totp_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(server);
    match answer {
        Ok(Ok(a)) => Ok(a),
        Ok(Err(_)) => Err("Sign-in cancelled.".into()),
        Err(_) => Err("No code was entered in time.".into()),
    }
}

/// Once the connection's writer runs: what the sync asks first, then the
/// second-factor setup a role waits for, or remembering this device.
pub async fn after_connect(
    app: &tauri::AppHandle,
    server: &str,
    link: &AccountLink,
    tcp_tx: &crate::network::ControlTx,
) {
    let a = link.session().after_connect();
    run(app, server, tcp_tx, a).await;
}

/// A person is leaving: what pins were not saved yet go, and a moment for their answers,
/// since the index follows the pages. Past that a page is saved and its index is not, which
/// the next sign-in reads as it should.
pub async fn save_pins(
    app: &tauri::AppHandle,
    server: &str,
    connection: &crate::app_state::ActiveConnection,
) {
    let Some(link) = &connection.account else {
        return;
    };
    let a = link.session().flush_pins();
    run(app, server, &connection.tcp_tx, a).await;
    for _ in 0..20 {
        if link.session().pins_saved() || connection.tcp_tx.is_closed() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// `AccountSession::tick` every couple of seconds, for as long as the
/// connection lasts. Its group key news goes to the connection's keying.
pub async fn tick_task(gk: crate::gk_net::GkLink, link: std::sync::Arc<AccountLink>) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if gk.tcp_tx.is_closed() {
            return;
        }
        let a = link.session().tick();
        crate::gk_net::account_news(&gk, a).await;
    }
}

/// The identities the Signal stores took in while one server message was
/// handled — a session a peer opened among them, which no bundle check sees —
/// against the pins, as a fetched bundle's is. Taken on every connection, so
/// a guest's list does not grow.
pub async fn check_seen(
    app: &tauri::AppHandle,
    server: &str,
    link: Option<&AccountLink>,
    signal: &std::sync::Mutex<SignalState>,
    tcp_tx: &crate::network::ControlTx,
) {
    let seen = signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .stores
        .as_mut()
        .map(|s| s.identity.take_seen())
        .unwrap_or_default();
    let Some(link) = link else { return };
    for (user_id, key) in seen {
        let a = link.session().check_identity(user_id, &key);
        let warned = a
            .emit
            .iter()
            .any(|(name, _)| *name == "identity-key-changed");
        run(app, server, tcp_tx, a).await;
        // A session kept from before that disagrees with the pin is no use to anyone
        if warned {
            crate::app_state::with_keys(signal, |stores, keying| {
                keying.live_drop_kept_session(stores, user_id)
            });
        }
    }
}

/// An `AccountReply` on an account connection. What it brings the group key (seat keys,
/// vault floors, past epochs' asks) goes to the connection's keying.
pub async fn on_reply(gk: &crate::gk_net::GkLink, link: &AccountLink, reply: AccountReply) {
    let server = &*gk.server;
    if let AccountReply::Error { request, reason } = &reply {
        if request.starts_with("Device") {
            warn!(server, "could not remember this device: {reason}");
        }
    }
    // A run's frames are answered 8 times a second, in numbers a page cannot hold
    #[cfg(not(target_os = "android"))]
    let Some(reply) = gk.app.state::<AppState>().import.on_reply(server, reply) else {
        return;
    };
    let a = link.session().on_reply(&reply);
    crate::gk_net::account_news(gk, a).await;
}

// ── Commands ──────────────────────────────────────────────────────────────

/// The connection to `server` and the account it signed in with.
fn signed_in<'a>(
    connections: &'a crate::app_state::Connections,
    server: &str,
) -> Result<(&'a crate::app_state::ActiveConnection, &'a Arc<AccountLink>), String> {
    let connection = connections
        .get(server)
        .ok_or("Not connected to that server")?;
    let link = connection
        .account
        .as_ref()
        .ok_or("Not signed in to an account on that server")?;
    Ok((connection, link))
}

/// A password, stretched off the async workers. Empty: an account without one.
async fn stretched(
    state: &AppState,
    server: &str,
    password: String,
) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
    if password.is_empty() {
        return Ok(None);
    }
    let salt = {
        let connections = state.connections.read().await;
        let (_, link) = signed_in(&connections, server)?;
        let salt = link.session().kdf_salt();
        salt
    };
    let master = tokio::task::spawn_blocking(move || stretch_salted(&password, &salt))
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(master))
}

/// Link a provider, or prove it's you with one you have linked. The answers come
/// as `account-reply` (`ProviderBrowser`, then `ProviderDone`).
// A command's arguments are the fields of its call from the front end
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn account_provider_start(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    provider: ProviderKind,
    link: bool,
    password: String,
    totp: Option<String>,
    recovery: Option<String>,
) -> Result<(), String> {
    let master = stretched(&state, &server, password).await?;
    let connections = state.connections.read().await;
    let (connection, account) = signed_in(&connections, &server)?;
    let a = account
        .session()
        .provider_start(provider, link, master.as_deref(), totp, recovery);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// `ProviderUnlinked`, or an `Error` for `ProviderUnlink`, as `account-reply`.
#[tauri::command]
pub async fn account_provider_unlink(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    provider: ProviderKind,
    password: String,
    totp: Option<String>,
    recovery: Option<String>,
) -> Result<(), String> {
    let master = stretched(&state, &server, password).await?;
    let connections = state.connections.read().await;
    let (connection, account) = signed_in(&connections, &server)?;
    let a = account
        .session()
        .provider_unlink(provider, master.as_deref(), totp, recovery);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// A direct message for an account that is away (`account`, hex): kept in the
/// stored log only, which is the one way it reaches them. Returns its id, for
/// the front end's own copy.
// A command's arguments are the fields of its call from the front end
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn send_kept_dm(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    account: String,
    content: String,
    ttl_secs: Option<u32>,
    reply_to: Option<String>,
    thread: Option<String>,
    file: Option<serde_json::Value>,
    fwd: Option<serde_json::Value>,
    event: Option<serde_json::Value>,
    message_id: Option<String>,
) -> Result<String, String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let id = crate::network::messaging::id_to_send(message_id)?;
    let extras = crate::network::messaging::checked_extras(reply_to, thread, file, fwd, event)?;
    let payload = crate::crypto::envelope_with(&id, &content, ttl_secs, &extras);
    // A report kept for this one message: the dialog asked. Anything else needs
    // cloud copies on.
    let once = extras.fwd.as_ref().is_some_and(|f| f.report.is_some());
    let a = link
        .session()
        .kept_dm(&account, payload, crate::crypto::now_ms(), ttl_secs, once)?;
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(id)
}

/// Keep channel log `conv` from now on (cloud copies just turned on, while
/// already in the channel).
#[tauri::command]
pub async fn account_enter(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    conv: String,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().enter(&conv);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// A channel that slept came on screen: read what was kept there meanwhile.
#[tauri::command]
pub async fn account_read_now(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    conv: String,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().read_now(&conv);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// Delete what this account wrote to the stored logs: in `conv`, with a
/// tombstone for the readers' copies, or (None) everywhere. `LogPurged`
/// answers as `account-reply`.
#[tauri::command]
pub async fn account_purge(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    conv: Option<String>,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().purge(conv.as_deref());
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// Delete the account signed in on `server`: its password, and a code where
/// it has codes on. `AccountDeleted` (or an `Error` for `DeleteAccount`)
/// answers as `account-reply`; then the server closes the connection.
#[tauri::command]
pub async fn account_delete(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    password: String,
    totp: Option<String>,
    recovery: Option<String>,
) -> Result<(), String> {
    let master = stretched(&state, &server, password).await?;
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link
        .session()
        .delete_account(master.as_deref(), totp, recovery);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// Stop keeping channel log `conv` (a voice channel's: moving between rooms
/// keeps one). Every remaining writer starts a new key on their next post.
#[tauri::command]
pub async fn account_leave(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    conv: String,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().leave(&conv, true);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// Forget the relay id remembered for `server` (it moved, or was set up
/// again); the next account sign-in there remembers the new one.
#[tauri::command]
pub fn forget_relay_id(state: State<'_, AppState>, server: String) -> Result<bool, String> {
    let mut cfg = state.config();
    let had = cfg.relay_ids.remove(&server).is_some();
    crate::config::save_config(&cfg)?;
    Ok(had)
}

#[tauri::command]
pub async fn account_set_prefs(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    prefs: Prefs,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().set_prefs(prefs);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// Block or unblock the person `key` names on `server`: a sealed vault item,
/// and `account-blocks` tells the front end. The person is told nothing.
#[tauri::command]
pub async fn account_block(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    key: String,
    label: String,
    on: bool,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().set_block(&key, &label, on)?;
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// The safety number with `user_id` on `server`: both of us signed in to
/// accounts there, and their identity pinned.
#[tauri::command]
pub async fn safety_number(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    user_id: u32,
) -> Result<String, String> {
    let connections = state.connections.read().await;
    let connection = connections
        .get(&server)
        .ok_or("Not connected to that server")?;
    let link = connection
        .account
        .as_ref()
        .ok_or("Sign in to an account to verify people")?;
    let (own_key, live) = {
        let sig = connection.signal.lock().map_err(|e| e.to_string())?;
        let stores = sig.stores.as_ref().ok_or("no identity yet")?;
        (
            stores.identity.key_pair.public_key.clone(),
            stores.identity.identity_of(user_id).map(<[u8]>::to_vec),
        )
    };
    let number = link
        .session()
        .safety_number(user_id, &own_key, live.as_deref());
    if number.is_ok() {
        let a = link.session().verified(user_id);
        run(&app, &server, &connection.tcp_tx, a).await;
    }
    // On the live path nobody has met anyone until they write, and Verify is to work with
    // anyone online. A person's own click: their bundle comes through the pin check.
    if number.is_err()
        && live.is_none()
        && link.session().account_of(user_id).is_some()
        && connection.tcp_tx.proto() >= voipc_protocol::types::LIVE_PATH_SINCE
    {
        let ask = connection
            .signal
            .lock()
            .map_err(|e| e.to_string())?
            .pending_sessions
            .insert(user_id);
        if ask {
            connection
                .tcp_tx
                .send(&ClientMessage::RequestPreKeyBundle {
                    target_user_id: user_id,
                })?;
        }
        return Err("Asked for their key. Try again in a moment.".into());
    }
    number
}

/// The authenticator app's QR code for an `otpauth://` link, drawn on this
/// device (an SVG from the relay would be markup the relay wrote).
#[tauri::command]
pub fn qr_svg(text: String) -> Result<String, String> {
    if !text.starts_with("otpauth://") || text.len() > 512 {
        return Err("not an authenticator link".into());
    }
    voipc_crypto::account::qr_svg(&text).ok_or_else(|| "could not draw the code".into())
}

/// The code (or a recovery code) for a sign-in waiting on one.
#[tauri::command]
pub async fn account_totp(
    state: State<'_, AppState>,
    server: String,
    code: String,
    recovery: Option<bool>,
) -> Result<(), String> {
    let waiting = state
        .totp_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&server);
    match waiting {
        Some(tx) => tx
            .send(TotpAnswer {
                code,
                recovery: recovery.unwrap_or(false),
            })
            .map_err(|_| "That sign-in is over.".to_string()),
        None => Err("No sign-in is waiting for a code.".into()),
    }
}

/// Ends a sign-in waiting for a code or a choice (the person closed the prompt).
#[tauri::command]
pub async fn account_cancel(state: State<'_, AppState>, server: String) -> Result<(), String> {
    state
        .totp_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&server);
    state
        .provider_answers
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&server);
    Ok(())
}

/// A new password for the account signed in on `server`: the current one,
/// and a code where the account has codes on. The answer comes back as
/// `account-reply` (`PasswordChanged`, or an `Error` for `PasswordChange`).
#[tauri::command]
pub async fn account_password_change(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    old: String,
    new: String,
    totp: Option<String>,
    recovery: Option<String>,
) -> Result<(), String> {
    password_ok(&new)?;
    let salt = {
        let connections = state.connections.read().await;
        let (_, link) = signed_in(&connections, &server)?;
        let salt = link.session().kdf_salt();
        salt
    };
    // Two stretches, off the async workers
    let (old_m, new_m) = tokio::task::spawn_blocking(move || {
        (stretch_salted(&old, &salt), stretch_salted(&new, &salt))
    })
    .await
    .map_err(|e| e.to_string())?;
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link
        .session()
        .password_change(&old_m, &new_m, totp, recovery);
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// A new recovery key for the account signed in on `server`, confirmed by its
/// password and a code where it has codes on; the old key stops working. It
/// also gives an account made before 1.3 its reset key (S-006). Returns the
/// key's text, which the page shows once the relay answers
/// `RecoveryKeyChanged` (as `account-reply`; an `Error` for
/// `RecoveryKeyNew` means it is not in force, and is never shown).
#[tauri::command]
pub async fn account_recovery_key_new(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    password: String,
    totp: Option<String>,
    recovery: Option<String>,
) -> Result<String, String> {
    let master = stretched(&state, &server, password).await?;
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let (a, key) = link
        .session()
        .recovery_key_new(master.as_deref(), totp, recovery);
    // A relay before 1.3 has no such request and would never answer
    for m in &a.send {
        encode_client_msg_for(m, connection.tcp_tx.proto()).map_err(|e| e.to_string())?;
    }
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(key)
}

/// Turns two-factor codes on: what `TotpSetup` sealed, a first code, and the password where
/// this device signed in with its own key ("" where it need not be proven again). `TotpEnabled`
/// answers as `account-reply`.
#[tauri::command]
pub async fn account_totp_enable(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    sealed: String,
    code: String,
    password: String,
) -> Result<(), String> {
    let master = stretched(&state, &server, password).await?;
    let connections = state.connections.read().await;
    let (connection, link) = signed_in(&connections, &server)?;
    let a = link.session().totp_enable(sealed, code, master.as_deref());
    run(&app, &server, &connection.tcp_tx, a).await;
    Ok(())
}

/// An account request on a signed-in connection (codes, the vault).
#[tauri::command]
pub async fn account_request(
    state: State<'_, AppState>,
    server: String,
    request: AccountRequest,
) -> Result<(), String> {
    let connections = state.connections.read().await;
    let (connection, _) = signed_in(&connections, &server)?;
    let message = ClientMessage::Account(request);
    #[cfg(not(target_os = "android"))]
    state
        .import
        .send_for_page(&server, &connection.tcp_tx, &message);
    #[cfg(target_os = "android")]
    crate::network::send_tcp_message_sync(&connection.tcp_tx, &message);
    Ok(())
}

#[derive(Serialize)]
pub struct RememberedDevice {
    server: String,
    name: String,
    relay_id: String,
}

/// The servers this device is remembered on, and as whom.
#[tauri::command]
pub async fn account_devices(state: State<'_, AppState>) -> Result<Vec<RememberedDevice>, String> {
    let chat = state.chat.read().await;
    Ok(chat
        .archive
        .devices
        .iter()
        .map(|d| RememberedDevice {
            server: d.server.clone(),
            name: d.name.clone(),
            relay_id: hex(&d.relay_id),
        })
        .collect())
}

/// Forget this device's key for an account here (the relay keeps its half
/// until it expires or the account removes it).
#[tauri::command]
pub async fn forget_device(
    state: State<'_, AppState>,
    server: String,
    name: String,
) -> Result<(), String> {
    state.forget_kept(&server);
    let mut chat = state.chat.write().await;
    // What it read there, and who it named as readers, goes with it.
    let relays: Vec<[u8; 16]> = chat
        .archive
        .devices
        .iter()
        .filter(|d| d.server == server && d.name == name)
        .map(|d| d.relay_id)
        .collect();
    for relay_id in relays {
        let key = memory_key(&relay_id, &name);
        chat.archive.cursors.remove(&key);
        chat.pending_reads.remove(&key);
    }
    chat.archive
        .devices
        .retain(|d| !(d.server == server && d.name == name));
    chat.dirty = true;
    Ok(())
}

#[cfg(test)]
mod tests {

    /// W3-10: the command's own check, which a hostile relay's page meets.
    #[test]
    fn the_command_opens_no_page_that_is_no_providers() {
        assert!(super::page_to_open("https://evil.example/oauth2/authorize?x").is_err());
        assert!(
            super::page_to_open("https://www.facebook.com/l.php?u=https://evil.example").is_err()
        );
        // The control
        assert!(super::page_to_open("https://discord.com/oauth2/authorize?client_id=1").is_ok());
    }
    use super::*;
    use voipc_protocol::codec::{encode_server_msg, PROTOCOL_VERSION};

    /// A machine that asked its other device, as the relay leaves it waiting.
    fn pairing() -> SignIn {
        let (mut m, _) = SignIn::start(
            "",
            Method::Provider {
                ticket: vec![],
                invite: None,
            },
            PROTOCOL_VERSION,
            "test",
        );
        m.on_message(&ServerMessage::AuthStep(AuthStep::ProviderSigned {
            relay_id: [1; 16],
            name: "luki".into(),
            claim: false,
            has_password: false,
            challenge: vec![0; 32],
            blobs: Vec::new(),
        }))
        .unwrap();
        m.pair_start().unwrap();
        m
    }

    fn nonce() -> ServerMessage {
        ServerMessage::AuthStep(AuthStep::PairNonce {
            nonce: voipc_crypto::pair::answer_key().1,
        })
    }

    /// Measured on Linux, Android and Windows: the sign-in died about 10 s after
    /// asking the other device, since the relay says nothing while a person walks over.
    #[tokio::test(start_paused = true)]
    async fn eleven_silent_seconds_end_no_pairing() {
        let (mut relay, mut recv) = tokio::io::duplex(4096);
        let wait = read_wait(&pairing());
        let reader = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            read(&mut recv, &mut buf, PROTOCOL_VERSION, wait).await
        });
        tokio::time::sleep(Duration::from_secs(11)).await;
        assert!(!reader.is_finished(), "{:?}", reader.await);
        relay
            .write_all(&encode_server_msg(&nonce()).unwrap())
            .await
            .unwrap();
        let msg = reader.await.unwrap().unwrap();
        assert!(matches!(
            msg,
            ServerMessage::AuthStep(AuthStep::PairNonce { .. })
        ));
    }

    /// The control: outside a pairing the usual bound holds, so a dead relay is noticed.
    #[tokio::test(start_paused = true)]
    async fn outside_a_pairing_a_silent_relay_still_times_out() {
        let (_relay, mut recv) = tokio::io::duplex(4096);
        let (mut m, _) = SignIn::start(
            "",
            Method::Provider {
                ticket: vec![],
                invite: None,
            },
            PROTOCOL_VERSION,
            "test",
        );
        let wait = read_wait(&m);
        let mut buf = BytesMut::new();
        let err = read(&mut recv, &mut buf, PROTOCOL_VERSION, wait)
            .await
            .unwrap_err();
        assert!(err.contains("Timed out"), "{err}");

        // And after a refused pairing, the wait is back to the usual one
        m = pairing();
        m.on_message(&ServerMessage::AuthStep(AuthStep::PairRefused {
            reason: "no".into(),
        }))
        .unwrap();
        assert_eq!(read_wait(&m), CONNECT_TIMEOUT);
    }

    /// The pairing's own bound, past the relay's two minutes.
    #[tokio::test(start_paused = true)]
    async fn a_pairing_wait_has_an_end_past_the_relays() {
        let (_relay, mut recv) = tokio::io::duplex(4096);
        let wait = read_wait(&pairing());
        let mut buf = BytesMut::new();
        let started = tokio::time::Instant::now();
        let err = read(&mut recv, &mut buf, PROTOCOL_VERSION, wait)
            .await
            .unwrap_err();
        assert!(err.contains("Timed out"), "{err}");
        assert!(started.elapsed() > Duration::from_secs(120));
    }

    /// W3-11: a Cancel on the new device has to reach this read: nothing else runs.
    #[tokio::test(start_paused = true)]
    async fn a_cancel_reaches_a_pairing_wait() {
        let (_relay, mut recv) = tokio::io::duplex(4096);
        let (tx, rx) = oneshot::channel();
        let wait = read_wait(&pairing());
        let reader = tokio::spawn(async move {
            let mut buf = BytesMut::new();
            or_cancelled(read(&mut recv, &mut buf, PROTOCOL_VERSION, wait), rx).await
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!reader.is_finished());
        drop(tx);
        assert_eq!(
            reader.await.unwrap().unwrap_err(),
            "Sign-in cancelled.",
            "as an answer given up on is"
        );
    }

    /// The control: an answer that comes first wins, with the Cancel unused.
    #[tokio::test]
    async fn an_answer_goes_through_or_cancelled() {
        let (mut relay, mut recv) = tokio::io::duplex(4096);
        let (_tx, rx) = oneshot::channel();
        relay
            .write_all(&encode_server_msg(&nonce()).unwrap())
            .await
            .unwrap();
        let mut buf = BytesMut::new();
        let msg = or_cancelled(
            read(&mut recv, &mut buf, PROTOCOL_VERSION, PAIR_READ_WAIT),
            rx,
        )
        .await
        .unwrap();
        assert!(matches!(
            msg,
            ServerMessage::AuthStep(AuthStep::PairNonce { .. })
        ));
    }

    #[test]
    fn the_new_answers_read_as_the_front_end_sends_them() {
        let same: ProviderAnswer = serde_json::from_str(r#"{"kind":"same","yes":true}"#).unwrap();
        assert!(matches!(same, ProviderAnswer::Same { yes: true }));
        let saved: ProviderAnswer = serde_json::from_str(r#"{"kind":"keysaved"}"#).unwrap();
        assert!(matches!(saved, ProviderAnswer::KeySaved));
    }

    #[test]
    fn a_reconnect_says_that_nobody_asked_for_it() {
        let read = |json: &str| match serde_json::from_str(json).unwrap() {
            AccountArgs::Device { auto } => auto,
            _ => panic!("not a device sign-in"),
        };
        assert!(read(r#"{"kind":"device","auto":true}"#));
        assert!(!read(r#"{"kind":"device"}"#), "by hand");
    }
}
