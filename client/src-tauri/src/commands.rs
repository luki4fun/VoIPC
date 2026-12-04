use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::PoisonError;

use serde::Serialize;
use tauri::{Emitter, State};

use l4f_audio::spatial::Listener;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::ProximityMode;

use crate::app_state::{conn, conn_mut, voice, voice_mut, AppState};
use crate::native_confirm::confirm_natively;
use crate::network;
use crate::network::roster::parse_proximity;
use crate::screenshare;

#[derive(Debug, Clone, Serialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
}

/// Connect to a VoIPC server. Returns the assigned user_id.
///
/// `address` is also the server id: every later command and event names this
/// server by exactly this string. Connecting an id that is already open
/// replaces that one connection and leaves every other server alone.
///
/// `accept_invalid_certs`: If true, accept self-signed/invalid TLS certificates.
/// Default should be false for security; set to true only for development.
#[tauri::command]
pub async fn connect(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    address: String,
    username: String,
    accept_invalid_certs: Option<bool>,
    // Sign in to an account on this server; `None` is a guest.
    account: Option<crate::account::AccountArgs>,
) -> Result<u32, String> {
    // Input validation
    if address.is_empty() || address.len() > 253 {
        return Err("address must be 1-253 characters".into());
    }
    // 32 for the name and 5 for its "#0000" tag; the server checks each part. A
    // provider's sign-in has no name yet: its answer decides the account.
    let named = !matches!(account, Some(crate::account::AccountArgs::Provider { .. }));
    if (named && username.is_empty()) || username.len() > 37 {
        return Err("username must be 1-32 characters".into());
    }

    // Install the ring crypto provider (idempotent — only the first call succeeds)
    let _ = rustls::crypto::ring::default_provider().install_default();

    // In the app's log too: on screen alone, below a short window's fold, it left nothing to
    // read afterwards (device pass)
    let host = address.clone();
    network::connect_to_server(
        &state,
        app_handle,
        address,
        username,
        accept_invalid_certs.unwrap_or(false),
        account,
    )
    .await
    .inspect_err(|e| tracing::warn!(server = %host, "connecting failed: {e}"))
}

/// Disconnect from one server. The others stay connected.
#[tauri::command]
pub async fn disconnect(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    server: String,
    // A reconnect clearing the way, not a person leaving: what it kept is for what comes next.
    keep_sessions: Option<bool>,
) -> Result<(), String> {
    // The user's own leave: a game may not bring them back with a hello after
    // a reconnect (S-030)
    state.user_moved.fetch_add(1, Ordering::Relaxed);
    // A cut comes this way too, on every reconnect try, and a run goes on after one with the
    // token it has. Only what is going stops: the page forgets when the person disconnects
    #[cfg(not(target_os = "android"))]
    state.import.stop(&server);
    // Out of the map under the lock, torn down outside it (see `teardown`).
    // Its Signal state goes with it: it lived on the connection.
    let connection = state.connections.write().await.remove(&server);
    if let Some(connection) = connection {
        // A person leaving: new pins go now, or they would be new again next time
        if !keep_sessions.unwrap_or(false) {
            crate::account::save_pins(&app_handle, &server, &connection).await;
        }
        network::teardown(&state, &app_handle, &server, connection).await;
        tracing::info!(server, "disconnected gracefully");
    }
    if !keep_sessions.unwrap_or(false) {
        state.forget_kept(&server);
    }
    Ok(())
}

/// Disconnect from every server, for a front end that is starting from scratch.
///
/// The connections live in this process, the list of them in the page: a
/// reloaded webview (a dev reload, or Android recreating the activity while
/// the process lives on) comes back knowing none of them, and one still
/// holding voice would go on playing and capturing with nothing on screen to
/// stop it.
#[tauri::command]
pub async fn disconnect_all(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    // Of every server, connected or not: a cut has taken its own out of the map, and the page
    // that could go on with its token is gone
    #[cfg(not(target_os = "android"))]
    state.import.forget_all();
    let all: Vec<_> = state.connections.write().await.drain().collect();
    for (server, connection) in all {
        network::teardown(&state, &app_handle, &server, connection).await;
        tracing::info!(server, "disconnected: the front end started over");
    }
    Ok(())
}

/// Join a channel by ID (with optional password).
#[tauri::command]
pub async fn join_channel(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    server: String,
    channel_id: u32,
    password: Option<String>,
) -> Result<(), String> {
    let mut conns = state.connections.write().await;
    let connection = conn_mut(&mut conns, &server)?;
    // Subscribing to a text channel is not a move: it costs neither the share
    // nor the watch. Only a voice join does.
    let is_text = connection
        .channels
        .lock()
        .map(|list| list.iter().any(|c| c.channel_id == channel_id && c.text))
        .unwrap_or(false);
    if !is_text && channel_id != 0 {
        network::ask_voice(&connection.voice_asked_at);
    }
    if !is_text {
        // The user's own move: a game's next `hello` may not undo it
        state.user_moved.fetch_add(1, Ordering::Relaxed);
    }
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::JoinChannel {
            channel_id,
            password,
        },
    )
    .await?;
    // Channel id, media key and sender-key state switch only when the server
    // confirms the move (UserList, handled in network.rs): a rejected join
    // (wrong password, channel full) must leave the current channel's voice
    // working.
    if is_text {
        return Ok(());
    }

    // Clean up screen share state when switching channels
    let capture = end_share_for_move(connection);
    // Waited for outside the lock: every other server's commands, PTT and
    // the readers' voice handover all take it.
    drop(conns);
    wait_for_capture(capture).await;
    // A leave is the user's to make, not the server's to confirm: the
    // microphone closes now (dive 6 F10)
    if channel_id == 0 {
        network::leave_voice_now(&state, &app, &server).await;
    }
    Ok(())
}

/// Our share and our watching end with a channel move: the flags drop here,
/// and the capture task is handed back to be waited for once the connections
/// lock is released.
fn end_share_for_move(
    connection: &mut crate::app_state::ActiveConnection,
) -> Option<tokio::task::JoinHandle<()>> {
    let mut capture = None;
    if connection.is_screen_sharing {
        connection
            .screen_share_active
            .store(false, Ordering::Relaxed);
        capture = connection.screen_capture_task.take();
        connection.capture_session = None;
        connection.is_screen_sharing = false;
        connection.share_viewers.store(0, Ordering::Relaxed);
    }
    connection.watching_user_id = None;
    connection
        .watching_user_id_shared
        .store(0, Ordering::Relaxed);
    capture
}

async fn wait_for_capture(capture: Option<tokio::task::JoinHandle<()>>) {
    if let Some(task) = capture {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;
    }
}

/// On mobile data or not, as the front end sees it: a large key job asks first, and fewer
/// sessions open at once.
#[tauri::command]
pub async fn set_metered(state: State<'_, AppState>, metered: bool) -> Result<(), String> {
    state.metered.store(metered, Ordering::Relaxed);
    for connection in state.connections.read().await.values() {
        connection
            .signal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .channels
            .live_set_metered(metered);
    }
    Ok(())
}

/// Unsubscribe from a text channel. Leaving a voice channel is still
/// `join_channel(0)` — the lobby is where you stand when you are nowhere.
#[tauri::command]
pub async fn leave_channel(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::LeaveChannel { channel_id },
    )
    .await
}

/// "Help hold keys for text channels" switched: every open connection offers to hold
/// keys, or stops (`GroupKeying::set_volunteer`). The setting itself is saved by
/// `set_config_bool`; the next connection reads it from there.
#[tauri::command]
pub async fn set_help_hold_keys(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    let links: Vec<crate::gk_net::GkLink> = state
        .connections
        .read()
        .await
        .iter()
        .map(|(server, c)| crate::gk_net::GkLink::of(&app_handle, server, c))
        .collect();
    for link in &links {
        crate::gk_net::set_volunteer(link, enabled).await;
    }
    Ok(())
}

/// Accept a channel invite.
#[tauri::command]
pub async fn accept_invite(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
) -> Result<(), String> {
    let mut conns = state.connections.write().await;
    let connection = conn_mut(&mut conns, &server)?;

    // Clean up screen share state before switching channels
    if connection.is_screen_sharing {
        let _ =
            network::send_tcp_message(&connection.tcp_tx, &ClientMessage::StopScreenShare).await;
    }
    let capture = end_share_for_move(connection);

    network::ask_voice(&connection.voice_asked_at);
    let sent = network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::AcceptInvite { channel_id },
    )
    .await;
    drop(conns);
    wait_for_capture(capture).await;
    sent
}

/// The file a message is to carry, as the front end hands it over, checked
/// as a receiver will check it: one that would arrive as no file is refused
/// here, rather than sent as a message with only its caption.
pub(crate) fn checked_file(
    file: Option<&serde_json::Value>,
) -> Result<Option<voipc_crypto::FileRef>, String> {
    file.map(|f| voipc_crypto::FileRef::checked(f).ok_or_else(|| "invalid file".to_string()))
        .transpose()
}

/// The user pressed push-to-talk (or switched to voice activation, which holds
/// it down for them). Callable from the Tauri command and the global shortcut.
pub(crate) async fn do_start_transmit(
    state: &AppState,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    state.ptt_user.store(true, Ordering::Relaxed);
    // Stamped before anything opens: a microphone opened for this press, or
    // already open between presses, sends from here on (network.rs PttGate)
    network::PTT_KEYS.set(true);
    let started = start_capture(state, app_handle, network::MicOpener::Press).await;
    if started.is_err() {
        forget_failed_press(&state.ptt_user, &state.ptt_sdk, &network::PTT_KEYS);
    }
    started
}

/// A press whose microphone did not open holds nothing (w3-warm review F1).
/// The UI shows no "Talking" for it and so never sends its release
/// (voice.ts), and a key left down would be one nothing lets go of. A game's
/// hold is the game's to release (its own release, its deadline, its
/// disconnect).
fn forget_failed_press(
    ptt_user: &std::sync::atomic::AtomicBool,
    ptt_sdk: &std::sync::atomic::AtomicBool,
    keys: &l4f_audio::voice_send::KeyLog,
) {
    ptt_user.store(false, Ordering::Relaxed);
    if !ptt_sdk.load(Ordering::Relaxed) {
        keys.set(false);
    }
}

/// The user let go. The microphone only actually closes if a game is not also
/// holding it — and a game's release never closes it while the user is holding
/// it either. Two holders, one microphone, and neither can cut the other off.
pub(crate) async fn do_stop_transmit(state: &AppState) -> Result<(), String> {
    state.ptt_user.store(false, Ordering::Relaxed);
    if state.ptt_sdk.load(Ordering::Relaxed) {
        return Ok(());
    }
    network::PTT_KEYS.set(false);
    release_capture(state).await
}

/// What push-to-talk does with the microphone in a voice channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MicPlan {
    /// Open between presses (desktop, 1.15).
    Open,
    /// Closed now: muted, deafened, or lent to the mic test.
    Close,
    /// Left as it is: another mode's, a press still held on a deafened
    /// call (it closes at the release), or a host that opens per press.
    Leave,
}

/// The push-to-talk microphone's rule (owner decision 1 for 1.15: "muted"
/// means "microphone off", and the OS indicator says so). In push-to-talk on
/// desktop the microphone stays open between presses, unless muted, deafened
/// or lent to the mic test. Mute closes it even under a held key; deafen and
/// the mic test wait for the release.
fn ptt_mic_plan(
    warm: bool,
    mode: crate::app_state::VoiceMode,
    muted: bool,
    deafened: bool,
    mic_test: bool,
    held: bool,
) -> MicPlan {
    if !warm || mode != crate::app_state::VoiceMode::Ptt {
        MicPlan::Leave
    } else if muted {
        MicPlan::Close
    } else if deafened || mic_test {
        if held {
            MicPlan::Leave
        } else {
            MicPlan::Close
        }
    } else {
        MicPlan::Open
    }
}

fn mic_plan(state: &AppState) -> MicPlan {
    ptt_mic_plan(
        network::WARM_PTT,
        crate::app_state::VoiceMode::from_u8(state.voice_mode.load(Ordering::Relaxed)),
        state.is_muted.load(Ordering::Relaxed),
        state.is_deafened.load(Ordering::Relaxed),
        state.mic_test_active.load(Ordering::Relaxed),
        network::PTT_KEYS.held(),
    )
}

/// Whether push-to-talk keeps the microphone open between presses now.
fn keep_mic_open(state: &AppState) -> bool {
    mic_plan(state) == MicPlan::Open
}

/// The key came up (the user's, or the last game's hold). A microphone kept
/// open for the call stays open: its capture task sends what was captured
/// before the release, then the end of the transmission, by itself. Any
/// other closes now, as it always did.
async fn release_capture(state: &AppState) -> Result<(), String> {
    if keep_mic_open(state) {
        return Ok(());
    }
    stop_capture(state).await
}

/// Push-to-talk on desktop keeps the microphone open in a voice channel, and
/// closed while muted, deafened or lent to the mic test. This brings it there
/// after any of those changed: the seat confirmed, mute, deafen, the mode,
/// the mic test. A deafen while the key is down closes it at the release.
pub(crate) async fn settle_ptt_mic(state: &AppState, app_handle: tauri::AppHandle) {
    match mic_plan(state) {
        // Refused, and rightly, outside a voice channel. Opened for the
        // call, not for a press: it sends from the next press it sees
        MicPlan::Open => {
            let _ = start_capture(state, app_handle, network::MicOpener::Call).await;
        }
        MicPlan::Close => {
            let _ = stop_capture(state).await;
        }
        MicPlan::Leave => {}
    }
}

/// A game pressing (or releasing) push-to-talk for the user, because they
/// pressed their in-game radio key.
///
/// Off by default and refused unless the user has turned it on — see
/// `sdk_transmit_allowed`. Everything else about it is deliberately the same
/// path the key takes, so mute still wins, the indicator still lights, and
/// there is no second way to open a microphone in this codebase.
pub(crate) async fn sdk_set_transmit(
    state: &AppState,
    app_handle: tauri::AppHandle,
    on: bool,
) -> Result<(), String> {
    state.ptt_sdk.store(on, Ordering::Relaxed);
    // Deliberately *not* `ptt-global-pressed`/`-released`: those two are the
    // user's own key, and the UI stops its capture only while it believes it is
    // transmitting. A game's release firing them made the UI forget a key the
    // user was still holding, so their own release stopped nothing — a hot mic
    // out of a mod merely connecting. `sdk-transmit` is the game's indicator.
    let _ = app_handle.emit("sdk-transmit", serde_json::json!({ "held": on }));
    if on {
        network::PTT_KEYS.set(true);
        start_capture(state, app_handle, network::MicOpener::Press).await
    } else if state.ptt_user.load(Ordering::Relaxed) {
        Ok(()) // the user is still holding their own key
    } else {
        network::PTT_KEYS.set(false);
        release_capture(state).await
    }
}

async fn start_capture(
    state: &AppState,
    app_handle: tauri::AppHandle,
    opener: network::MicOpener,
) -> Result<(), String> {
    let _gate = state.mic_gate.lock().await;
    let mut conns = state.connections.write().await;
    let connection = voice_mut(state, &mut conns)?;

    if connection.transmitting.load(Ordering::Relaxed) {
        return Ok(()); // Already transmitting
    }

    if connection.current_channel_id.load(Ordering::Relaxed) == 0 {
        return Err("Join a voice channel first".into());
    }

    if connection.is_muted.load(Ordering::Relaxed) {
        return Ok(()); // Don't transmit while muted
    }

    let input_device = state.config().input_device.clone();

    connection.transmitting.store(true, Ordering::Relaxed);

    let (opened_tx, opened) = tokio::sync::oneshot::channel();
    let task = network::spawn_capture_encode_task(
        input_device,
        connection.session_id,
        connection.transmitting.clone(),
        connection.voice_tx.clone(),
        connection.current_media_key.clone(),
        connection.current_channel_id.clone(),
        connection.voice_mode.clone(),
        connection.vad_threshold_db.clone(),
        connection.current_audio_level.clone(),
        connection.noise_suppression.clone(),
        connection.is_muted.clone(),
        connection.voice_sequence.clone(),
        state.sender_lane.clone(),
        state.input_gain.clone(),
        app_handle,
        std::sync::Arc::from(connection.server_address.as_str()),
        opener,
        opened_tx,
    );
    connection.capture_task = Some(task);
    drop(conns);

    // A microphone that did not open is this press's error, so the page does
    // not show "Talking" over it (D1-05). A device slow to open is let be
    if let Ok(Ok(Err(why))) = tokio::time::timeout(std::time::Duration::from_secs(5), opened).await
    {
        return Err(why);
    }
    tracing::info!("microphone open — capture started");
    Ok(())
}

/// Stop the microphone wherever it is open. Never an error: whatever is not
/// transmitting is already stopped, and voice may have moved on since.
async fn stop_capture(state: &AppState) -> Result<(), String> {
    let _gate = state.mic_gate.lock().await;
    let (task, session_id, voice_tx, voice_sequence) = {
        let mut conns = state.connections.write().await;
        let Some(connection) = conns
            .values_mut()
            .find(|c| c.transmitting.load(Ordering::Relaxed))
        else {
            return Ok(()); // Not transmitting
        };
        // Signal the capture task to stop
        connection.transmitting.store(false, Ordering::Relaxed);
        (
            connection.capture_task.take(),
            connection.session_id,
            connection.voice_tx.clone(),
            connection.voice_sequence.clone(),
        )
    };

    // Wait for the capture task to finish, with `connections` free
    if let Some(task) = task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
    }

    // Send EndOfTransmission so other clients know we stopped talking. After
    // the join, so it lands behind the last voice frame. It says where the
    // next phrase starts, and is repeated (network.rs `end_of_transmission`).
    let eot = crate::network::end_of_transmission(session_id, &voice_sequence, &voice_tx);
    let _ = voice_tx.send(eot).await;

    tracing::info!("microphone closed — capture stopped");
    Ok(())
}

/// Start transmitting voice (PTT pressed).
#[tauri::command]
pub async fn start_transmit(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    do_start_transmit(&state, app).await
}

/// Stop transmitting voice (PTT released).
#[tauri::command]
pub async fn stop_transmit(state: State<'_, AppState>) -> Result<(), String> {
    do_stop_transmit(&state).await
}

/// Check if a JS KeyboardEvent.code string is a recognized key code.
fn is_valid_key_code(code: &str) -> bool {
    matches!(
        code,
        "Space"
            | "Tab"
            | "Escape"
            | "CapsLock"
            | "KeyA"
            | "KeyB"
            | "KeyC"
            | "KeyD"
            | "KeyE"
            | "KeyF"
            | "KeyG"
            | "KeyH"
            | "KeyI"
            | "KeyJ"
            | "KeyK"
            | "KeyL"
            | "KeyM"
            | "KeyN"
            | "KeyO"
            | "KeyP"
            | "KeyQ"
            | "KeyR"
            | "KeyS"
            | "KeyT"
            | "KeyU"
            | "KeyV"
            | "KeyW"
            | "KeyX"
            | "KeyY"
            | "KeyZ"
            | "Digit0"
            | "Digit1"
            | "Digit2"
            | "Digit3"
            | "Digit4"
            | "Digit5"
            | "Digit6"
            | "Digit7"
            | "Digit8"
            | "Digit9"
            | "F1"
            | "F2"
            | "F3"
            | "F4"
            | "F5"
            | "F6"
            | "F7"
            | "F8"
            | "F9"
            | "F10"
            | "F11"
            | "F12"
            | "ShiftLeft"
            | "ShiftRight"
            | "ControlLeft"
            | "ControlRight"
            | "AltLeft"
            | "AltRight"
            | "Backquote"
            | "Minus"
            | "Equal"
            | "BracketLeft"
            | "BracketRight"
            | "Backslash"
            | "Semicolon"
            | "Quote"
            | "Comma"
            | "Period"
            | "Slash"
    )
}

/// Parse a PTT binding string like "Ctrl+Space" or "ControlLeft" into a PttBinding.
pub(crate) fn parse_ptt_binding(binding_str: &str) -> Option<crate::app_state::PttBinding> {
    let parts: Vec<&str> = binding_str.split('+').collect();
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut key_code = "";

    for part in &parts {
        match *part {
            "Ctrl" => ctrl = true,
            "Alt" => alt = true,
            "Shift" => shift = true,
            code => key_code = code,
        }
    }

    if !is_valid_key_code(key_code) {
        return None;
    }

    Some(crate::app_state::PttBinding {
        ctrl,
        alt,
        shift,
        code: key_code.to_string(),
    })
}

/// Change the PTT key binding. Updates both settings and the shared binding for the global key listener.
#[tauri::command]
pub async fn set_ptt_key(state: State<'_, AppState>, key_code: String) -> Result<(), String> {
    // Parse and validate the binding
    let binding = parse_ptt_binding(&key_code)
        .ok_or_else(|| format!("Unsupported key binding: {key_code}"))?;

    // Update the shared PttBinding for the global key listener
    {
        let mut ptt = state.ptt_binding.write().unwrap();
        *ptt = binding;
    }

    // Persist to config
    {
        let mut config = state.config();
        config.ptt_key = key_code.clone();
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }

    tracing::info!("PTT key changed to: {key_code}");
    Ok(())
}

/// Shared logic for the optional global toggle hotkeys (empty string = unbind).
fn set_toggle_key(
    binding_slot: &std::sync::RwLock<Option<crate::app_state::PttBinding>>,
    key_code: &str,
) -> Result<Option<String>, String> {
    if key_code.is_empty() {
        *binding_slot.write().unwrap() = None;
        return Ok(None);
    }
    let binding = parse_ptt_binding(key_code)
        .ok_or_else(|| format!("Unsupported key binding: {key_code}"))?;
    *binding_slot.write().unwrap() = Some(binding);
    Ok(Some(key_code.to_string()))
}

/// Set (or clear, with an empty string) the global mute-toggle hotkey.
#[tauri::command]
pub fn set_mute_key(state: State<'_, AppState>, key_code: String) -> Result<(), String> {
    let stored = set_toggle_key(&state.mute_binding, &key_code)?;
    let mut config = state.config();
    config.mute_key = stored;
    if let Err(e) = crate::config::save_config(&config) {
        tracing::warn!("Failed to save config: {e}");
    }
    Ok(())
}

/// Store the UI's appearance preferences verbatim.
///
/// The one bulk setter in here, and the reason it is allowed to be one is that
/// nothing on this side reads the value — see the `ui_prefs` field for the
/// argument. The frontend's `stores/ui-prefs.ts` is its single writer and
/// debounces, so this is not called per keystroke of a colour picker.
///
/// Only an object is accepted. A stray array or number would still round-trip,
/// but it would mean the frontend lost track of the shape, and a config file
/// that has to be hand-repaired later is worse than a rejected call now.
#[tauri::command]
pub fn set_ui_prefs(state: State<'_, AppState>, prefs: serde_json::Value) -> Result<(), String> {
    if !prefs.is_object() {
        return Err("ui_prefs must be an object".into());
    }
    let mut config = state.config();
    config.ui_prefs = prefs;
    crate::config::save_config(&config)
}

/// Set (or clear, with an empty string) the global deafen-toggle hotkey.
#[tauri::command]
pub fn set_deafen_key(state: State<'_, AppState>, key_code: String) -> Result<(), String> {
    let stored = set_toggle_key(&state.deafen_binding, &key_code)?;
    let mut config = state.config();
    config.deafen_key = stored;
    if let Err(e) = crate::config::save_config(&config) {
        tracing::warn!("Failed to save config: {e}");
    }
    Ok(())
}

/// Set PTT hold mode. When true, for combo bindings (e.g. Ctrl+Space), holding the modifier
/// keeps PTT active after releasing the trigger key. When false, releasing the trigger key
/// immediately stops PTT.
#[tauri::command]
pub async fn set_ptt_hold_mode(state: State<'_, AppState>, hold_mode: bool) -> Result<(), String> {
    state.ptt_hold_mode.store(hold_mode, Ordering::Relaxed);
    {
        let mut config = state.config();
        config.ptt_hold_mode = hold_mode;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    tracing::info!("PTT hold mode set to: {hold_mode}");
    Ok(())
}

/// Toggle self-mute. One flag for every server, and each of them is told:
/// the user is muted, not their seat on one server.
#[tauri::command]
pub async fn toggle_mute(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<bool, String> {
    let new_muted = !state.is_muted.fetch_xor(true, Ordering::Relaxed);
    mute_changed(&state, app, new_muted).await;
    Ok(new_muted)
}

/// Set self-mute (it never toggles, so asking twice is the same as once).
/// Android mutes for a phone call through this: a toggle there could
/// unmute somebody whose own tap raced it (1.15 wave 4).
#[tauri::command]
pub async fn set_mute(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    muted: bool,
) -> Result<bool, String> {
    if set_flag(&state.is_muted, muted) {
        mute_changed(&state, app, muted).await;
    }
    Ok(muted)
}

/// Set a flag; whether it changed. One atomic step, so a toggle racing it
/// lands wholly before or wholly after it, never in between.
fn set_flag(flag: &std::sync::atomic::AtomicBool, value: bool) -> bool {
    flag.swap(value, Ordering::Relaxed) != value
}

/// What follows a change of the mute flag: the microphone, the SDK, every
/// server, the config.
async fn mute_changed(state: &AppState, app: tauri::AppHandle, new_muted: bool) {
    // Push-to-talk: muted closes the microphone (the OS indicator goes off),
    // unmuted opens it again for the next press
    settle_ptt_mic(state, app).await;
    {
        let conns = state.connections.read().await;
        // A game showing a muted marker learns about it here; the server's
        // own broadcast never comes back to us
        if let Ok(v) = voice(state, &conns) {
            state.sdk_event(crate::app_state::SdkEvent::Muted {
                user_id: v.user_id,
                muted: new_muted,
            });
        }
        for connection in conns.values() {
            let _ = network::send_tcp_message(
                &connection.tcp_tx,
                &ClientMessage::SetMuted { muted: new_muted },
            )
            .await;
        }
    }
    // Persist
    {
        let mut config = state.config();
        config.muted = new_muted;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
}

/// Toggle self-deafen, on every server alike (see `toggle_mute`).
#[tauri::command]
pub async fn toggle_deafen(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<bool, String> {
    let new_deafened = !state.is_deafened.fetch_xor(true, Ordering::Relaxed);
    // Push-to-talk: deafened closes the microphone between presses
    settle_ptt_mic(&state, app).await;
    {
        let conns = state.connections.read().await;
        if let Ok(v) = voice(&state, &conns) {
            state.sdk_event(crate::app_state::SdkEvent::Deafened {
                user_id: v.user_id,
                deafened: new_deafened,
            });
        }
        for connection in conns.values() {
            let _ = network::send_tcp_message(
                &connection.tcp_tx,
                &ClientMessage::SetDeafened {
                    deafened: new_deafened,
                },
            )
            .await;
        }
    }
    // Persist
    {
        let mut config = state.config();
        config.deafened = new_deafened;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    Ok(new_deafened)
}

/// Send a ping to measure latency.
#[tauri::command]
pub async fn ping(state: State<'_, AppState>, server: String) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    network::send_tcp_message(&connection.tcp_tx, &ClientMessage::Ping { timestamp }).await
}

/// Get available audio input devices.
#[tauri::command]
pub fn get_input_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    let devices = l4f_audio::device::list_input_devices().map_err(|e| e.to_string())?;
    Ok(devices
        .into_iter()
        .map(|d| AudioDeviceInfo {
            name: d.name,
            is_default: d.is_default,
        })
        .collect())
}

/// Get available audio output devices.
#[tauri::command]
pub fn get_output_devices() -> Result<Vec<AudioDeviceInfo>, String> {
    let devices = l4f_audio::device::list_output_devices().map_err(|e| e.to_string())?;
    Ok(devices
        .into_iter()
        .map(|d| AudioDeviceInfo {
            name: d.name,
            is_default: d.is_default,
        })
        .collect())
}

/// Set the active input device.
#[tauri::command]
pub async fn set_input_device(
    state: State<'_, AppState>,
    device_name: String,
) -> Result<(), String> {
    {
        let mut config = state.config();
        config.input_device = Some(device_name);
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    // A capture running now moves to it (network.rs; the call goes on)
    network::INPUT_DEVICE_CHANGES.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Set the active output device. Applies live: the mixer task rebuilds the
/// playback stream on its next tick.
#[tauri::command]
pub async fn set_output_device(
    state: State<'_, AppState>,
    device_name: String,
) -> Result<(), String> {
    {
        let mut config = state.config();
        config.output_device = Some(device_name.clone());
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    // Every connection: only the voice one holds a stream to rebuild, but
    // the others open theirs from this when voice comes to them.
    for connection in state.connections.read().await.values() {
        if let Ok(mut live) = connection.output_device_live.lock() {
            *live = Some(device_name.clone());
        }
        connection.playback_restart.store(true, Ordering::Relaxed);
    }
    Ok(())
}

/// Set output volume (0.0 to 1.0).
#[tauri::command]
pub async fn set_volume(state: State<'_, AppState>, volume: f32) -> Result<(), String> {
    let clamped = volume.clamp(0.0, 1.0);
    {
        let mut config = state.config();
        config.volume = clamped;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    // Apply live — the mixer reads this every tick
    state
        .master_volume
        .store(clamped.to_bits(), Ordering::Relaxed);
    Ok(())
}

/// The WebView's side of the `share view:` line (view_timing.rs): every 2 s while it draws
/// a watched share.
#[tauri::command]
pub async fn report_view_timing(
    state: State<'_, AppState>,
    report: crate::view_timing::ViewReport,
) -> Result<(), String> {
    // A WebView that decodes the share itself knows its size; the stats show it
    if report.resolution != 0 {
        let conns = state.connections.read().await;
        if let Ok(c) = voice(&state, &conns) {
            c.screen_video_resolution
                .store(report.resolution, Ordering::Relaxed);
        }
    }
    crate::view_timing::view(report);
    Ok(())
}

/// The share codecs this WebView decodes itself (1.13, Android): a watch of one of them
/// comes to it over `voipcframe` (view_queue.rs) instead of the native decoder.
#[tauri::command]
pub async fn set_view_decoder(codecs: Vec<String>) {
    crate::view_queue::set_codecs(&codecs);
}

/// The WebView cannot show the share it was handed: the native decoder takes it over from
/// its next keyframe.
#[tauri::command]
pub async fn view_fallback() {
    crate::view_queue::native();
}

/// (played, lost, voice frames, concealed, network-lost, uplink percent)
type VoiceStats = (u32, u32, u32, u32, u32, Option<u32>);

/// Voice receive stats since connect: (frames_played, frames_lost) of every
/// lane, screen-share audio included, as before 1.15.0 (the self-test's lanes
/// read these two); then the connection bars' counts of voice lanes only:
/// (voice frames, of those concealed, of those lost by the network), see
/// `network::VoiceQuality`; then our own voice's loss on the way to the server,
/// percent (1.15.0). The UI polls this and judges 2 s windows.
#[tauri::command]
pub async fn get_voice_stats(state: State<'_, AppState>) -> Result<VoiceStats, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let q = &connection.voice_quality;
    Ok((
        connection.voice_frames_played.load(Ordering::Relaxed),
        connection.voice_frames_lost.load(Ordering::Relaxed),
        q.frames.load(Ordering::Relaxed),
        q.concealed.load(Ordering::Relaxed),
        q.network_lost.load(Ordering::Relaxed),
        // Our voice lost on the way to the server, percent, as the relay counts it
        // (protocol 27); none from an older relay or while we are not talking
        q.uplink_percent(crate::screenshare::epoch_ms()),
    ))
}

/// The call's numbers for the stats panel (1.15 T5.1): counts since this
/// connection was made, all from this device; nothing here goes on the wire.
#[derive(serde::Serialize, Debug, Default, PartialEq, Eq)]
pub struct CallStats {
    /// Voice frames played: decoded, rebuilt, or concealed.
    pub frames: u32,
    /// Of those, frames whose own packet the network lost.
    pub network_lost: u32,
    /// Lost frames rebuilt from the next packet's in-band FEC.
    pub fec: u32,
    /// Lost frames rebuilt from a later packet's DRED.
    pub dred: u32,
    /// Lost frames concealed (Opus PLC), stalls not included.
    pub plc: u32,
    /// Frames concealed while a late packet was not here yet.
    pub stall: u32,
    /// Stalls that ran past the bridge (the lane buffered again).
    pub rebuffers: u32,
    /// Holes the playback device found (each once, empty reads included).
    pub underruns: u32,
    /// The deepest voice lane's jitter buffer target now, in milliseconds.
    pub jitter_ms: u32,
    /// Our voice lost on the way to the server, percent; none from an older
    /// relay or while we are not talking.
    pub uplink_percent: Option<u32>,
    /// The same summary's listeners of our voice, and of those the lossy ones.
    pub listeners: Option<u32>,
    pub lossy_listeners: Option<u32>,
}

impl CallStats {
    pub(crate) fn of(q: &crate::network::VoiceQuality, now_ms: u64) -> Self {
        let load = |a: &std::sync::atomic::AtomicU32| a.load(Ordering::Relaxed);
        let rebuilt = load(&q.rebuilt);
        let dred = load(&q.dred).min(rebuilt);
        let concealed = load(&q.concealed);
        let stall = load(&q.stalls).min(concealed);
        let listeners = q.listeners(now_ms);
        Self {
            frames: load(&q.frames),
            network_lost: load(&q.network_lost),
            fec: rebuilt - dred,
            dred,
            plc: concealed - stall,
            stall,
            rebuffers: load(&q.rebuffers),
            underruns: load(&q.underruns),
            jitter_ms: load(&q.jitter_frames) * 20,
            uplink_percent: q.uplink_percent(now_ms),
            listeners: listeners.map(|l| l.0),
            lossy_listeners: listeners.map(|l| l.1),
        }
    }
}

/// The call's numbers for the stats panel ([`CallStats`]).
#[tauri::command]
pub async fn get_call_stats(state: State<'_, AppState>) -> Result<CallStats, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    Ok(CallStats::of(
        &connection.voice_quality,
        crate::screenshare::epoch_ms(),
    ))
}

/// Set the capture-side mic gain (1.0 = unity). Applies live — the audio
/// callback reads it per buffer.
#[tauri::command]
pub fn set_input_gain(state: State<'_, AppState>, gain: f32) -> Result<(), String> {
    let clamped = gain.clamp(0.0, 4.0);
    state.input_gain.store(clamped.to_bits(), Ordering::Relaxed);
    let mut config = state.config();
    config.input_gain = clamped;
    if let Err(e) = crate::config::save_config(&config) {
        tracing::warn!("Failed to save config: {e}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Screen share commands
// ---------------------------------------------------------------------------

/// Start screen sharing — opens the XDG Desktop Portal screen picker, then
/// sends the TCP announcement. Capture task is NOT started yet; it begins when
/// Return the current platform name ("linux" or "windows").
#[tauri::command]
pub fn get_platform() -> String {
    std::env::consts::OS.to_string()
}

/// Enumerate available displays for screen capture.
#[tauri::command]
pub fn enumerate_displays() -> Vec<screenshare::DisplayInfo> {
    screenshare::enumerate_displays()
}

/// Enumerate available windows for screen capture.
#[tauri::command]
pub fn enumerate_windows() -> Vec<screenshare::WindowInfo> {
    screenshare::enumerate_windows()
}

/// Start sharing the screen — opens the capture session for the selected source.
/// The actual capture task starts lazily when
/// the frontend receives `viewer-count-changed` with count > 0.
#[tauri::command]
pub async fn start_screen_share(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    source_type: String,
    source_id: String,
    resolution: u16,
    _fps: u32,
    again: Option<bool>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (
            window,
            state,
            source_type,
            source_id,
            resolution,
            _fps,
            again,
        );
        return Err("Screen sharing is not available on Android".into());
    }

    #[cfg(not(target_os = "android"))]
    {
        // Open the screen capture session for the selected source.
        // This must happen BEFORE acquiring the connection lock because it may await
        // user interaction (e.g. portal dialog on Linux).
        // (fps is stored in the frontend and passed to start_screen_capture later)
        let session = capture_session(&window, &state, &source_type, &source_id, again).await?;

        let mut conns = state.connections.write().await;
        let connection = voice_mut(&state, &mut conns)?;

        if connection.current_channel_id.load(Ordering::Relaxed) == 0 {
            return Err("Join a voice channel first".into());
        }

        if connection.is_screen_sharing {
            return Err("Already screen sharing".into());
        }

        connection.capture_session = Some(session);

        // Fixed for the life of this share: viewers are told this codec when
        // they start watching, and a source switch keeps encoding in it.
        let codec = crate::app_state::share_codec_from_str(&state.config().screen_share_codec);
        connection.screen_share_codec = codec;
        // A new share starts unwatched; the server counts its viewers afresh
        connection.share_viewers.store(0, Ordering::Relaxed);

        network::send_tcp_message(
            &connection.tcp_tx,
            &ClientMessage::StartScreenShare {
                source: "portal".into(),
                resolution,
                codec,
            },
        )
        .await?;

        connection.is_screen_sharing = true;
        Ok(())
    }
}

/// Stop screen sharing — stops capture, closes portal session, sends TCP stop.
#[tauri::command]
pub async fn stop_screen_share(state: State<'_, AppState>) -> Result<(), String> {
    let _gate = state.share_gate.lock().await;
    let (task, session) = {
        let mut conns = state.connections.write().await;
        let connection = voice_mut(&state, &mut conns)?;

        if !connection.is_screen_sharing {
            return Ok(());
        }

        // Stop the capture task
        connection
            .screen_share_active
            .store(false, Ordering::Relaxed);
        connection.share_viewers.store(0, Ordering::Relaxed);

        network::send_tcp_message(&connection.tcp_tx, &ClientMessage::StopScreenShare).await?;
        connection.is_screen_sharing = false;
        (
            connection.screen_capture_task.take(),
            connection.capture_session.take(),
        )
    };
    wait_for_capture(task).await;
    // Close the capture session (stops screen capture) once nothing reads it
    drop(session);
    Ok(())
}

/// The capture session for a share. On Linux through the portal with its "Share again"
/// token (`again`: restore the last choice without the dialog), and the token it gives back
/// kept for next time; elsewhere the picked source.
#[cfg(not(target_os = "android"))]
async fn capture_session(
    window: &tauri::WebviewWindow,
    state: &AppState,
    source_type: &str,
    source_id: &str,
    again: Option<bool>,
) -> Result<screenshare::CaptureSession, String> {
    #[cfg(target_os = "linux")]
    {
        let _ = source_id;
        let stored = state.config().screencast_restore_token.clone();
        let parent = screenshare::x11_parent(window);
        let (session, change) =
            screenshare::share_session(source_type, stored, again.unwrap_or(false), parent).await?;
        if let Some(token) = change {
            let mut cfg = state.config();
            cfg.screencast_restore_token = token;
            if let Err(e) = crate::config::save_config(&cfg) {
                tracing::warn!("could not keep the share's restore token: {e}");
            }
        }
        Ok(session)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (window, state, again);
        screenshare::request_screencast(source_type, source_id).await
    }
}

/// A picture of a share source for the picker (Windows): its still and, for a window, its
/// icon. Given up after 300 ms (a window that answers slowly gets its icon from the list's
/// next refresh, or none); elsewhere nothing, as the system's own picker shows them.
#[tauri::command]
pub async fn source_preview(source_type: String, source_id: String) -> screenshare::SourcePicture {
    #[cfg(target_os = "windows")]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        // Its own thread: a window that blocks in PrintWindow is left to finish alone
        std::thread::spawn(move || {
            let _ = tx.send(screenshare::source_picture(&source_type, &source_id));
        });
        tokio::task::spawn_blocking(move || {
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (source_type, source_id);
        screenshare::SourcePicture::default()
    }
}

/// Whether "Share again" can restore the last screen or window without the portal's dialog.
#[tauri::command]
pub fn share_again_known(state: State<'_, AppState>) -> bool {
    state
        .config()
        .screencast_restore_token
        .as_deref()
        .is_some_and(|t| !t.is_empty())
}

/// Forget the remembered screen or window: the next share asks the portal again.
#[tauri::command]
pub fn forget_share_again(state: State<'_, AppState>) -> Result<(), String> {
    let mut cfg = state.config();
    cfg.screencast_restore_token = None;
    crate::config::save_config(&cfg)
}

/// Start watching another user's screen share.
#[tauri::command]
pub async fn watch_screen_share(
    state: State<'_, AppState>,
    sharer_user_id: u32,
) -> Result<(), String> {
    let mut conns = state.connections.write().await;
    let connection = voice_mut(&state, &mut conns)?;

    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::WatchScreenShare { sharer_user_id },
    )
    .await?;

    connection.watching_user_id = Some(sharer_user_id);
    connection
        .watching_user_id_shared
        .store(sharer_user_id, Ordering::Relaxed);

    // Reset receiver stats for this new viewing session
    connection
        .screen_video_frames_received
        .store(0, Ordering::Relaxed);
    connection
        .screen_video_frames_dropped
        .store(0, Ordering::Relaxed);
    connection
        .screen_video_bytes_received
        .store(0, Ordering::Relaxed);
    connection
        .screen_video_resolution
        .store(0, Ordering::Relaxed);

    Ok(())
}

/// Open the share viewer in its own window, or bring it to the front.
///
/// Made here rather than by the page: a webview allowed to create windows can
/// open one on any URL, with VoIPC's own frame around it (H4-16).
///
/// Async, and it must stay so: a synchronous command runs on the main thread,
/// and building a webview window there deadlocks on Windows (Tauri's own
/// warning on `WebviewWindowBuilder::build`). As a plain `fn` it did, from
/// 1.0.0: a blank window, and every command after it hung, mute and Stop
/// watching and Quit included, until the process was killed.
#[tauri::command]
pub async fn open_share_popout(app: tauri::AppHandle, sharer_name: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, sharer_name);
        Err("A second window is not available on Android".into())
    }
    #[cfg(not(target_os = "android"))]
    {
        use tauri::Manager;
        const LABEL: &str = crate::screenshare::POPOUT_LABEL;
        if let Some(win) = app.get_webview_window(LABEL) {
            return win.set_focus().map_err(|e| e.to_string());
        }
        let mut url = tauri::Url::parse("app://localhost/index.html").map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("popout", "screenshare")
            .append_pair("sharer_name", &sharer_name);
        let path = format!("index.html?{}", url.query().unwrap_or_default());
        tauri::WebviewWindowBuilder::new(&app, LABEL, tauri::WebviewUrl::App(path.into()))
            .title(format!("{sharer_name}'s screen - VoIPC"))
            .inner_size(800.0, 600.0)
            .center()
            .build()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Stop watching the current screen share.
#[tauri::command]
pub async fn stop_watching_screen_share(state: State<'_, AppState>) -> Result<(), String> {
    let mut conns = state.connections.write().await;
    let connection = voice_mut(&state, &mut conns)?;

    if connection.watching_user_id.is_none() {
        return Ok(()); // Already not watching
    }

    network::send_tcp_message(&connection.tcp_tx, &ClientMessage::StopWatchingScreenShare).await?;
    crate::view_queue::native();
    connection.watching_user_id = None;
    connection
        .watching_user_id_shared
        .store(0, Ordering::Relaxed);
    Ok(())
}

/// Toggle screen share audio on/off. Returns the new enabled state.
#[tauri::command]
pub async fn toggle_screen_audio(state: State<'_, AppState>) -> Result<bool, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let was_enabled = connection
        .screen_audio_enabled
        .fetch_xor(true, Ordering::Relaxed);
    let now_enabled = !was_enabled;
    tracing::info!(
        "Screen audio toggled: {}",
        if now_enabled { "on" } else { "off" }
    );
    Ok(now_enabled)
}

/// Returns (send_count, recv_count) for screen audio packet counters.
/// Frontend polls this to determine if screen audio is actively flowing.
#[tauri::command]
pub async fn get_screen_audio_status(state: State<'_, AppState>) -> Result<(u32, u32), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let send = connection.screen_audio_send_count.load(Ordering::Relaxed);
    let recv = connection.screen_audio_recv_count.load(Ordering::Relaxed);
    Ok((send, recv))
}

/// Returns screen share video stats for the frontend stats overlay.
/// (frames_sent, bytes_sent, frames_received, frames_dropped, bytes_received, resolution_packed)
/// resolution_packed: (width << 16) | height; 0 if unknown.
#[tauri::command]
pub async fn get_screen_share_stats(
    state: State<'_, AppState>,
) -> Result<(u32, u64, u32, u32, u64, u32), String> {
    let conns = state.connections.read().await;
    let c = voice(&state, &conns)?;
    Ok((
        c.screen_video_frames_sent.load(Ordering::Relaxed),
        c.screen_video_bytes_sent.load(Ordering::Relaxed),
        c.screen_video_frames_received.load(Ordering::Relaxed),
        c.screen_video_frames_dropped.load(Ordering::Relaxed),
        c.screen_video_bytes_received.load(Ordering::Relaxed),
        c.screen_video_resolution.load(Ordering::Relaxed),
    ))
}

/// Drop the previous share's viewer loss reports so they cannot vote the new
/// one down. The viewer count is not in the tally: it stays what the server
/// last said (`share_viewers`), which a source switch does not change.
#[cfg(not(target_os = "android"))]
fn clear_loss_tally(connection: &crate::app_state::ActiveConnection) {
    let mut tally = connection
        .share_loss_tally
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *tally = crate::app_state::LossTally::default();
}

/// Start the screen capture task — called from the frontend while somebody
/// watches or the sharer's own preview is on screen.
#[tauri::command]
pub async fn start_screen_capture(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    resolution: u16,
    fps: u32,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, resolution, fps);
        return Err("Screen capture is not available on Android".into());
    }

    #[cfg(not(target_os = "android"))]
    {
        let _gate = state.share_gate.lock().await;
        let mut conns = state.connections.write().await;
        let connection = voice_mut(&state, &mut conns)?;

        // Already capturing — unless the capture thread ended by itself (a
        // PipeWire error, a failed encoder), which must not block a restart
        if connection
            .screen_capture_task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return Ok(());
        }

        spawn_share_capture(connection, app, resolution, fps)
    }
}

/// Start capturing for this connection's share session at the given size.
#[cfg(not(target_os = "android"))]
fn spawn_share_capture(
    connection: &mut crate::app_state::ActiveConnection,
    app: tauri::AppHandle,
    resolution: u16,
    fps: u32,
) -> Result<(), String> {
    let session = connection
        .capture_session
        .as_ref()
        .ok_or("No capture session — call start_screen_share first")?;

    let res = l4f_video::Resolution::from_height(resolution)
        .ok_or_else(|| format!("Unsupported resolution: {}", resolution))?;
    // Guard against fps=0 (division by zero in pacing/keyframe interval).
    let fps = fps.clamp(1, 60);

    connection
        .screen_share_active
        .store(true, Ordering::Relaxed);

    // Reset sender stats for this new capture session
    connection
        .screen_video_frames_sent
        .store(0, Ordering::Relaxed);
    connection
        .screen_video_bytes_sent
        .store(0, Ordering::Relaxed);
    // A loss report from a previous share must not bump the new one
    connection.share_loss_ms.store(0, Ordering::Relaxed);
    clear_loss_tally(connection);

    let task = screenshare::spawn_capture_task(
        session,
        res.width(),
        res.height(),
        fps,
        res.bitrate_kbps_at(fps),
        connection.screen_share_codec,
        connection.session_id,
        connection.screen_share_active.clone(),
        connection.keyframe_requested.clone(),
        connection.share_loss_ms.clone(),
        connection.video_tx.clone(),
        connection.screen_audio_tx.clone(),
        connection.screen_audio_enabled.clone(),
        connection.screen_audio_send_count.clone(),
        connection.current_media_key.clone(),
        connection.current_channel_id.clone(),
        connection.screen_video_frames_sent.clone(),
        connection.screen_video_bytes_sent.clone(),
        app,
        connection.share_preview.clone(),
        connection.share_viewers.clone(),
    )?;

    connection.screen_capture_task = Some(task);
    Ok(())
}

/// Stop the screen capture task — nobody watches and the preview is hidden.
#[tauri::command]
pub async fn stop_screen_capture(state: State<'_, AppState>) -> Result<(), String> {
    let _gate = state.share_gate.lock().await;
    let task = {
        let mut conns = state.connections.write().await;
        let connection = voice_mut(&state, &mut conns)?;
        connection
            .screen_share_active
            .store(false, Ordering::Relaxed);
        connection.screen_capture_task.take()
    };
    wait_for_capture(task).await;
    Ok(())
}

/// Switch the screen share source without stopping/restarting the share.
/// Stops the current capture, replaces the session, and restarts capture
/// if viewers are present. The server is not notified — the stream continues.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn switch_screen_share_source(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    source_type: String,
    source_id: String,
    resolution: u16,
    fps: u32,
    again: Option<bool>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (
            app,
            window,
            state,
            source_type,
            source_id,
            resolution,
            fps,
            again,
        );
        return Err("Screen sharing is not available on Android".into());
    }

    #[cfg(not(target_os = "android"))]
    {
        // Acquire the new capture session BEFORE locking (may show portal on Linux).
        let new_session = capture_session(&window, &state, &source_type, &source_id, again).await?;

        let _gate = state.share_gate.lock().await;
        // Stop the current capture, and swap the session, under the lock…
        let (task, old_session) = {
            let mut conns = state.connections.write().await;
            let connection = voice_mut(&state, &mut conns)?;

            if !connection.is_screen_sharing {
                return Err("Not currently screen sharing".into());
            }
            connection
                .screen_share_active
                .store(false, Ordering::Relaxed);
            let task = connection.screen_capture_task.take();
            (task, connection.capture_session.replace(new_session))
        };
        // …wait for it with the lock free…
        let had_active_capture = task.is_some();
        wait_for_capture(task).await;
        drop(old_session);

        // …and restart capture if viewers were watching. The share may have
        // ended while we waited; then there is nothing to restart.
        if had_active_capture {
            let mut conns = state.connections.write().await;
            let connection = voice_mut(&state, &mut conns)?;
            if connection.is_screen_sharing {
                spawn_share_capture(connection, app, resolution, fps)?;
            }
        }

        Ok(())
    } // cfg(not(android))
}

/// Set the codec used for our own screen shares: "h264" or "h265".
/// Applies to the next share — the codec of a running one is fixed.
#[tauri::command]
pub async fn set_screen_share_codec(
    state: State<'_, AppState>,
    codec: String,
) -> Result<(), String> {
    if codec != "h264" && codec != "h265" {
        return Err(format!("unknown screen share codec: {codec}"));
    }
    let mut config = state.config();
    config.screen_share_codec = codec;
    if let Err(e) = crate::config::save_config(&config) {
        tracing::warn!("Failed to save config: {e}");
    }
    Ok(())
}

/// Whether the sharer's own preview is on screen; the capture task renders to
/// it only then (`screenshare-preview` events).
#[tauri::command]
pub async fn set_share_preview(state: State<'_, AppState>, on: bool) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    connection.share_preview.store(on, Ordering::Relaxed);
    Ok(())
}

// ---------------------------------------------------------------------------
// Voice activation (VAD) commands
// ---------------------------------------------------------------------------

/// Set voice mode: "ptt", "vad", or "always_on".
#[tauri::command]
pub async fn set_voice_mode(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    mode: String,
) -> Result<(), String> {
    // Always persist (even when disconnected)
    {
        let mut config = state.config();
        config.voice_mode = mode.clone();
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    // Live: every connection reads the shared flag
    let vm = crate::app_state::VoiceMode::from_str(&mode);
    state.voice_mode.store(vm as u8, Ordering::Relaxed);
    // Into push-to-talk: a microphone already open stays open for the next
    // press, unless muted or deafened
    settle_ptt_mic(&state, app).await;
    Ok(())
}

/// Set the VAD threshold in dB (typically -60 to 0).
#[tauri::command]
pub async fn set_vad_threshold(
    state: State<'_, AppState>,
    threshold_db: f32,
) -> Result<(), String> {
    if !threshold_db.is_finite() {
        return Err("not a number".into());
    }
    let threshold_db = threshold_db.clamp(-100.0, 0.0);
    // Always persist
    {
        let mut config = state.config();
        config.vad_threshold_db = threshold_db;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    // Live: every connection reads the shared value
    state
        .vad_threshold_db
        .store(threshold_db as i32, Ordering::Relaxed);
    Ok(())
}

/// Get the current audio input level in dB.
#[tauri::command]
pub async fn get_audio_level(state: State<'_, AppState>) -> Result<f32, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let raw = connection.current_audio_level.load(Ordering::Relaxed);
    Ok(raw as f32 / 100.0)
}

/// What the microphone test's chain reads: the call's own settings.
#[cfg(not(target_os = "android"))]
struct TestMic<'a> {
    noise_suppression: &'a std::sync::atomic::AtomicBool,
    vad_threshold_db: &'a std::sync::atomic::AtomicI32,
    sender_lane: &'a std::sync::atomic::AtomicU32,
    input_gain: &'a std::sync::atomic::AtomicU32,
    level: f32,
}

#[cfg(not(target_os = "android"))]
impl l4f_audio::voice_send::MicControls for TestMic<'_> {
    fn noise_suppression(&self) -> bool {
        self.noise_suppression.load(Ordering::Relaxed)
    }
    fn vad_threshold_db(&self) -> f32 {
        self.vad_threshold_db.load(Ordering::Relaxed) as f32
    }
    fn sender_lane(&self) -> u32 {
        self.sender_lane.load(Ordering::Relaxed)
    }
    fn input_gain(&self) -> f32 {
        f32::from_bits(self.input_gain.load(Ordering::Relaxed))
    }
    fn level(&mut self, db: f32) {
        self.level = db;
    }
}

/// Start the settings-panel mic test: captures from the current input device
/// and emits `mic-test-level` events ({"db": dBFS}, ~20 Hz) until stopped.
/// Refused while transmitting — the capture device is in use.
#[tauri::command]
pub async fn start_mic_test(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    monitor: Option<bool>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (state, app, monitor);
        return Err("Mic test not available on Android".into());
    }
    #[cfg(not(target_os = "android"))]
    {
        let open = state
            .connections
            .read()
            .await
            .values()
            .any(|c| c.transmitting.load(Ordering::Relaxed));
        if open {
            // A push-to-talk microphone open between presses lends the
            // device to the test (stop_mic_test opens it again); one that is
            // sending does not
            if mic_plan(&state) == MicPlan::Open && !network::PTT_KEYS.held() {
                stop_capture(&state).await?;
            } else {
                return Err("Cannot test microphone while transmitting".into());
            }
        }
        if state.mic_test_active.swap(true, Ordering::Relaxed) {
            return Ok(()); // already running
        }
        let active = state.mic_test_active.clone();
        let gain = state.input_gain.clone();
        let sender_lane = state.sender_lane.clone();
        let noise_suppression = state.noise_suppression.clone();
        let vad_threshold_db = state.vad_threshold_db.clone();
        let (device, output_device) = {
            let config = state.config();
            (config.input_device.clone(), config.output_device.clone())
        };
        let monitor = monitor.unwrap_or(false);
        tokio::task::spawn_blocking(move || {
            use ringbuf::traits::Producer as _;
            use tauri::Emitter as _;
            let error_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // At unity: the input gain is the chain's, as in a call (T2.6)
            let unity = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits()));
            let (_stream, mut consumer) =
                match l4f_audio::capture::start_capture(device.as_deref(), error_flag, unity) {
                    Ok(r) => r,
                    Err(e) => {
                        active.store(false, Ordering::Relaxed);
                        let _ = app.emit(
                            "mic-test-error",
                            serde_json::json!({"error": e.to_string()}),
                        );
                        return;
                    }
                };

            // Self-monitoring: the only way to hear your own voice effect
            // before anyone else does. Its own playback stream, because the
            // test runs while disconnected and there is no mixer then.
            // bernd: 48 kHz only — a resampler for an audition is not worth
            // lifting out of the mixer.
            let mut monitoring = None;
            if monitor {
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                match l4f_audio::playback::start_playback(output_device.as_deref(), flag, None) {
                    Ok((stream, producer)) if stream.sample_rate() == 48_000 => {
                        monitoring = Some((stream, producer));
                    }
                    Ok(_) => {
                        let _ = app.emit(
                            "mic-test-error",
                            serde_json::json!({
                                "error": "Self-monitoring needs a 48 kHz output device"
                            }),
                        );
                    }
                    Err(e) => {
                        let _ = app.emit(
                            "mic-test-error",
                            serde_json::json!({"error": format!("Self-monitoring failed: {e}")}),
                        );
                    }
                }
            }
            // The call's own chain up to the gate (1.15 T2.8): the input gain,
            // RNNoise, the automatic gain, the voice detector, then our own
            // lane. The meter shows the level the gate judges and whether
            // the gate is open, not the raw microphone, which read 20+ dB
            // off in a noisy room (FA-2 F15). No echo canceller: the test
            // plays nothing but the monitor. Nothing is encoded or sent.
            let mut chain = l4f_audio::voice_send::CaptureChain::new(
                l4f_audio::voice_send::NoEncoder,
                vad_threshold_db.load(Ordering::Relaxed) as f32,
            );
            let mut controls = TestMic {
                noise_suppression: &noise_suppression,
                vad_threshold_db: &vad_threshold_db,
                sender_lane: &sender_lane,
                input_gain: &gain,
                level: -100.0,
            };
            let mut pending: Vec<f32> = Vec::new();
            let mut frame = vec![0.0f32; l4f_audio::format::OPUS_FRAME_SIZE];
            let mut scratch: Vec<f32> = Vec::new();
            let mut fx = l4f_audio::spatial::Effect::None;

            // The whole capture ring, so each pass drains everything captured
            // since the last one: a fixed 50 ms read per 50-ms-and-a-bit pass
            // lets the backlog creep up while the monitor's playback starves.
            let mut buf = vec![0.0f32; ringbuf::traits::Observer::capacity(&consumer).get()];
            while active.load(Ordering::Relaxed) {
                let read = ringbuf::traits::Consumer::pop_slice(&mut consumer, &mut buf);
                if read > 0 {
                    // Clipping happens at the microphone: its raw peak
                    let peak = buf[..read].iter().fold(0.0f32, |m, s| m.max(s.abs()));
                    pending.extend_from_slice(&buf[..read]);
                    let (mut db, mut open, mut frames) = (-100.0f32, false, 0);
                    let n = frame.len();
                    let mut used = 0;
                    while pending.len() - used >= n {
                        frame.copy_from_slice(&pending[used..used + n]);
                        used += n;
                        let mic = chain.process(&mut frame, &mut controls);
                        fx = mic.fx;
                        db = db.max(controls.level);
                        open |= mic.voice;
                        frames += 1;
                        if let Some((_, producer)) = monitoring.as_mut() {
                            scratch.clear();
                            scratch.extend(frame.iter().flat_map(|&s| [s, s]));
                            l4f_audio::mixer::clamp(&mut scratch);
                            producer.push_slice(&scratch);
                        }
                    }
                    pending.drain(..used);
                    if frames > 0 {
                        let _ = app.emit(
                            "mic-test-level",
                            serde_json::json!({
                                "db": db,
                                "voice": open,
                                "clip": peak >= 0.999,
                            }),
                        );
                    }
                } else if monitoring.is_some() {
                    // Nothing captured: close the transmission so a radio
                    // squelches shut and opens again on the next word, exactly
                    // as the capture task does when the gate closes.
                    chain.hold(fx);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        Ok(())
    }
}

/// Stop the mic test (no-op if not running).
#[tauri::command]
pub async fn stop_mic_test(state: State<'_, AppState>, app: tauri::AppHandle) -> Result<(), ()> {
    state.mic_test_active.store(false, Ordering::Relaxed);
    // Push-to-talk in a call: the microphone the test borrowed opens again
    settle_ptt_mic(&state, app).await;
    Ok(())
}

/// How long the output test spends in each ear before swapping.
const OUTPUT_TEST_SIDE: std::time::Duration = std::time::Duration::from_millis(1_200);

/// Play the synthetic voice hard left, then hard right, until stopped.
///
/// The one question the spatial test cannot answer: *is my left ear my left
/// ear?* That one orbits for eight seconds through the live mixer and needs a
/// connection (`start_spatial_test`); this one answers "are both sides working,
/// and are they the right way round" in two seconds, before the user has
/// joined anything. It emits `output-test-side {"side":"left"|"right"}` on
/// every swap, so the screen can name the side that should be sounding — the
/// answer is worthless if the user has to guess which one they are hearing.
#[tauri::command]
pub async fn start_output_test(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (state, app);
        return Err("Output test not available on Android".into());
    }
    #[cfg(not(target_os = "android"))]
    {
        if state.output_test_active.swap(true, Ordering::Relaxed) {
            return Ok(()); // already running
        }
        let active = state.output_test_active.clone();
        let device = state.config().output_device.clone();
        tokio::task::spawn_blocking(move || {
            use ringbuf::traits::{Observer as _, Producer as _};
            use tauri::Emitter as _;
            let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // bernd: 48 kHz only, exactly like the mic test's monitor path —
            // a resampler for a two-second audition is not worth lifting out
            // of the mixer.
            let (stream, mut producer) =
                match l4f_audio::playback::start_playback(device.as_deref(), flag, None) {
                    Ok((s, p)) if s.sample_rate() == 48_000 => (s, p),
                    Ok(_) => {
                        active.store(false, Ordering::Relaxed);
                        let _ = app.emit(
                            "output-test-error",
                            serde_json::json!({"error": "The output test needs a 48 kHz device"}),
                        );
                        return;
                    }
                    Err(e) => {
                        active.store(false, Ordering::Relaxed);
                        let _ = app.emit(
                            "output-test-error",
                            serde_json::json!({"error": e.to_string()}),
                        );
                        return;
                    }
                };
            let _stream = stream;

            let frame = l4f_audio::format::OPUS_FRAME_SIZE;
            let mut mono = vec![0.0f32; frame];
            let mut stereo = vec![0.0f32; frame * 2];
            let mut sample: u64 = 0;
            let mut left = true;
            let mut side_started = std::time::Instant::now();
            let _ = app.emit("output-test-side", serde_json::json!({"side": "left"}));
            while active.load(Ordering::Relaxed) {
                // Topped up by the ring's level, not fed a frame per timer
                // tick: a sleep overshoots, so one frame per 20 ms sleep runs
                // short of the device and crackles. Five frames in hand is
                // latency, but nobody is waiting on a test tone.
                while producer.occupied_len() < 5 * stereo.len() {
                    if side_started.elapsed() >= OUTPUT_TEST_SIDE {
                        left = !left;
                        side_started = std::time::Instant::now();
                        let _ = app.emit(
                            "output-test-side",
                            serde_json::json!({"side": if left { "left" } else { "right" }}),
                        );
                    }
                    l4f_audio::spatial::test_voice_frame(sample, &mut mono);
                    sample += frame as u64;
                    for (i, &s) in mono.iter().enumerate() {
                        stereo[2 * i] = if left { s } else { 0.0 };
                        stereo[2 * i + 1] = if left { 0.0 } else { s };
                    }
                    producer.push_slice(&stereo);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        Ok(())
    }
}

/// Stop the output test (no-op if not running).
#[tauri::command]
pub fn stop_output_test(state: State<'_, AppState>) {
    state.output_test_active.store(false, Ordering::Relaxed);
}

/// Ask for the microphone. A no-op on desktop, where the OS does not gate it
/// per application; the browser needs it and needs the refusal to be visible.
#[tauri::command]
pub async fn request_microphone() -> Result<(), String> {
    Ok(())
}

/// Record that the user has been through the first-run audio setup.
///
/// Its own command rather than an arm of `set_config_bool`, which only takes
/// bools: this is a version, so a later release that adds a step can ask again
/// without asking everybody who already answered.
#[tauri::command]
pub async fn set_audio_setup_version(
    state: State<'_, AppState>,
    version: u32,
) -> Result<(), String> {
    let mut config = state.config();
    config.audio_setup_version = version;
    crate::config::save_config(&config)
}

// ---------------------------------------------------------------------------
// Noise suppression
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn toggle_noise_suppression(state: State<'_, AppState>) -> Result<bool, String> {
    // From the config, which holds it even when disconnected
    let new_val = !state.config().noise_suppression;

    // A voice-activation threshold still at one setting's default moves to
    // the other's: with noise suppression off the level bar decides alone,
    // and the -50 dBFS that suits it on lets a noisy room's own noise out
    // (W4R-3). The UI reads the threshold back after the switch
    let threshold_db = {
        let mut config = state.config();
        config.noise_suppression = new_val;
        config.vad_threshold_db =
            crate::config::vad_threshold_after_ns_switch(new_val, config.vad_threshold_db);
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
        config.vad_threshold_db
    };

    // Live: every connection reads the shared values
    state
        .vad_threshold_db
        .store(threshold_db as i32, Ordering::Relaxed);
    state.noise_suppression.store(new_val, Ordering::Relaxed);
    Ok(new_val)
}

// ---------------------------------------------------------------------------
// Per-user volume control
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn set_user_volume(
    state: State<'_, AppState>,
    user_id: u32,
    volume: f32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let vol = volume.clamp(0.0, 2.0);
    let mut volumes = connection.user_volumes.lock().map_err(|e| e.to_string())?;
    if (vol - 1.0).abs() < f32::EPSILON {
        volumes.remove(&user_id);
    } else {
        volumes.insert(user_id, vol);
    }
    Ok(())
}

#[tauri::command]
pub async fn get_user_volume(state: State<'_, AppState>, user_id: u32) -> Result<f32, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let volumes = connection.user_volumes.lock().map_err(|e| e.to_string())?;
    Ok(volumes.get(&user_id).copied().unwrap_or(1.0))
}

// ---------------------------------------------------------------------------
// Audio effects the listener chose
//
// Per-user effects and the listener's own room are local, like the per-user
// volumes: nothing about them reaches the wire, and nobody else can tell.
// While a game drives the mix they are stored but not rendered — the game owns
// the receiver side, because one player may be heard directly by one listener
// and over a phone by another at the same moment.
// ---------------------------------------------------------------------------

/// How we hear one other user: the same four controls our own microphone has.
/// Per connection and never persisted, because a user id is a session id.
#[tauri::command]
pub async fn set_user_fx(
    state: State<'_, AppState>,
    user_id: u32,
    effect: String,
    muffle: u8,
    reverb: u8,
    water: u8,
) -> Result<(), String> {
    let lane = parse_lane(&effect, muffle, reverb, water)?;
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut map = connection.user_fx.lock().map_err(|e| e.to_string())?;
    if lane.is_plain() {
        map.remove(&user_id);
    } else {
        map.insert(user_id, lane);
    }
    Ok(())
}

/// One lane's controls, validated and clamped. Any preset id, plus "none".
/// The table is the single source of truth, so adding a chain does not mean
/// remembering to widen a validator.
fn parse_lane(
    effect: &str,
    muffle: u8,
    reverb: u8,
    water: u8,
) -> Result<crate::app_state::LaneFx, String> {
    let fx = l4f_audio::spatial::effect_from_str(effect);
    if fx == l4f_audio::spatial::Effect::None && effect != "none" {
        return Err(format!("Unknown effect: {effect}"));
    }
    Ok(crate::app_state::LaneFx {
        effect: fx,
        muffle: muffle.min(l4f_audio::spatial::MAX_MUFFLE),
        reverb: reverb.min(l4f_audio::spatial::MAX_REVERB),
        water: water.min(l4f_audio::spatial::MAX_UNDERWATER),
    })
}

/// Pack a lane into one word, so the capture thread can read it without a lock.
fn pack_lane(lane: crate::app_state::LaneFx) -> u32 {
    lane.effect as u32
        | (lane.muffle as u32) << 8
        | (lane.reverb as u32) << 16
        | (lane.water as u32) << 24
}

/// Our own microphone's lane. Everybody hears all of it: it is rendered into
/// the voice before Opus, so no listener can turn it off. Persisted, and
/// settable while disconnected.
#[tauri::command]
pub async fn set_mic_fx(
    state: State<'_, AppState>,
    effect: String,
    muffle: u8,
    reverb: u8,
    water: u8,
) -> Result<(), String> {
    let lane = parse_lane(&effect, muffle, reverb, water)?;
    state
        .sender_lane
        .store(pack_lane(lane), std::sync::atomic::Ordering::Relaxed);
    let mut config = state.config();
    config.mic_effect = effect;
    config.mic_muffle = lane.muffle;
    config.mic_reverb = lane.reverb;
    config.mic_water = lane.water;
    crate::config::save_config(&config)
}

/// What we set for that user, so a freshly opened strip shows the truth rather
/// than a mirror that a reconnect has quietly invalidated.
#[tauri::command]
pub async fn get_user_fx(
    state: State<'_, AppState>,
    user_id: u32,
) -> Result<(String, u8, u8, u8), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let map = connection.user_fx.lock().map_err(|e| e.to_string())?;
    Ok(match map.get(&user_id) {
        Some(l) => (l.effect.id().to_string(), l.muffle, l.reverb, l.water),
        None => ("none".into(), 0, 0, 0),
    })
}

/// Every source's current level, keyed by user id, for the mixer's meters.
///
/// One call rather than one per strip, so the poll cost does not grow with the
/// room. Levels are pre-fader on purpose — a post-fader meter reads zero for
/// exactly the muted person you opened the mixer to find.
#[tauri::command]
pub async fn get_source_levels(state: State<'_, AppState>) -> Result<HashMap<u32, f32>, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let levels = connection.source_levels.lock().map_err(|e| e.to_string())?;
    Ok(levels.clone())
}

// ---------------------------------------------------------------------------
// Proximity chat: positions
//
// Positions are local state. The room view writes them from drags, the game
// SDK writes them from the game, and only "sync my position" puts our own on
// the wire, as an encrypted position beacon sent by network.rs's beacon task
// (at most ten a second, plus a keepalive once a second).
// ---------------------------------------------------------------------------

/// Place another user, or remove their placement when `pos` is None.
#[tauri::command]
pub async fn set_user_position(
    state: State<'_, AppState>,
    user_id: u32,
    pos: Option<[f32; 3]>,
    range: Option<f32>,
    volume: Option<f32>,
    muffle: Option<u8>,
    direct: Option<bool>,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match pos {
        None => {
            spatial.sources.remove(&user_id);
        }
        Some(pos) => {
            if !pos.iter().all(|c| c.is_finite()) {
                return Err("position must be finite".into());
            }
            // Field by field: the room view sends a position and nothing
            // else, and it must not reset a range or a direct flag somebody
            // the game SDK set. The lane's own effect lives in `user_fx`,
            // where a game's next update cannot wipe it — see `set_user_fx`.
            let prev = spatial.sources.get(&user_id).copied();
            spatial.sources.insert(
                user_id,
                crate::app_state::merge_source(prev, pos, range, volume, muffle, direct),
            );
        }
    }
    Ok(())
}

/// Move ourselves. `fwd` is the facing direction in the x/y plane; the room
/// view leaves it at (0, 1) so panning is screen-relative there.
#[tauri::command]
pub async fn set_own_position(
    state: State<'_, AppState>,
    pos: [f32; 3],
    fwd: Option<[f32; 2]>,
) -> Result<(), String> {
    if !pos.iter().all(|c| c.is_finite()) {
        return Err("position must be finite".into());
    }
    let fwd = fwd.unwrap_or([0.0, 1.0]);
    let len = (fwd[0] * fwd[0] + fwd[1] * fwd[1]).sqrt();
    let fwd = if len.is_finite() && len > 1e-6 {
        [fwd[0] / len, fwd[1] / len]
    } else {
        [0.0, 1.0]
    };

    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    spatial.listener = Listener { pos, fwd };
    // The beacon task picks this up within 100 ms. Sending here instead would
    // put one datagram on the wire per pointer event, ten times the budget the
    // server relays — and the drops would land on the last, resting position.
    spatial.dirty = true;
    Ok(())
}

/// Start or stop sharing our own position with the channel.
#[tauri::command]
pub async fn set_position_sync(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // The room view disables its checkbox while a game drives, but the command
    // is the boundary, not the checkbox: turning sync on here would clear the
    // game's placements (silencing everyone until its next update) and start
    // broadcasting a position the *game* chose, which the user never offered.
    if spatial.sdk_active {
        return Err("A game is placing people right now — close it first".into());
    }
    spatial.sync = enabled;
    // Remembered as well as applied: a game that later turns beaconing on has
    // to hand *this* back when it goes, not whatever it found.
    spatial.user_sync = enabled;
    if enabled {
        // Everyone else's placement was our local guess until now; the
        // peers who sync will replace it, the others sound flat.
        spatial.sources.clear();
        spatial.dirty = true; // announce where we stand on the next tick
    }
    Ok(())
}

/// Toggle a spatial-audio preference. Persists it, and applies it to the
/// running mixer if we are connected.
///
/// Separate from `set_config_bool` because these two also have to reach the
/// live `SpatialState`, which needs the async connection lock.
#[tauri::command]
pub async fn set_spatial_setting(
    state: State<'_, AppState>,
    key: String,
    value: bool,
) -> Result<(), String> {
    match key.as_str() {
        "spatial_audio" | "screen_audio_spatial" => {}
        other => return Err(format!("Unknown spatial setting: {other}")),
    }

    {
        let conns = state.connections.read().await;
        for connection in conns.values() {
            let mut spatial = connection
                .spatial
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match key.as_str() {
                "spatial_audio" => spatial.enabled = value,
                _ => spatial.screen_audio_spatial = value,
            }
        }
        // Turning placement off leaves a game reading "3d" and wondering why
        // its coordinates do nothing, so tell it what the user just did — as
        // the call it plays in sees it.
        if key == "spatial_audio" {
            if let Ok(v) = voice(&state, &conns) {
                let mode = v
                    .spatial
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .proximity_for_sdk();
                state.sdk_event(crate::app_state::SdkEvent::Proximity { mode });
            }
        }
    }

    let mut config = state.config();
    match key.as_str() {
        "spatial_audio" => config.spatial_audio = value,
        _ => config.screen_audio_spatial = value,
    }
    crate::config::save_config(&config)
}

/// A path on another machine (`\\host\share`). On Windows merely looking at
/// one hands the user's NTLM hash to that host, and these paths come from the
/// page, so they are refused (H4-11).
pub(crate) fn refuse_remote_path(path: &str) -> Result<(), String> {
    if is_remote_path(path, cfg!(windows)) {
        return Err("A folder on another computer cannot be used".into());
    }
    Ok(())
}

/// A path that would reach another machine. On Windows any two leading
/// slashes of either kind are a network path (`\\`, `//`, `/\`, `\/`), and
/// `\??\` hands the rest to the NT namespace, where a share is one more
/// prefix away (S-038).
fn is_remote_path(path: &str, windows: bool) -> bool {
    let path = path.trim_start();
    if path.starts_with(r"\\") {
        return true;
    }
    if !windows {
        return false;
    }
    let slash = |c: Option<char>| matches!(c, Some('\\' | '/'));
    let mut chars = path.chars();
    (slash(chars.next()) && slash(chars.next())) || path.starts_with(r"\??\")
}

/// Forget every placement (room reset, or a game disconnecting).
#[tauri::command]
pub async fn clear_positions(state: State<'_, AppState>) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    spatial.clear_positions();
    Ok(())
}

/// Start (or re-aim) the spatial test: a synthetic voice orbits the listener
/// through the live voice mixer, so what the user hears is exactly what
/// proximity chat will do. Needs a connection: the mixer and the playback
/// stream only exist while one is up. The voice one if we are in a call, so
/// the test sounds through the stream the call already holds.
#[tauri::command]
pub async fn start_spatial_test(state: State<'_, AppState>, mode: String) -> Result<(), String> {
    let mode = parse_proximity(Some(&mode))?;
    if mode == ProximityMode::Off {
        return Err("Pick 2d or 3d".into());
    }
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)
        .ok()
        .or_else(|| conns.values().next())
        .ok_or("Connect to a server first — the test plays through the live voice mixer")?;
    // Switching modes mid-run keeps the generator phase and the gain ramp —
    // including a run that started on another connection before voice came
    let mut previous = None;
    for other in conns.values() {
        let taken = other
            .spatial
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .test
            .take();
        previous = previous.or(taken);
    }
    let mut spatial = connection
        .spatial
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    spatial.test = Some(crate::app_state::SpatialTest {
        mode,
        started: std::time::Instant::now(),
        sample: previous.as_ref().map_or(0, |t| t.sample),
        stopping: false,
        mix: previous.map_or_else(Default::default, |t| t.mix),
    });
    Ok(())
}

/// Stop the spatial test. The mixer fades it out over one frame; a no-op when
/// none runs or we are not connected.
#[tauri::command]
pub async fn stop_spatial_test(state: State<'_, AppState>) -> Result<(), String> {
    // Wherever it runs: it may have started before voice moved
    for connection in state.connections.read().await.values() {
        let mut spatial = connection
            .spatial
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(test) = spatial.test.as_mut() {
            test.stopping = true;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Chat history (encrypted file) commands
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// E2E Encryption commands
// ---------------------------------------------------------------------------

// ── Moderation (admin token session) ──────────────────────────────────

/// Forget the TOFU-pinned certificate of a server (after a legitimate
/// certificate rotation). Returns whether a pin existed.
#[tauri::command]
pub async fn forget_server_pin(host: String, port: u16) -> Result<bool, String> {
    let text = format!(
        "Forget the certificate VoIPC trusts for {host}:{port}?\n\n\
         Do this only if the server's operator told you it changed: the next \
         certificate it shows will be trusted instead, whoever's it is."
    );
    confirm_natively("VoIPC — server certificate", &text).await?;
    Ok(crate::transport::tofu_forget(&host, port))
}

/// The front end has saved its chat after `quit-requested` (lib.rs
/// `request_quit`); the exit handler writes the archive. Every server is told
/// first, a second at most (`network::quit_all`, L-5).
#[tauri::command]
pub async fn quit_app(state: State<'_, AppState>, app: tauri::AppHandle) -> Result<(), String> {
    network::quit_all(&state, &app).await;
    app.exit(0);
    Ok(())
}

// ---------------------------------------------------------------------------
// Persistent config commands
// ---------------------------------------------------------------------------

/// Return the full persisted config to the frontend (called once on init).
#[tauri::command]
pub fn load_config(state: State<'_, AppState>) -> crate::config::AppConfig {
    state.config().clone()
}

/// Whether `host:port` may be stored as taking a self-signed certificate.
/// Never wider than the config already holds for it: a server the user saved
/// with the public roots stays that way unless `save_server` asked natively
/// (S-039). A host the config does not know is stored as asked.
fn self_signed_as_saved(
    config: &crate::config::AppConfig,
    host: &str,
    port: u16,
    wanted: bool,
) -> bool {
    let checked = config
        .saved_servers
        .iter()
        .chain(&config.open_servers)
        .any(|s| s.host == host && s.port == port && !s.accept_self_signed)
        || (config.last_host.as_deref() == Some(host)
            && config.last_port == Some(port)
            && config.last_accept_self_signed == Some(false));
    wanted && !checked
}

/// Save connection details for pre-filling on next launch.
#[tauri::command]
pub fn save_connection_info(
    state: State<'_, AppState>,
    host: String,
    port: u16,
    username: String,
    accept_self_signed: bool,
    remember: bool,
) -> Result<(), String> {
    let mut config = state.config();
    config.remember_connection = remember;
    if remember {
        let accept_self_signed = self_signed_as_saved(&config, &host, port, accept_self_signed);
        config.last_host = Some(host);
        config.last_port = Some(port);
        config.last_username = Some(username);
        config.last_accept_self_signed = Some(accept_self_signed);
    } else {
        config.last_host = None;
        config.last_port = None;
        config.last_username = None;
        config.last_accept_self_signed = None;
    }
    crate::config::save_config(&config)
}

/// Add or update a saved server (keyed by host:port). Returns the new list.
#[tauri::command]
pub async fn save_server(
    state: State<'_, AppState>,
    name: String,
    host: String,
    port: u16,
    username: String,
    accept_self_signed: bool,
    account: Option<bool>,
) -> Result<Vec<crate::config::SavedServer>, String> {
    // A saved server that was checked against the public certificate roots
    // and is now to take whatever certificate it is shown first
    let widens = accept_self_signed
        && state
            .config()
            .saved_servers
            .iter()
            .any(|s| s.host == host && s.port == port && !s.accept_self_signed);
    if widens {
        let text = format!(
            "Accept a self-signed certificate from {host}:{port}?\n\n\
             It was saved with a certificate the public roots vouch for. Only \
             change this if its operator told you to."
        );
        confirm_natively("VoIPC — server certificate", &text).await?;
    }
    let mut config = state.config();
    let entry = crate::config::SavedServer {
        name,
        host,
        port,
        username,
        accept_self_signed,
        account: account.unwrap_or(false),
    };
    if let Some(existing) = config
        .saved_servers
        .iter_mut()
        .find(|s| s.host == entry.host && s.port == entry.port)
    {
        *existing = entry;
    } else {
        config.saved_servers.push(entry);
    }
    crate::config::save_config(&config)?;
    Ok(config.saved_servers.clone())
}

/// Remove a saved server by host:port. Returns the new list.
#[tauri::command]
pub fn remove_server(
    state: State<'_, AppState>,
    host: String,
    port: u16,
) -> Result<Vec<crate::config::SavedServer>, String> {
    let mut config = state.config();
    config
        .saved_servers
        .retain(|s| !(s.host == host && s.port == port));
    crate::config::save_config(&config)?;
    Ok(config.saved_servers.clone())
}

/// Remember which servers are open, in the order they were opened, so the
/// next start reconnects all of them. Written on a manual connect and an
/// explicit disconnect, never on a lost link: a server that dropped us is
/// still one the user meant to be on.
#[tauri::command]
pub fn save_open_servers(
    state: State<'_, AppState>,
    servers: Vec<crate::config::SavedServer>,
) -> Result<(), String> {
    let mut config = state.config();
    let servers = servers
        .into_iter()
        .map(|mut s| {
            s.accept_self_signed =
                self_signed_as_saved(&config, &s.host, s.port, s.accept_self_signed);
            s
        })
        .collect();
    config.open_servers = servers;
    crate::config::save_config(&config)
}

/// Reset all settings to defaults and delete the config file.
#[tauri::command]
pub async fn reset_config(state: State<'_, AppState>, app: tauri::AppHandle) -> Result<(), String> {
    let default_config = crate::config::AppConfig::default();

    // The settings are shared with every connection, a call included, so the
    // microphone closes first: the default mode is push-to-talk, and a capture
    // left running under it would send every frame it hears.
    stop_capture(&state).await?;
    network::release_holds(&app);

    // Reset in-memory settings, and what every connection reads live
    let (was_muted, was_deafened) = (
        state.is_muted.load(Ordering::Relaxed),
        state.is_deafened.load(Ordering::Relaxed),
    );
    state.seed_shared(&default_config);
    // ...and every server hears about the mute and deafen that just changed,
    // or its members go on seeing a muted icon on somebody they can hear.
    let (muted, deafened) = (
        state.is_muted.load(Ordering::Relaxed),
        state.is_deafened.load(Ordering::Relaxed),
    );
    for connection in state.connections.read().await.values() {
        if muted != was_muted {
            let _ =
                network::send_tcp_message(&connection.tcp_tx, &ClientMessage::SetMuted { muted })
                    .await;
        }
        if deafened != was_deafened {
            let _ = network::send_tcp_message(
                &connection.tcp_tx,
                &ClientMessage::SetDeafened { deafened },
            )
            .await;
        }
    }
    {
        let mut ptt = state.ptt_binding.write().unwrap();
        *ptt = crate::app_state::PttBinding::default();
    }
    state.ptt_hold_mode.store(true, Ordering::Relaxed);
    state.input_gain.store(1.0f32.to_bits(), Ordering::Relaxed);
    *state.mute_binding.write().unwrap() = None;
    *state.deafen_binding.write().unwrap() = None;

    // Reset config
    {
        let mut config = state.config();
        *config = default_config;
    }
    crate::config::delete_config();
    tracing::info!("User config reset to defaults");
    Ok(())
}

// ---------------------------------------------------------------------------
// Notification sounds
// ---------------------------------------------------------------------------

/// Allowed sound file extensions.
const ALLOWED_SOUND_EXTENSIONS: &[&str] = &["mp3", "wav", "ogg"];

/// Validate a sound file path: must exist, have an allowed extension, and be a regular file.
fn validate_sound_path(path_str: &str) -> Result<std::path::PathBuf, String> {
    refuse_remote_path(path_str)?;
    let path = std::path::PathBuf::from(path_str);

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();
    if !ALLOWED_SOUND_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!("Unsupported audio format: .{ext}"));
    }

    if !path.is_file() {
        return Err(format!("Sound file not found: {}", path.display()));
    }

    path.canonicalize()
        .map_err(|e| format!("Failed to resolve path: {e}"))
}

/// Play an audio file in a background thread via rodio.
///
/// At most [`MAX_SOUNDS`] at once: each one is a thread and an output stream,
/// and a server can make the events behind them (joins, leaves, messages,
/// pokes) arrive as fast as it likes. A sound over the limit is skipped —
/// four already playing say the same thing.
fn play_audio_file(path: std::path::PathBuf) {
    #[cfg(not(target_os = "android"))]
    {
        use std::sync::atomic::AtomicUsize;
        const MAX_SOUNDS: usize = 4;
        static PLAYING: AtomicUsize = AtomicUsize::new(0);
        if PLAYING.fetch_add(1, Ordering::Relaxed) >= MAX_SOUNDS {
            PLAYING.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        /// Gives the slot back however the thread ends.
        struct Slot;
        impl Drop for Slot {
            fn drop(&mut self) {
                PLAYING.fetch_sub(1, Ordering::Relaxed);
            }
        }
        let slot = Slot;
        std::thread::spawn(move || {
            let _slot = slot;
            let Ok(mut device_sink) = rodio::DeviceSinkBuilder::open_default_sink() else {
                tracing::warn!("Failed to open audio output for notification sound");
                return;
            };
            // It prints a warning when dropped, which here is after every sound
            device_sink.log_on_drop(false);
            let Ok(file) = std::fs::File::open(&path) else {
                tracing::warn!("Failed to open sound file: {}", path.display());
                return;
            };
            let Ok(source) = rodio::Decoder::new(std::io::BufReader::new(file)) else {
                tracing::warn!("Failed to decode sound file: {}", path.display());
                return;
            };
            let player = rodio::Player::connect_new(device_sink.mixer());
            player.append(source);
            player.sleep_until_end();
        });
    }
    #[cfg(target_os = "android")]
    {
        let _ = path;
        tracing::info!("Notification sounds not yet implemented on Android");
    }
}

/// Play a notification sound for the given event name.
/// Reads sound settings from AppConfig. Silently returns Ok if disabled or no file configured.
#[tauri::command]
pub fn play_notification_sound(state: State<'_, AppState>, name: String) -> Result<(), String> {
    let config = state.config();
    let entry = match name.as_str() {
        "channel_switch" => &config.sounds.channel_switch,
        "user_joined" => &config.sounds.user_joined,
        "user_left" => &config.sounds.user_left,
        "disconnected" => &config.sounds.disconnected,
        "direct_message" => &config.sounds.direct_message,
        "channel_message" => &config.sounds.channel_message,
        "poke" => &config.sounds.poke,
        _ => return Err(format!("Unknown sound event: {name}")),
    };

    if !entry.enabled {
        return Ok(());
    }

    let path = match &entry.path {
        Some(p) if !p.is_empty() => match validate_sound_path(p) {
            Ok(canonical) => canonical,
            Err(_) => return Ok(()), // File missing/invalid — silently skip
        },
        _ => return Ok(()), // No path configured
    };

    drop(config); // Release the lock before spawning
    play_audio_file(path);
    Ok(())
}

/// Open a native file picker dialog for selecting a sound file.
/// Returns the selected path, or None if the user cancelled.
#[tauri::command]
pub async fn browse_sound_file() -> Option<String> {
    #[cfg(not(target_os = "android"))]
    {
        let result = rfd::AsyncFileDialog::new()
            .set_title("Select notification sound")
            .add_filter("Audio files", &["mp3", "wav", "ogg"])
            .pick_file()
            .await;
        result.map(|f| f.path().to_string_lossy().to_string())
    }
    #[cfg(target_os = "android")]
    {
        None // Native file picker not yet implemented on Android
    }
}

/// Update the full sound settings from the frontend.
#[tauri::command]
pub fn set_sound_settings(
    state: State<'_, AppState>,
    settings: crate::config::SoundSettings,
) -> Result<(), String> {
    let mut config = state.config();
    config.sounds = settings;
    crate::config::save_config(&config)
}

/// Play a sound file for preview purposes (path provided directly, ignoring config).
#[tauri::command]
pub fn preview_sound(path: String) -> Result<(), String> {
    let canonical = validate_sound_path(&path)?;
    play_audio_file(canonical);
    Ok(())
}

/// Update a boolean config field from the frontend (for frontend-only settings).
#[tauri::command]
pub fn set_config_bool(state: State<'_, AppState>, key: String, value: bool) -> Result<(), String> {
    let mut config = state.config();
    match key.as_str() {
        "auto_connect" => config.auto_connect = value,
        "remember_connection" => config.remember_connection = value,
        "share_channel_history" => config.share_channel_history = value,
        "share_off_notice" => config.share_off_notice = value,
        "help_hold_keys" => config.help_hold_keys = value,
        _ => return Err(format!("Unknown config key: {key}")),
    }
    crate::config::save_config(&config)
}

/// The same for the settings that are a number.
#[tauri::command]
pub fn set_config_u32(state: State<'_, AppState>, key: String, value: u32) -> Result<(), String> {
    let mut config = state.config();
    match key.as_str() {
        // 0 is "keep every conversation", which is a real answer here rather
        // than an empty one — see `max_conversations`.
        "max_conversations" => config.max_conversations = value,
        _ => return Err(format!("Unknown config key: {key}")),
    }
    crate::config::save_config(&config)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// set_mute sets, never toggles: twice muted stays muted, and a user's
    /// own tap that lands before it cannot leave it unmuted (one atomic
    /// step: a tap is wholly before or after it). The phone-call hook's old
    /// read-then-toggle did unmute in that interleaving (the control).
    #[test]
    fn set_mute_sets_and_a_racing_toggle_cannot_unmute_it() {
        use std::sync::atomic::AtomicBool;
        let f = AtomicBool::new(false);
        assert!(set_flag(&f, true));
        assert!(!set_flag(&f, true), "the second call changes nothing");
        assert!(f.load(Ordering::Relaxed));

        // The interleaving the hook lost: read unmuted, the user mutes, then
        // the hook acts. A set leaves it muted, a toggle unmuted.
        let f = AtomicBool::new(false);
        let read = f.load(Ordering::Relaxed);
        f.fetch_xor(true, Ordering::Relaxed); // the user's tap
        assert!(!read);
        set_flag(&f, true);
        assert!(f.load(Ordering::Relaxed), "set_mute(true) after a tap");
        let g = AtomicBool::new(false);
        let read = g.load(Ordering::Relaxed);
        g.fetch_xor(true, Ordering::Relaxed);
        if !read {
            g.fetch_xor(true, Ordering::Relaxed); // the old hook's toggle
        }
        assert!(!g.load(Ordering::Relaxed), "control: the old hook unmuted");
    }

    /// Mic privacy (1.15, warm push-to-talk): muted closes the microphone
    /// whatever the key does, so nothing runs while muted (the capture task
    /// that holds the device ends, and with it the stream's callbacks);
    /// unmuted opens it again, which is the cold start an unmute pays.
    /// Deafen and the mic test close it between presses; voice activation
    /// and always-on keep 1.14's rules, and so does a host without capture
    /// timestamps (Android).
    #[test]
    fn muted_means_the_microphone_is_off() {
        use crate::app_state::VoiceMode::{AlwaysOn, Ptt, Vad};
        for held in [false, true] {
            assert_eq!(
                ptt_mic_plan(true, Ptt, true, false, false, held),
                MicPlan::Close
            );
            assert_eq!(
                ptt_mic_plan(true, Ptt, true, true, true, held),
                MicPlan::Close
            );
        }
        assert_eq!(
            ptt_mic_plan(true, Ptt, false, false, false, false),
            MicPlan::Open
        );
        assert_eq!(
            ptt_mic_plan(true, Ptt, false, false, false, true),
            MicPlan::Open
        );
        // deafened, or lent to the mic test: closed between presses, a held
        // press keeps it until its release
        for (deaf, test) in [(true, false), (false, true)] {
            assert_eq!(
                ptt_mic_plan(true, Ptt, false, deaf, test, false),
                MicPlan::Close
            );
            assert_eq!(
                ptt_mic_plan(true, Ptt, false, deaf, test, true),
                MicPlan::Leave
            );
        }
        for mode in [Vad, AlwaysOn] {
            for muted in [false, true] {
                assert_eq!(
                    ptt_mic_plan(true, mode, muted, false, false, false),
                    MicPlan::Leave
                );
            }
        }
        assert_eq!(
            ptt_mic_plan(false, Ptt, false, false, false, false),
            MicPlan::Leave
        );
        assert_eq!(
            ptt_mic_plan(false, Ptt, true, false, false, false),
            MicPlan::Leave
        );
    }

    /// Mic privacy (w3-warm review F1): a press whose microphone did not
    /// open leaves no key down, since the UI sends no release for it; a
    /// game's hold stays the game's to release.
    #[test]
    fn a_press_that_failed_to_open_holds_nothing() {
        use std::sync::atomic::AtomicBool;
        let keys = l4f_audio::voice_send::KeyLog::new();
        let (user, game) = (AtomicBool::new(true), AtomicBool::new(false));
        keys.set(true);
        forget_failed_press(&user, &game, &keys);
        assert!(!keys.held() && !user.load(Ordering::Relaxed));

        let (user, game) = (AtomicBool::new(true), AtomicBool::new(true));
        keys.set(true);
        forget_failed_press(&user, &game, &keys);
        assert!(keys.held() && !user.load(Ordering::Relaxed));
    }

    /// F1's wiring (w3-warm review), as the source says it: the microphone
    /// opened for the call is opened as the call's (its gate starts closed),
    /// a failed press is forgotten, and the presses open as presses.
    #[test]
    fn the_calls_microphone_and_a_failed_press_are_wired() {
        let src = include_str!("commands.rs");
        let code = &src[..src.find("#[cfg(test)]\nmod tests {").expect("the tests")];
        let body = |from: &str| -> &str {
            let at = code.find(from).expect(from);
            let body = &code[at..];
            &body[..body.find("\n}\n").expect("the end of the fn")]
        };
        let settle = body("pub(crate) async fn settle_ptt_mic(");
        assert!(settle.contains("MicOpener::Call") && !settle.contains("MicOpener::Press"));
        let press = body("pub(crate) async fn do_start_transmit(");
        assert!(press.contains("MicOpener::Press") && press.contains("forget_failed_press("));
        let game = body("pub(crate) async fn sdk_set_transmit(");
        assert!(game.contains("MicOpener::Press") && !game.contains("MicOpener::Call"));
    }

    #[test]
    fn a_path_on_another_computer_is_refused() {
        // On Windows each of these sends the user's NTLM hash to `attacker`
        assert!(refuse_remote_path(r"\\attacker\share\ping.wav").is_err());
        assert!(refuse_remote_path(r"\\?\UNC\attacker\share").is_err());
        assert!(refuse_remote_path(r"  \\attacker\share").is_err());
        assert!(refuse_remote_path("/home/me/sounds/ping.wav").is_ok());
        assert!(refuse_remote_path(r"C:\Users\me\ping.wav").is_ok());
        // Windows: every two-slash form, and the NT namespace (S-038)
        for remote in [
            r"//attacker/share",
            r"/\attacker\share",
            r"\/attacker/share",
            r"\??\UNC\attacker\share",
        ] {
            assert!(is_remote_path(remote, true), "{remote}");
        }
        assert!(!is_remote_path(r"C:\Users\me\ping.wav", true));
        assert!(!is_remote_path(r"\Users\me\ping.wav", true));
        // Elsewhere `//` is a local path
        assert!(!is_remote_path("//home/me/ping.wav", false));
    }

    /// S-039: a server stored as checked against the public roots is never
    /// stored as taking a self-signed certificate by the connect or open-list
    /// saves; only `save_server` widens it, after asking.
    #[test]
    fn trust_is_never_widened_behind_the_users_back() {
        let server = |host: &str, self_signed: bool| crate::config::SavedServer {
            name: host.into(),
            host: host.into(),
            port: 9987,
            username: "me".into(),
            accept_self_signed: self_signed,
            account: false,
        };
        let config = crate::config::AppConfig {
            saved_servers: vec![
                server("checked.example", false),
                server("pinned.example", true),
            ],
            ..Default::default()
        };
        assert!(!self_signed_as_saved(
            &config,
            "checked.example",
            9987,
            true
        ));
        assert!(self_signed_as_saved(&config, "pinned.example", 9987, true));
        assert!(self_signed_as_saved(&config, "new.example", 9987, true));
        assert!(!self_signed_as_saved(&config, "new.example", 9987, false));
        // Another port is another server
        assert!(self_signed_as_saved(&config, "checked.example", 9988, true));
    }
}

/// Whether the game SDK is available here, on, and which port it uses.
#[tauri::command]
pub async fn get_sdk_status(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    // The live game too: Settings opened after the game connected missed the
    // `sdk-status` event and would otherwise claim nothing is connected.
    let game = state
        .sdk_game
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    // Why the port could not be taken, if that is the case: otherwise the
    // panel shows the integration as on and simply never connects.
    let error = state
        .sdk_listen_error
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let config = state.config();
    Ok(serde_json::json!({
        "available": cfg!(not(target_os = "android")),
        "enabled": config.sdk_enabled,
        "port": config.sdk_port,
        "origins": config.sdk_allowed_origins,
        "mumblelink": config.mumblelink_enabled,
        "beaconAllowed": config.sdk_beacon_allowed,
        "transmitAllowed": config.sdk_transmit_allowed,
        "connected": game.is_some(),
        "game": game.unwrap_or_default(),
        "listening": config.sdk_enabled && error.is_none(),
        "error": error,
    }))
}

/// Turn the game SDK on or off and set its port and extra allowed origins.
/// The listener picks the change up within a second.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn set_sdk_config(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    enabled: Option<bool>,
    port: Option<u16>,
    origins: Option<Vec<String>>,
    beacon_allowed: Option<bool>,
    transmit_allowed: Option<bool>,
    mumblelink: Option<bool>,
) -> Result<(), String> {
    if let Some(port) = port {
        if port < 1024 {
            return Err("port must be 1024 or above".into());
        }
    }
    let origins: Option<Vec<String>> = origins.map(|list| {
        list.into_iter()
            .map(|o| o.trim().to_string())
            .filter(|o| !o.is_empty())
            .collect()
    });
    // `null` is every sandboxed frame, data: URL and file:// page at once,
    // never one game: refused outright (S-011; serve a test page from localhost)
    if origins
        .iter()
        .flatten()
        .any(|o| o.eq_ignore_ascii_case("null"))
    {
        return Err("\"null\" cannot be allowed: it stands for every sandboxed or file:// page. Serve a test page from localhost instead.".into());
    }
    // Only plain origins, and few of them: what the native confirm shows is
    // exactly what will be matched (S-040)
    if let Some(list) = &origins {
        if list.len() > 16 {
            return Err("at most 16 extra origins".into());
        }
        if let Some(bad) = list.iter().find(|o| !voipc_game::origin_well_formed(o)) {
            return Err(format!(
                "not an origin (scheme://host[:port]): {}",
                bad.chars()
                    .filter(|c| !c.is_control())
                    .take(60)
                    .collect::<String>()
            ));
        }
    }
    // What this change would allow that is not allowed now
    let (new_origins, beacon_on, transmit_on) = {
        let config = state.config();
        let new_origins: Vec<String> = origins
            .iter()
            .flatten()
            .filter(|o| !config.sdk_allowed_origins.contains(o))
            .cloned()
            .collect();
        (
            new_origins,
            beacon_allowed == Some(true) && !config.sdk_beacon_allowed,
            transmit_allowed == Some(true) && !config.sdk_transmit_allowed,
        )
    };
    if !new_origins.is_empty() {
        let list: Vec<String> = new_origins
            .iter()
            .enumerate()
            .map(|(i, o)| format!("{}. {o}", i + 1))
            .collect();
        let text = format!(
            "Let pages from these origins place people in your voice mix, as a game would?\n\n{}\n\n\
             Only add an origin your game or mod's own documentation names.",
            list.join("\n")
        );
        confirm_natively("VoIPC — game integration", &text).await?;
    }
    if beacon_on {
        confirm_natively(
            "VoIPC — game integration",
            "Let a game broadcast your position to the channel?",
        )
        .await?;
    }
    if transmit_on {
        confirm_natively(
            "VoIPC — game integration",
            "Let a game press your push-to-talk, opening your microphone?",
        )
        .await?;
    }
    // The guard is dropped before the revocations below: they await, and the
    // config mutex is a std one that the SDK socket takes every frame.
    {
        let mut config = state.config();
        if let Some(enabled) = enabled {
            config.sdk_enabled = enabled;
        }
        if let Some(port) = port {
            config.sdk_port = port;
        }
        if let Some(origins) = origins {
            config.sdk_allowed_origins = origins;
        }
        // The two things a game may do *to* the user rather than for them.
        // Both off by default.
        if let Some(v) = beacon_allowed {
            config.sdk_beacon_allowed = v;
        }
        if let Some(v) = transmit_allowed {
            config.sdk_transmit_allowed = v;
        }
        if let Some(v) = mumblelink {
            config.mumblelink_enabled = v;
        }
        crate::config::save_config(&config)?;
    }

    // Taking consent back has to act on what is happening *now*, not on the
    // next thing the game asks for. Both switches were read fresh per request,
    // which meant a held microphone stayed open for up to a minute and a beacon
    // kept broadcasting until the socket died — a revocation the user cannot
    // see the effect of is not a revocation.
    if transmit_allowed == Some(false) {
        let _ = sdk_set_transmit(&state, app, false).await;
    }
    if beacon_allowed == Some(false) {
        // Wherever a game armed it: the beacon belongs to the connection it
        // said hello on, which need not be the voice one any more.
        for connection in state.connections.read().await.values() {
            let mut spatial = connection
                .spatial
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if spatial.beacon {
                // The game keeps placing the listener locally; nothing leaves
                // the machine any more. Their own switch decides again, which
                // is what `clear_positions` would have restored anyway.
                spatial.sync = spatial.user_sync;
            }
        }
    }
    Ok(())
}
