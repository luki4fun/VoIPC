use std::sync::atomic::Ordering;
use std::sync::PoisonError;

use serde::Serialize;
use tauri::State;

use voipc_protocol::messages::ClientMessage;

use crate::app_state::{conn, AppState};
use crate::native_confirm::confirm_natively;
use crate::network;
use crate::network::capture::{sdk_set_transmit, stop_capture};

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
    // 32 characters for the name and 5 for its "#0000" tag; the server checks each part. A
    // provider's sign-in has no name yet: its answer decides the account.
    let named = !matches!(account, Some(crate::account::AccountArgs::Provider { .. }));
    if (named && username.is_empty()) || username.chars().count() > 37 {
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
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    // Subscribing to a text channel is not a move
    let is_text = network::is_text_channel(&connection.channels, channel_id);
    // The room we stand in, the call on this connection: no move, so nothing is sent
    if !is_text && network::stands_in(connection, channel_id) {
        return Ok(());
    }
    if !is_text && channel_id != 0 {
        network::person_moves(&state.user_moved, &connection.voice_asked_at);
    } else if !is_text {
        // Leaving is the person's own move too: a game's next `hello` may not undo it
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
    // confirms the move (UserList, handled in network/roster.rs), and our share
    // and what we watch end only then: a rejected join (wrong password, channel
    // full) must leave the current channel's voice and shares working.
    drop(conns);
    // A leave is the user's to make, not the server's to confirm: the
    // microphone closes now (dive 6 F10), and the shares end
    if channel_id == 0 && !is_text {
        network::leave_voice_now(&state, &app, &server).await;
    }
    Ok(())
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

/// Accept a channel invite.
#[tauri::command]
pub async fn accept_invite(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = conn(&conns, &server)?;
    if !network::is_text_channel(&connection.channels, channel_id) {
        network::person_moves(&state.user_moved, &connection.voice_asked_at);
    }
    network::send_tcp_message(
        &connection.tcp_tx,
        &ClientMessage::AcceptInvite { channel_id },
    )
    .await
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

/// The devices a picker shows, with the `saved` one among them for as long as it is `there`: the
/// lists leave out names that are no device anybody means, and somebody may have picked one of
/// those before they did. The page would call it "not connected".
fn with_saved(
    listed: Vec<l4f_audio::device::AudioDeviceInfo>,
    saved: Option<String>,
    there: impl Fn(&str) -> bool,
) -> Vec<AudioDeviceInfo> {
    let mut list: Vec<AudioDeviceInfo> = listed
        .into_iter()
        .map(|d| AudioDeviceInfo {
            name: d.name,
            is_default: d.is_default,
        })
        .collect();
    if let Some(name) = saved.filter(|s| !s.is_empty() && list.iter().all(|d| d.name != *s)) {
        if there(&name) {
            list.push(AudioDeviceInfo {
                name,
                is_default: false,
            });
        }
    }
    list
}

/// Get available audio input devices.
#[tauri::command]
pub fn get_input_devices(state: State<'_, AppState>) -> Result<Vec<AudioDeviceInfo>, String> {
    let saved = state.config().input_device.clone();
    let devices = l4f_audio::device::list_input_devices().map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "android"))]
    let there = |name: &str| l4f_audio::device::get_input_device(Some(name)).is_ok();
    // Android has its default only, and no device by name
    #[cfg(target_os = "android")]
    let there = |_: &str| false;
    Ok(with_saved(devices, saved, there))
}

/// Get available audio output devices.
#[tauri::command]
pub fn get_output_devices(state: State<'_, AppState>) -> Result<Vec<AudioDeviceInfo>, String> {
    let saved = state.config().output_device.clone();
    let devices = l4f_audio::device::list_output_devices().map_err(|e| e.to_string())?;
    // An output that is not there gives the default one: only its own name says it is
    #[cfg(not(target_os = "android"))]
    let there = |name: &str| {
        l4f_audio::device::get_output_device(Some(name))
            .ok()
            .and_then(|d| l4f_audio::device::device_name(&d))
            .is_some_and(|found| found == name)
    };
    #[cfg(target_os = "android")]
    let there = |_: &str| false;
    Ok(with_saved(devices, saved, there))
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

// ---------------------------------------------------------------------------
// Voice activation (VAD) commands
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Per-user volume control
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Audio effects the listener chose
//
// Per-user effects and the listener's own room are local, like the per-user
// volumes: nothing about them reaches the wire, and nobody else can tell.
// While a game drives the mix they are stored but not rendered — the game owns
// the receiver side, because one player may be heard directly by one listener
// and over a phone by another at the same moment.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Proximity chat: positions
//
// Positions are local state. The room view writes them from drags, the game
// SDK writes them from the game, and only "sync my position" puts our own on
// the wire, as an encrypted position beacon sent by network.rs's beacon task
// (at most ten a second, plus a keepalive once a second).
// ---------------------------------------------------------------------------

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

/// What a notification sounds like.
#[cfg_attr(target_os = "android", allow(dead_code))]
enum Sound {
    /// The user's own, checked by [`validate_sound_path`].
    File(std::path::PathBuf),
    /// A built-in one, rendered.
    Tone(Vec<f32>),
}

/// The output chosen in Settings, which the call plays on. The default where none is chosen, or
/// the chosen one does not open: a raw ALSA device takes one stream, and that is the call's.
#[cfg(not(target_os = "android"))]
fn open_output(chosen: Option<&str>) -> Result<rodio::MixerDeviceSink, rodio::DeviceSinkError> {
    if let Some(name) = chosen {
        let opened = l4f_audio::device::get_output_device(Some(name))
            .map_err(|e| e.to_string())
            .and_then(|device| {
                rodio::DeviceSinkBuilder::from_device(device)
                    .and_then(|builder| builder.open_sink_or_fallback())
                    .map_err(|e| e.to_string())
            });
        match opened {
            Ok(sink) => return Ok(sink),
            Err(e) => tracing::debug!("a sound goes to the default output: {e}"),
        }
    }
    rodio::DeviceSinkBuilder::open_default_sink()
}

/// Play a sound in a background thread via rodio, on the output `chosen` in Settings. Nothing on
/// Android, where the page asks MainActivity for its tones.
///
/// At most [`MAX_SOUNDS`] at once: each one is a thread and an output stream,
/// and a server can make the events behind them (joins, leaves, messages,
/// pokes) arrive as fast as it likes. A sound over the limit is skipped —
/// four already playing say the same thing.
fn play_sound(sound: Sound, chosen: Option<String>) {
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
            let Ok(mut device_sink) = open_output(chosen.as_deref()) else {
                tracing::warn!("Failed to open audio output for notification sound");
                return;
            };
            // It prints a warning when dropped, which here is after every sound
            device_sink.log_on_drop(false);
            let player = rodio::Player::connect_new(device_sink.mixer());
            match sound {
                Sound::File(path) => {
                    let Ok(file) = std::fs::File::open(&path) else {
                        tracing::warn!("Failed to open a sound file of the user's");
                        return;
                    };
                    let Ok(source) = rodio::Decoder::new(std::io::BufReader::new(file)) else {
                        tracing::warn!("Failed to decode a sound file of the user's");
                        return;
                    };
                    player.append(source);
                }
                Sound::Tone(samples) => {
                    player.append(rodio::buffer::SamplesBuffer::new(
                        std::num::NonZero::<u16>::MIN,
                        const { std::num::NonZero::new(crate::tones::RATE).unwrap() },
                        samples,
                    ));
                }
            }
            player.sleep_until_end();
            // The device still holds the end of it, and a tone is little more than that
            std::thread::sleep(std::time::Duration::from_millis(250));
        });
    }
    #[cfg(target_os = "android")]
    let _ = (sound, chosen);
}

/// Play a notification sound for the given event name: the file chosen for it, or else `tone`.
/// Reads sound settings from AppConfig. Silently returns Ok if disabled.
#[tauri::command]
pub fn play_notification_sound(
    state: State<'_, AppState>,
    name: String,
    tone: Vec<crate::tones::Note>,
) -> Result<(), String> {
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

    // A file moved or deleted since: its event still sounds
    let file = entry.path.as_deref().filter(|p| !p.is_empty());
    let sound = match file.and_then(|p| validate_sound_path(p).ok()) {
        Some(path) => Sound::File(path),
        None => Sound::Tone(crate::tones::render(&tone)?),
    };

    let output = config.output_device.clone();
    drop(config); // Release the lock before spawning
    play_sound(sound, output);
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
pub fn preview_sound(state: State<'_, AppState>, path: String) -> Result<(), String> {
    let sound = Sound::File(validate_sound_path(&path)?);
    play_sound(sound, state.config().output_device.clone());
    Ok(())
}

/// Play a built-in tone for preview purposes, whether its event is on or not.
#[tauri::command]
pub fn preview_tone(
    state: State<'_, AppState>,
    tone: Vec<crate::tones::Note>,
) -> Result<(), String> {
    let sound = Sound::Tone(crate::tones::render(&tone)?);
    play_sound(sound, state.config().output_device.clone());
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

    /// VOX-07: a device picked before its name left the lists stays in the picker; one that is
    /// not there does not come back.
    #[test]
    fn the_saved_device_stays_in_the_list_while_it_is_there() {
        let listed = || {
            vec![l4f_audio::device::AudioDeviceInfo {
                name: "default".into(),
                is_default: true,
            }]
        };
        let names = |saved: Option<&str>, there: bool| -> Vec<String> {
            with_saved(listed(), saved.map(str::to_owned), |_| there)
                .into_iter()
                .map(|d| d.name)
                .collect()
        };
        assert_eq!(names(Some("front:CARD=PCH,DEV=0"), true).len(), 2);
        assert_eq!(names(Some("front:CARD=PCH,DEV=0"), false), ["default"]);
        assert_eq!(names(Some("default"), true), ["default"]);
        assert_eq!(names(Some(""), true), ["default"]);
        assert_eq!(names(None, true), ["default"]);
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

    /// Tauri's own image, menu and tray commands open a picture by any path the page names, past
    /// [`refuse_remote_path`]; the page uses none of them. `core:default` holds all three.
    #[test]
    fn the_page_may_call_no_core_command_that_opens_a_path() {
        let page: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
        let allowed: Vec<&str> = page["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().expect("a plain permission"))
            .collect();
        assert!(allowed.contains(&"core:event:default"), "{allowed:?}");
        for opens in ["core:default", "core:image", "core:menu", "core:tray"] {
            assert!(!allowed.iter().any(|p| p.starts_with(opens)), "{opens}");
        }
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
