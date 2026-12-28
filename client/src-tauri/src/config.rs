use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// Why the settings were not saved the last time, and where a file that could not be read was
/// put: most callers only log it, so `storage_trouble.rs` tells the page.
static NOT_SAVED: Mutex<Option<String>> = Mutex::new(None);
static REPLACED: Mutex<Option<String>> = Mutex::new(None);
/// Why the settings that are there could not be opened at the start: nothing is written over
/// them in this run.
static SHUT: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn trouble() -> (Option<String>, Option<String>) {
    let of = |m: &Mutex<Option<String>>| m.lock().unwrap_or_else(|e| e.into_inner()).clone();
    (of(&NOT_SAVED), of(&REPLACED))
}

/// Overridden data directory (set via init_data_dir on Android).
static DATA_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// Set the data directory explicitly. Called from lib.rs setup on Android
/// with Tauri's app_data_dir(). Must be called before any other config function.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn init_data_dir(dir: PathBuf) {
    let _ = DATA_DIR_OVERRIDE.set(dir);
}

/// Settings for a single notification sound event.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundEntry {
    pub enabled: bool,
    /// Absolute path to audio file (.mp3, .wav, or .ogg). None = the built-in tone.
    pub path: Option<String>,
}

impl Default for SoundEntry {
    fn default() -> Self {
        Self {
            enabled: true,
            path: None,
        }
    }
}

/// All notification sound settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct SoundSettings {
    pub channel_switch: SoundEntry,
    pub user_joined: SoundEntry,
    pub user_left: SoundEntry,
    pub disconnected: SoundEntry,
    pub direct_message: SoundEntry,
    pub channel_message: SoundEntry,
    pub poke: SoundEntry,
}

/// A saved server entry shown in the connect dialog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedServer {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub accept_self_signed: bool,
    /// `username` is a relay account there, signed in with this device's key.
    #[serde(default)]
    pub account: bool,
}

/// Persistent user configuration, saved as `settings.json` in the VoIPC data directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    // Audio
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub volume: f32,
    /// Capture-side microphone gain (1.0 = unity, clamped 0.0–4.0).
    pub input_gain: f32,
    pub noise_suppression: bool,

    // Voice mode
    pub voice_mode: String,
    pub vad_threshold_db: f32,

    // PTT
    /// Missing from a settings file that was there before: it goes on with the key it had. Only a
    /// new install starts with the new default (`AppConfig::default`).
    #[serde(default = "ptt_key_before_1_18")]
    pub ptt_key: String,
    pub ptt_hold_mode: bool,
    /// Optional global hotkeys (binding strings like "Ctrl+M"; None = unbound).
    pub mute_key: Option<String>,
    pub deafen_key: Option<String>,

    // Mute/Deafen (restored on next connect)
    pub muted: bool,
    pub deafened: bool,

    /// Fill in the last server at the next start. On until turned off; the browser's is off until
    /// turned on, since its page knows the server and its device may be shared.
    pub remember_connection: bool,
    pub last_host: Option<String>,
    pub last_port: Option<u16>,
    pub last_username: Option<String>,
    pub last_accept_self_signed: Option<bool>,
    /// Saved servers for the connect dialog (keyed by host:port).
    pub saved_servers: Vec<SavedServer>,
    /// The servers that were open when the app last changed them, in the order
    /// they were opened: what a start with `auto_connect` reconnects. Empty in
    /// a config written before several servers could be open at once.
    #[serde(default)]
    pub open_servers: Vec<SavedServer>,

    // Screen share
    /// Codec our own screen share is encoded with: "h264" (default — every
    /// viewer decodes it, browsers included) or "h265" (smaller, but no browser
    /// on Linux and no Firefox anywhere can decode it).
    pub screen_share_codec: String,
    /// The Linux portal's token for the last screen or window shared (1.13, "Share again"):
    /// it restores that choice without the dialog until the person revokes it on their
    /// desktop or presses Forget in the picker. Only in this 0600 file; None when nothing is
    /// remembered.
    pub screencast_restore_token: Option<String>,

    // Proximity chat
    /// Render voices positionally in proximity channels. Off gives everyone
    /// the plain centred mix (mono headsets, hearing in one ear, preference).
    pub spatial_audio: bool,
    /// Whether a screen share's audio is placed at its sharer's position or
    /// stays centred. Each viewer decides for themselves.
    pub screen_audio_spatial: bool,
    /// Our own microphone's lane: the effect it is sent through, plus three
    /// 0–10 levels. Everybody hears all of it — it is rendered into the voice
    /// before Opus, so no listener can turn it off.
    ///
    /// The lanes we listen through carry the same four controls, but those are
    /// per connection and are not saved: a user id is a session id.
    pub mic_effect: String,
    pub mic_muffle: u8,
    pub mic_reverb: u8,
    pub mic_water: u8,
    /// Which version of the first-run audio setup this user has been through;
    /// 0 (the default) means never.
    ///
    /// A version rather than a bool so a later release that adds a step can
    /// ask again. It cannot be derived from the other settings: `voice_mode`
    /// defaults to `"ptt"` whether or not anybody chose it, and a null
    /// `input_device` legitimately means "whatever the system picks".
    #[serde(default)]
    pub audio_setup_version: u32,
    /// Accept connections from a game on the local SDK port.
    pub sdk_enabled: bool,
    /// Port the game SDK listens on (loopback only).
    pub sdk_port: u16,
    /// Extra browser origins allowed to connect to the SDK, on top of the
    /// built-in game-runtime patterns. `"null"` covers a `file://` page.
    pub sdk_allowed_origins: Vec<String>,
    /// Follow MumbleLink: a block of shared memory some games write their own
    /// player's position into. Off by default — any local process can write
    /// one, so it is an input the user opts into like the SDK socket.
    ///
    /// Reading it only places people locally. Peers see the position only if
    /// `sdk_beacon_allowed` is on as well, exactly as for a game in beacon
    /// mode, because it is the same broadcast.
    #[serde(default)]
    pub mumblelink_enabled: bool,
    /// May a game broadcast the user's position to the channel?
    ///
    /// Off by default, and the *only* way `sync` is ever turned on by anything
    /// but the user's own switch. Positions a game feeds in stay on the
    /// machine unless this is on; with it on, one's own position goes out
    /// encrypted like voice, and every member of the channel receives it.
    #[serde(default)]
    pub sdk_beacon_allowed: bool,
    /// May a game press the user's push-to-talk, so the in-game radio key is
    /// the only key they have to hold? Off by default. It can never override
    /// mute, and it is released the moment the game stops driving.
    #[serde(default)]
    pub sdk_transmit_allowed: bool,

    // QoL
    pub sounds: SoundSettings,
    pub auto_connect: bool,
    /// Answer newcomers' requests for recent channel chat (E2E, pairwise), and give
    /// who joins a channel's log our older keys. Off until turned on, per device.
    pub share_channel_history: bool,
    /// The one reset of that switch has run (`share_off_once`). `true` for a new
    /// install, and a file from before it reads `false`.
    #[serde(default)]
    pub share_off_once: bool,
    /// That reset turned a saved `true` off: one notice is owed.
    pub share_off_notice: bool,
    /// Volunteer as a keyholder for text channels' group keys (on by default,
    /// desktop only).
    pub help_hold_keys: bool,

    // Appearance
    /// Everything the UI remembers about how it looks: which layout, which
    /// palette and any per-colour overrides, panel widths, message density,
    /// zoom.
    ///
    /// Deliberately opaque to Rust and round-tripped verbatim. Nothing here has
    /// a second owner — no Rust code reads a byte of it — so unlike the audio
    /// and hotkey settings it is written as one blob rather than through a
    /// command per field. That also means a new palette colour is a TypeScript
    /// change and nothing else, and a client that meets a file written by a
    /// newer one keeps the keys it does not understand instead of dropping
    /// them on the next save.
    ///
    /// A `Value` rather than a `String` so `settings.json` stays readable and
    /// hand-editable instead of carrying one long escaped line.
    #[serde(default)]
    pub ui_prefs: serde_json::Value,

    // Storage
    /// Path to the encrypted chat history file. None = not yet configured (first run).
    pub chat_history_path: Option<String>,
    /// User chose to skip the encrypted chat vault — chat stays in-memory
    /// only and the first-run setup gate is not shown.
    pub chat_history_disabled: bool,
    /// How many conversations the archive keeps — channels and people
    /// together, across every server. 0 keeps all of them.
    ///
    /// What it bounds is the whole map being re-serialised on each save, not
    /// anything about the chat itself: a conversation is capped at 500 messages
    /// wherever it came from, and a history hand-off at 50. So the honest
    /// default is a large number and the honest option is none at all — what
    /// this drops is somebody's oldest conversations off their own disk.
    #[serde(default = "default_max_conversations")]
    pub max_conversations: u32,
    /// Most the file cache (`files.rs`) holds, in MiB: the blobs of files
    /// sent and loaded here, least recently used out first.
    #[serde(default = "default_file_cache_mb")]
    pub file_cache_mb: u64,
    /// The relay id each address said at its last account sign-in (address →
    /// hex). A server that names the id another address has here is refused
    /// before any password secret goes to it (`SignIn::expect_relay`).
    #[serde(default)]
    pub relay_ids: std::collections::BTreeMap<String, String>,
    /// Look for a new VoIPC once a day (desktop NSIS and AppImage builds).
    /// Each look tells GitHub this address and version, hence the switch.
    pub check_updates: bool,
    /// The file's format. A newer VoIPC that changes the meaning of a key
    /// raises it; this version then reads what it can and saves nothing.
    pub format: u32,
    /// Keys this version does not know, written back as they are, so an
    /// older VoIPC does not delete a newer one's settings.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The `settings.json` format this build writes.
pub const SETTINGS_FORMAT: u32 = 1;

/// The voice gate's default level bar with noise suppression on: RNNoise's
/// speech bar decides together with it, so the level bar can sit low and let
/// the soft start of words through (1.15 T2.3).
pub const VAD_THRESHOLD_NS_ON_DB: f32 = -50.0;
/// The default with noise suppression off, 1.14's: the level bar then decides
/// alone, and -50 dBFS sits inside a noisy room's own noise (W4R-3: 98 % of
/// frames went out instead of 83 %, the gate closing half as often).
pub const VAD_THRESHOLD_NS_OFF_DB: f32 = -40.0;

/// The voice-activation threshold once noise suppression is switched to
/// `noise_suppression`: a threshold still at the other setting's default
/// moves to this one's, and one the user set stays where it is.
pub fn vad_threshold_after_ns_switch(noise_suppression: bool, threshold_db: f32) -> f32 {
    let (from, to) = if noise_suppression {
        (VAD_THRESHOLD_NS_OFF_DB, VAD_THRESHOLD_NS_ON_DB)
    } else {
        (VAD_THRESHOLD_NS_ON_DB, VAD_THRESHOLD_NS_OFF_DB)
    };
    if threshold_db == from {
        to
    } else {
        threshold_db
    }
}

/// The push-to-talk key a new install starts with: one nobody types with, since the desktop app
/// hears it in every program. It was Space until 1.18, which opened the microphone at each space
/// typed anywhere during a call.
pub const DEFAULT_PTT_KEY: &str = "ControlRight";

fn ptt_key_before_1_18() -> String {
    "Space".into()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            volume: 1.0,
            input_gain: 1.0,
            noise_suppression: true,
            voice_mode: "ptt".into(),
            vad_threshold_db: VAD_THRESHOLD_NS_ON_DB,
            ptt_key: DEFAULT_PTT_KEY.into(),
            ptt_hold_mode: true,
            mute_key: None,
            deafen_key: None,
            muted: false,
            deafened: false,
            remember_connection: true,
            last_host: None,
            last_port: None,
            last_username: None,
            last_accept_self_signed: None,
            saved_servers: Vec::new(),
            open_servers: Vec::new(),
            screen_share_codec: "h264".into(),
            screencast_restore_token: None,
            spatial_audio: true,
            screen_audio_spatial: true,
            mic_effect: "none".into(),
            mic_muffle: 0,
            mic_reverb: 0,
            mic_water: 0,
            audio_setup_version: 0,
            sdk_enabled: false,
            sdk_port: 39987,
            sdk_allowed_origins: Vec::new(),
            mumblelink_enabled: false,
            sdk_beacon_allowed: false,
            sdk_transmit_allowed: false,
            sounds: SoundSettings::default(),
            auto_connect: false,
            share_channel_history: false,
            share_off_once: true,
            share_off_notice: false,
            help_hold_keys: true,
            // Null, not `{}`: "nothing has been chosen yet" is the state the
            // whole appearance blob starts in, and an empty object would be
            // indistinguishable from a user who reset every preference. What
            // the first-run picker itself keys on is `layout_asked_version`,
            // which is 0 either way.
            ui_prefs: serde_json::Value::Null,
            chat_history_path: None,
            chat_history_disabled: false,
            max_conversations: default_max_conversations(),
            file_cache_mb: default_file_cache_mb(),
            relay_ids: Default::default(),
            check_updates: true,
            format: SETTINGS_FORMAT,
            extra: serde_json::Map::new(),
        }
    }
}

/// Returns the VoIPC data directory.
/// - Desktop: `~/.config/VoIPC/` (Linux) or `%APPDATA%/VoIPC` (Windows)
/// - Android: Tauri's `app_data_dir()` (set via `init_data_dir` in setup)
///
/// Creates the directory if it doesn't exist.
pub fn data_dir() -> PathBuf {
    let dir = if let Some(d) = DATA_DIR_OVERRIDE.get() {
        d.clone()
    } else if cfg!(test) {
        // Tests never touch the person's real settings, pins or history
        std::env::temp_dir().join(format!("voipc-test-{}", std::process::id()))
    } else {
        own_dir(dirs::config_dir()).unwrap_or_else(no_own_dir)
    };
    // Private to this user: it holds the servers, names and pins, and the
    // history's salt. No fallback into a shared temp directory, where another
    // user could have made it first and swap what we read.
    static TIGHTENED: std::sync::Once = std::sync::Once::new();
    TIGHTENED.call_once(|| {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        if let Err(e) = builder.create(&dir) {
            tracing::error!("failed to create VoIPC config directory {:?}: {e}", dir);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
    });
    dir
}

/// Our folder in this user's own settings folder; None when the system names no such folder (no
/// home directory).
fn own_dir(settings: Option<PathBuf>) -> Option<PathBuf> {
    settings.map(|dir| dir.join("VoIPC"))
}

/// With no folder of this user's own there is nowhere to keep the servers, pins and keys: a
/// shared one is another user's to make first and read. So the app says it and ends.
fn no_own_dir() -> PathBuf {
    // Setup names Android's before anything asks (`init_data_dir`); the app's own there
    if cfg!(target_os = "android") {
        return std::env::temp_dir().join("VoIPC");
    }
    eprintln!("VoIPC found no settings folder for this user (is HOME set?), so it cannot start.");
    std::process::exit(1);
}

/// Returns the path to `settings.json` in the VoIPC data directory.
pub fn config_path() -> PathBuf {
    data_dir().join("settings.json")
}

/// Returns the default path to `chat_history.bin` in the VoIPC data directory.
pub fn default_max_conversations() -> u32 {
    1000
}

/// 1 GiB, and 256 MiB on Android: a phone has less room, and the cache is in
/// app data, which the system never clears on its own (D2-15).
pub fn default_file_cache_mb() -> u64 {
    if cfg!(target_os = "android") {
        256
    } else {
        1024
    }
}

pub fn default_chat_history_path() -> PathBuf {
    data_dir().join("chat_history.bin")
}

/// Resolves the chat history file path from config.
/// If `chat_history_path` is set, uses that; otherwise falls back to the default.
pub fn resolve_chat_history_path(config: &AppConfig) -> PathBuf {
    match &config.chat_history_path {
        Some(p) => PathBuf::from(p),
        None => default_chat_history_path(),
    }
}

/// Load config from disk. Returns defaults on any error (missing file, parse
/// error). A file that does not parse is kept aside first
/// (`settings.json.unreadable-<unix>`): the next save would otherwise replace
/// it, and with it the remembered servers and relay ids. One that cannot be opened may be well,
/// so it stays where it is and this run saves nothing (`SHUT`).
pub fn load_config() -> AppConfig {
    let path = config_path();
    let loaded = load_config_at(&path);
    let shut = loaded.as_ref().err().map(|e| {
        tracing::warn!(
            "{} cannot be opened ({e}): using defaults, saving nothing",
            path.display()
        );
        format!("they could not be read at the start ({e}). Start VoIPC again")
    });
    *NOT_SAVED.lock().unwrap_or_else(|e| e.into_inner()) = shut.clone();
    *SHUT.lock().unwrap_or_else(|e| e.into_inner()) = shut;
    loaded.unwrap_or_default()
}

/// The switch used to start on and be ticked in the copies question, so a saved `true`
/// cannot say whether anyone chose it. Once, for everyone: off, with a notice if it was
/// on. Whether anything changed.
fn share_off_once(config: &mut AppConfig) -> bool {
    if config.share_off_once {
        return false;
    }
    config.share_off_notice = config.share_channel_history;
    config.share_channel_history = false;
    config.share_off_once = true;
    true
}

/// One of the app's own files, whole; None only when it is not there. Another program (a virus
/// scanner, a backup) may hold it for a moment, so it is asked again before that is an error.
pub(crate) fn read_own(path: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> {
    let mut tries = 0;
    loop {
        match std::fs::read(path) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if tries == 3 => return Err(e),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
        tries += 1;
    }
}

/// The settings at `path`, or defaults; an error only when they are there and cannot be opened.
pub(crate) fn load_config_at(path: &std::path::Path) -> std::io::Result<AppConfig> {
    let Some(bytes) = read_own(path)? else {
        tracing::info!("No settings at {} yet: using defaults", path.display());
        return Ok(AppConfig::default());
    };
    Ok(match serde_json::from_slice::<AppConfig>(&bytes) {
        Ok(mut config) => {
            if share_off_once(&mut config) {
                // Now: whoever does not touch a setting would lose the notice, and
                // whoever turned the switch on again would have it off once more
                if let Err(e) = save_config_at(path, &config) {
                    tracing::warn!("Failed to save config: {e}");
                }
            }
            config
        }
        Err(e) => defaults_beside(path, &e.to_string()),
    })
}

/// Defaults in place of settings that do not parse, which are kept aside.
fn defaults_beside(path: &std::path::Path, why: &str) -> AppConfig {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let aside = path.with_file_name(format!("settings.json.unreadable-{secs}"));
    let kept = std::fs::rename(path, &aside);
    tracing::warn!(
        "Failed to parse {}: {why}: using defaults (the file is kept as {}: {kept:?})",
        path.display(),
        aside.display()
    );
    if kept.is_ok() {
        *REPLACED.lock().unwrap_or_else(|e| e.into_inner()) = Some(aside.display().to_string());
    }
    AppConfig::default()
}

/// Replace `path` with `data` whole or not at all: write a `.tmp` beside it,
/// flush it to the disk, then rename it over. A crash or power cut part way
/// through a plain write leaves a truncated file — for the chat vault, one
/// AES-GCM refuses entirely, which loses the whole history.
pub fn write_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp_path = path.with_file_name(tmp_name);
    // Readable by this user only, made fresh (a stale one from a crash is
    // removed first): the rename gives the file the same mode.
    let _ = std::fs::remove_file(&tmp_path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp_path)?;
    file.write_all(data)?;
    file.sync_all()?;
    std::fs::rename(&tmp_path, path)
}

/// Save config to disk atomically.
pub fn save_config(config: &AppConfig) -> Result<(), String> {
    if let Some(why) = &*SHUT.lock().unwrap_or_else(|e| e.into_inner()) {
        return Err(why.clone());
    }
    let saved = save_config_at(&config_path(), config);
    *NOT_SAVED.lock().unwrap_or_else(|e| e.into_inner()) = saved.clone().err();
    saved
}

fn save_config_at(path: &std::path::Path, config: &AppConfig) -> Result<(), String> {
    if config.format > SETTINGS_FORMAT {
        return Err(
            "a newer VoIPC wrote them, and this one would damage them. Update VoIPC".into(),
        );
    }
    let json = serde_json::to_string_pretty(config)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;
    // Never write a file the next start cannot read: a float that is not
    // finite becomes `null`, which then fails the whole parse.
    serde_json::from_str::<AppConfig>(&json)
        .map_err(|e| format!("Refusing to save settings that would not load again: {e}"))?;
    write_atomic(path, json.as_bytes()).map_err(|e| crate::storage_trouble::why(&e, path))
}

/// Delete the config file (for reset).
pub fn delete_config() {
    let path = config_path();
    if std::fs::remove_file(&path).is_ok() {
        *SHUT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_settings_folder_of_the_users_own_there_is_none_to_use() {
        assert_eq!(
            own_dir(Some(PathBuf::from("/home/me/.config"))),
            Some(PathBuf::from("/home/me/.config/VoIPC"))
        );
        // It was a fixed name in the shared temp directory
        assert_eq!(own_dir(None), None);
    }

    /// W4R-3: the default threshold follows noise suppression (-50 dBFS with
    /// it on, 1.14's -40 with it off, where the level bar decides alone),
    /// but only while it sits at a default: a threshold the user set stays.
    #[test]
    fn the_default_voice_threshold_follows_noise_suppression() {
        let config = AppConfig::default();
        assert!(config.noise_suppression);
        assert_eq!(config.vad_threshold_db, VAD_THRESHOLD_NS_ON_DB);
        let off = vad_threshold_after_ns_switch(false, config.vad_threshold_db);
        assert_eq!(off, VAD_THRESHOLD_NS_OFF_DB);
        assert_eq!(
            vad_threshold_after_ns_switch(true, off),
            VAD_THRESHOLD_NS_ON_DB
        );
        for user in [-60.0, -45.0, -42.5, -30.0] {
            assert_eq!(vad_threshold_after_ns_switch(false, user), user);
            assert_eq!(vad_threshold_after_ns_switch(true, user), user);
        }
        // switching to the setting it already has moves nothing
        assert_eq!(vad_threshold_after_ns_switch(true, -50.0), -50.0);
        assert_eq!(vad_threshold_after_ns_switch(false, -40.0), -40.0);
    }

    /// A new install fills in its last server; whoever has the box off keeps it off.
    #[test]
    fn the_connection_is_remembered_until_told_not_to() {
        assert!(AppConfig::default().remember_connection);
        let kept: AppConfig = serde_json::from_str(r#"{"remember_connection":false}"#).unwrap();
        assert!(!kept.remember_connection);
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_tmp() {
        let dir = std::env::temp_dir().join(format!("voipc-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chat_history.bin");
        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second, longer").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second, longer");
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            ["chat_history.bin"],
            "the .tmp was renamed over, not left behind"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "readable by this user only"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A key a newer VoIPC added survives this one's save; a newer format is
    /// read but never saved over; a value that would not load again is not
    /// written (H4-12: one `inf` used to reset the whole file).
    #[test]
    fn settings_keep_what_they_do_not_know_and_never_write_what_will_not_load() {
        let mut config: AppConfig =
            serde_json::from_str(r#"{"volume": 0.5, "from_1_1": {"x": 1}}"#).unwrap();
        assert_eq!(config.format, SETTINGS_FORMAT, "a 0.12 file is format 1");
        let text = serde_json::to_string(&config).unwrap();
        assert!(text.contains("from_1_1"), "{text}");

        let newer: AppConfig = serde_json::from_str(r#"{"format": 2}"#).unwrap();
        assert!(save_config(&newer).unwrap_err().contains("newer VoIPC"));

        config.volume = f32::INFINITY;
        assert!(save_config(&config).unwrap_err().contains("would not load"));

        // Nor over a file that is there and could not be opened at the start
        *SHUT.lock().unwrap() = Some("could not be read".into());
        let refused = save_config(&AppConfig::default());
        *SHUT.lock().unwrap() = None;
        assert_eq!(refused.unwrap_err(), "could not be read");
    }

    /// D15: checking for updates is on unless the user switched it off, also
    /// for a settings file from before the switch existed.
    #[test]
    fn update_checks_are_on_until_switched_off() {
        let old: AppConfig = serde_json::from_str(r#"{"volume": 0.5}"#).unwrap();
        assert!(old.check_updates);
        let off: AppConfig = serde_json::from_str(r#"{"check_updates": false}"#).unwrap();
        assert!(!off.check_updates);
    }

    /// The appearance blob is the one field this side never reads, which is
    /// exactly why it is worth pinning: if it stopped round-tripping, nothing
    /// in Rust would notice and the user would just find their layout reset.
    #[test]
    fn ui_prefs_round_trip_verbatim() {
        let config = AppConfig {
            ui_prefs: serde_json::json!({
                "layout": "modern",
                "palette_overrides": { "--accent": "#ff0000" },
                // A key a newer build wrote and this one knows nothing about. It
                // has to survive, or running two versions against one config file
                // loses a setting on every save.
                "something_from_the_future": [1, 2, 3],
            }),
            ..AppConfig::default()
        };

        let text = serde_json::to_string_pretty(&config).expect("serialize");
        let back: AppConfig = serde_json::from_str(&text).expect("deserialize");

        assert_eq!(back.ui_prefs, config.ui_prefs);
        // Readable, not one long escaped line — the reason the field is a
        // `Value` rather than a `String`.
        assert!(text.contains("\"--accent\": \"#ff0000\""), "{text}");
    }

    /// A config written before this field existed must still load.
    #[test]
    fn a_config_without_ui_prefs_still_loads() {
        let older = r#"{ "volume": 0.5, "ptt_key": "KeyV" }"#;
        let config: AppConfig = serde_json::from_str(older).expect("deserialize");
        assert_eq!(config.ui_prefs, serde_json::Value::Null);
        assert_eq!(config.ptt_key, "KeyV");
    }

    /// Every config written before several servers could be open lacks the
    /// list. It must load as "none open" — the front end then counts the last
    /// server as the one — and never as a parse error, which would reset
    /// every other setting to its default.
    #[test]
    fn open_servers_default_to_none_and_round_trip() {
        let older = r#"{ "last_host": "voice.example", "last_port": 9987 }"#;
        let config: AppConfig = serde_json::from_str(older).expect("deserialize");
        assert!(config.open_servers.is_empty());
        assert_eq!(config.last_host.as_deref(), Some("voice.example"));

        let config = AppConfig {
            open_servers: vec![
                SavedServer {
                    name: "one".into(),
                    host: "a.example".into(),
                    port: 9987,
                    username: "luki".into(),
                    accept_self_signed: false,
                    account: false,
                },
                SavedServer {
                    name: "two".into(),
                    host: "b.example".into(),
                    port: 9988,
                    username: "luki".into(),
                    accept_self_signed: true,
                    account: true,
                },
            ],
            ..AppConfig::default()
        };
        let text = serde_json::to_string(&config).expect("serialize");
        let back: AppConfig = serde_json::from_str(&text).expect("deserialize");
        let hosts: Vec<_> = back
            .open_servers
            .iter()
            .map(|s| (s.host.as_str(), s.port))
            .collect();
        assert_eq!(
            hosts,
            [("a.example", 9987), ("b.example", 9988)],
            "order is the opening order"
        );
        assert!(back.open_servers[1].accept_self_signed);
    }

    /// Right Ctrl for new installs only (owner, 1.18): a settings file that is already there
    /// keeps its key, also one that never named it.
    #[test]
    fn only_a_new_install_gets_the_new_talk_key() {
        let dir = std::env::temp_dir().join(format!("voipc-share-{}-key", std::process::id()));
        let config = load_config_at(&dir.join("settings.json")).unwrap();
        assert_eq!(config.ptt_key, "ControlRight", "no settings file yet");
        for (name, text, key) in [
            ("key-space", r#"{ "ptt_key": "Space" }"#, "Space"),
            ("key-own", r#"{ "ptt_key": "KeyV" }"#, "KeyV"),
            ("key-none", r#"{ "volume": 0.5 }"#, "Space"),
        ] {
            let path = start_with(name, text);
            let config = load_config_at(&path).unwrap();
            assert_eq!(config.ptt_key, key, "{name}");
            // And it is written out with the next save, whatever changed
            save_config_at(&path, &config).unwrap();
            assert_eq!(load_config_at(&path).unwrap().ptt_key, key, "{name}, saved");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
        assert!(crate::global_keys::parse_ptt_binding(DEFAULT_PTT_KEY).is_some());
    }

    /// A settings file of its own, read as a start would.
    fn start_with(name: &str, contents: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("voipc-share-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn a_fresh_install_starts_off_and_owes_no_notice() {
        let config = AppConfig::default();
        assert!(!config.share_channel_history);
        assert!(config.share_off_once && !config.share_off_notice);
        let dir = std::env::temp_dir().join(format!("voipc-share-{}-none", std::process::id()));
        let config = load_config_at(&dir.join("settings.json")).unwrap();
        assert!(!config.share_channel_history && !config.share_off_notice);
        assert!(!dir.join("settings.json").exists(), "nothing to keep yet");
    }

    #[test]
    fn a_saved_true_goes_off_once_with_one_notice() {
        let path = start_with("true", r#"{ "share_channel_history": true }"#);
        let config = load_config_at(&path).unwrap();
        assert!(!config.share_channel_history && config.share_off_notice);
        // Kept: the next start owes nothing new, and the notice waits until it is shown
        let again = load_config_at(&path).unwrap();
        assert!(!again.share_channel_history && again.share_off_notice && again.share_off_once);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_saved_false_stays_off_with_no_notice() {
        let path = start_with("false", r#"{ "share_channel_history": false }"#);
        let config = load_config_at(&path).unwrap();
        assert!(!config.share_channel_history && !config.share_off_notice);
        assert!(config.share_off_once);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// The one that would make it a nuisance.
    #[test]
    fn turned_on_after_the_reset_stays_on() {
        let path = start_with("on", r#"{ "share_channel_history": true }"#);
        let mut config = load_config_at(&path).unwrap();
        config.share_channel_history = true;
        config.share_off_notice = false;
        save_config_at(&path, &config).unwrap();
        let again = load_config_at(&path).unwrap();
        assert!(again.share_channel_history && !again.share_off_notice);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// FV-9: the page can say where the old file went, and why nothing is saved.
    #[test]
    fn a_file_that_cannot_be_read_is_kept_and_what_is_not_saved_says_why() {
        let path = start_with("bad", "{ no json");
        assert!(load_config_at(&path).unwrap().saved_servers.is_empty());
        let kept = trouble().1.unwrap();
        assert!(kept.contains("settings.json.unreadable-"), "{kept}");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "{ no json");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();

        let e = save_config_at(&path, &AppConfig::default()).unwrap_err();
        assert!(e.starts_with("that folder is not there ("), "{e}");
    }

    #[test]
    fn settings_that_are_there_and_do_not_open_stay_where_they_are() {
        // Text that is no UTF-8 does not parse: aside, as ever
        let path = start_with("latin", "");
        let dir = path.parent().unwrap().to_owned();
        let aside = || {
            let mut all = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
            all.find(|p| p.to_string_lossy().contains("unreadable-"))
                .expect("kept aside")
        };
        std::fs::write(&path, b"{ \"username\": \"J\xf6rg\" }").unwrap();
        load_config_at(&path).unwrap();
        assert!(std::fs::read(aside()).unwrap().contains(&0xf6));
        std::fs::remove_file(aside()).unwrap();

        // What cannot be read at all: a folder, on every system
        std::fs::create_dir(&path).unwrap();
        assert!(load_config_at(&path).is_err());
        let left = std::fs::read_dir(&dir).unwrap().count();
        assert!(path.is_dir() && left == 1, "nothing moved, nothing written");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_from_a_newer_format_is_read_off_and_not_written_over() {
        let text = r#"{ "share_channel_history": true, "format": 999 }"#;
        let path = start_with("newer", text);
        assert!(!load_config_at(&path).unwrap().share_channel_history);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
