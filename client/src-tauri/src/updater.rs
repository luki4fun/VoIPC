//! The desktop auto-updater (1.0, D15, H4 design input B3).
//!
//! Driven from here only: the page gets no `updater:*` permission, so a script
//! in it can neither point the updater elsewhere nor hand it a package. It can
//! only ask these commands to look at the one feed built in, or to install
//! what that feed offered.
//!
//! Only the NSIS (Windows) and AppImage (Linux) builds update themselves. A
//! .deb belongs to its package manager, a bare build to whoever built it and
//! Android to its store; they keep the download page.
//!
//! What it trusts: a signature from the key built into the app
//! (`tauri.conf.json` → `plugins.updater.pubkey`), bound to the version the
//! feed announces (`requireSignedVersion`, so a tampered feed cannot pair a
//! new version number with an older signed build), and only a newer version
//! (the plugin's default comparator; never overridden). The stable feed is
//! GitHub's `latest` release, so the owner's manual publish is also the gate
//! for updates.
//!
//! Never mid-call: installing restarts the app, so it is refused while this
//! app is in voice anywhere.

#[cfg(not(target_os = "android"))]
use std::sync::PoisonError;

use serde::Serialize;

/// Release candidates read a fixed release, which the publish job keeps
/// pointing at the newer of the newest rc and the newest final, so rc testers
/// move on to the final release.
#[cfg(not(target_os = "android"))]
const RC_FEED: &str = "https://github.com/luki4fun/voipc/releases/download/updater-rc/latest.json";
/// GitHub's newest published release that is not a pre-release.
#[cfg(not(target_os = "android"))]
const STABLE_FEED: &str = "https://github.com/luki4fun/voipc/releases/latest/download/latest.json";

/// The feed for a build of `version`: a pre-release (`1.0.0-rc.1`) follows
/// the release candidates.
#[cfg(not(target_os = "android"))]
fn feed(version: &str) -> &'static str {
    if version.contains('-') {
        RC_FEED
    } else {
        STABLE_FEED
    }
}

/// Whether an update to `found` is for a build of `ours`: a release candidate only for one
/// itself. Published as a full release by mistake, one stands in the stable feed.
#[cfg(not(target_os = "android"))]
fn for_us(found: &str, ours: &str) -> bool {
    !found.contains('-') || ours.contains('-')
}

/// What the page is told about an update.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
    /// The protocol the update speaks, when the feed says (`"protocol": N`):
    /// whether it would let us onto a server that refused us.
    pub protocol: Option<u32>,
    /// The oldest relay protocol it still talks to (`"oldest_protocol"`,
    /// since 1.6); none from an older feed, whose release talks only to its own.
    pub oldest_protocol: Option<u32>,
    /// The protocol this app speaks: an update on another one locks it out
    /// of every server not yet updated, so the page warns instead of
    /// offering it plainly (`update-rules.ts` `updateOffer`).
    pub our_protocol: u32,
}

/// One of the feed's extra protocol fields (`protocol`, `oldest_protocol`),
/// if it carries a sane one.
#[cfg(any(not(target_os = "android"), test))]
fn protocol_of(raw: &serde_json::Value, key: &str) -> Option<u32> {
    raw.get(key)?.as_u64().and_then(|p| u32::try_from(p).ok())
}

/// How long a download may bring nothing before it counts as failed. From its last bytes, so a
/// slow line has all the time it needs.
#[cfg(not(target_os = "android"))]
const STALLED: std::time::Duration = std::time::Duration::from_secs(60);

/// The updater's client, given up when GitHub does not answer or a download stands still for
/// `stalled`: it had no limit, and "Updating" could stand there until the app was restarted.
#[cfg(not(target_os = "android"))]
fn with_limits(
    client: reqwest::ClientBuilder,
    stalled: std::time::Duration,
) -> reqwest::ClientBuilder {
    client
        .connect_timeout(std::time::Duration::from_secs(20))
        .read_timeout(stalled)
}

#[cfg(not(target_os = "android"))]
mod desktop {
    use super::*;
    use crate::app_state::AppState;
    use std::time::{Duration, Instant};
    use tauri::{AppHandle, Emitter, Manager};
    use tauri_plugin_updater::{Update, UpdaterExt};

    /// How often a running app looks again.
    const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
    /// How often the page hears how far a download is.
    const SAY_EVERY: Duration = Duration::from_millis(250);
    /// The first look waits for the app to settle.
    const FIRST_CHECK_AFTER: Duration = Duration::from_secs(20);

    /// The update the last check found, waiting to be installed.
    #[derive(Default)]
    pub struct Updates {
        pending: std::sync::Mutex<Option<Update>>,
        /// One check or install at a time.
        busy: tokio::sync::Mutex<()>,
    }

    impl Updates {
        pub fn pending(&self) -> Option<Update> {
            self.pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
        fn set(&self, update: Option<Update>) {
            *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = update;
        }
    }

    pub fn info_of(update: &Update) -> UpdateInfo {
        UpdateInfo {
            version: update.version.clone(),
            notes: update.body.clone(),
            protocol: protocol_of(&update.raw_json, "protocol"),
            oldest_protocol: protocol_of(&update.raw_json, "oldest_protocol"),
            our_protocol: voipc_protocol::codec::PROTOCOL_VERSION,
        }
    }

    /// Whether this build replaces itself: an NSIS install, or an AppImage in
    /// a directory this user may write to (otherwise the download page).
    pub fn supported() -> bool {
        use tauri::utils::{config::BundleType, platform::bundle_type};
        match bundle_type() {
            Some(BundleType::Nsis) => true,
            Some(BundleType::AppImage) => appimage_dir_writable(),
            _ => false,
        }
    }

    fn appimage_dir_writable() -> bool {
        let Some(dir) = std::env::var_os("APPIMAGE")
            .map(std::path::PathBuf::from)
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        else {
            return false;
        };
        let probe = dir.join(format!(".voipc-update-{}", std::process::id()));
        let writable = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .is_ok();
        let _ = std::fs::remove_file(&probe);
        writable
    }

    /// Look at the feed now, if this build updates itself and the user has
    /// not switched checking off. Tells the page when there is something new.
    pub async fn check(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
        if !supported() || !app.state::<AppState>().config().check_updates {
            return Ok(None);
        }
        let updates = app.state::<Updates>();
        let _one = updates.busy.lock().await;
        let found = async {
            let url = feed(env!("CARGO_PKG_VERSION"))
                .parse()
                .map_err(|e| format!("{e}"))?;
            app.updater_builder()
                .endpoints(vec![url])
                .map_err(|e| e.to_string())?
                .timeout(Duration::from_secs(30))
                // The update it finds downloads with it, without the 30 s above
                .configure_client(|client| with_limits(client, STALLED))
                .build()
                .map_err(|e| e.to_string())?
                .check()
                .await
                .map_err(|e| e.to_string())
        }
        .await;
        match found {
            Ok(Some(update)) if for_us(&update.version, env!("CARGO_PKG_VERSION")) => {
                let info = info_of(&update);
                tracing::info!("VoIPC {} is available", info.version);
                updates.set(Some(update));
                let _ = app.emit("update-available", &info);
                Ok(Some(info))
            }
            Ok(_) => {
                updates.set(None);
                Ok(None)
            }
            // Offline, GitHub down, no feed yet. Only who pressed the button hears of it
            Err(e) => {
                tracing::warn!("update check failed: {e}");
                Err("Could not reach GitHub to look for an update.".into())
            }
        }
    }

    /// Check a little after start, then once a day.
    pub fn start(app: AppHandle) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(FIRST_CHECK_AFTER).await;
            loop {
                let _ = check(&app).await;
                tokio::time::sleep(CHECK_EVERY).await;
            }
        });
    }

    pub async fn install(app: &AppHandle) -> Result<(), String> {
        let state = app.state::<AppState>();
        if state.voice_id().is_some() {
            return Err("Leave the call first: installing the update restarts VoIPC.".into());
        }
        let updates = app.state::<Updates>();
        let _one = updates.busy.lock().await;
        let update = updates.pending().ok_or("There is no update to install.")?;
        tracing::info!("downloading VoIPC {}", update.version);
        let (mut done, mut said) = (0, Instant::now());
        let progress = |chunk: usize, total: Option<u64>| {
            done += chunk as u64;
            if said.elapsed() >= SAY_EVERY {
                said = Instant::now();
                let _ = app.emit(
                    "update-progress",
                    serde_json::json!({ "done": done, "total": total }),
                );
            }
        };
        // `download` verifies the signature before it returns the bytes
        let bytes = update
            .download(progress, || {})
            .await
            .map_err(|e| format!("The update could not be downloaded: {e}"))?;
        // A call may have started while it downloaded
        if state.voice_id().is_some() {
            return Err("Leave the call first: installing the update restarts VoIPC.".into());
        }
        if let Err(e) = crate::chat_history::flush_chat_to_disk(&state).await {
            tracing::error!("the chat history was not written before the update: {e}");
        }
        // The quickest restart there is: every server hears the goodbye first, or the
        // restarted app's sign-in meets its own old session (L-5). Before `install`, which on
        // Windows starts the installer and exits by itself.
        let closed = crate::network::quit_all(&state, app).await;
        // Linux: replaces the AppImage
        if let Err(e) = update.install(&bytes) {
            let e = format!("The update could not be installed: {e}");
            // Still here: the servers it said goodbye to are lost ones, signed in to again
            crate::network::quit_undone(app, &closed, "The update could not be installed");
            return Err(e);
        }
        app.restart();
    }
}

#[cfg(not(target_os = "android"))]
pub use desktop::{start, Updates};

/// Whether this build installs its own updates (else: the download page).
#[tauri::command]
pub fn updates_supported() -> bool {
    #[cfg(not(target_os = "android"))]
    return desktop::supported();
    #[cfg(target_os = "android")]
    false
}

/// What the last check found, for a page that loaded after it.
#[tauri::command]
pub fn pending_update(app: tauri::AppHandle) -> Option<UpdateInfo> {
    #[cfg(not(target_os = "android"))]
    {
        use tauri::Manager;
        app.state::<Updates>()
            .pending()
            .as_ref()
            .map(desktop::info_of)
    }
    #[cfg(target_os = "android")]
    {
        let _ = app;
        None
    }
}

/// Look now: a server refused us for an older protocol, or the user asked.
#[tauri::command]
pub async fn check_for_update(app: tauri::AppHandle) -> Result<Option<UpdateInfo>, String> {
    #[cfg(not(target_os = "android"))]
    return desktop::check(&app).await;
    #[cfg(target_os = "android")]
    {
        let _ = app;
        Ok(None)
    }
}

/// Where a build that does not install updates itself gets them (`connect.ts` shows the same).
const DOWNLOAD_PAGE: &str = "https://github.com/luki4fun/voipc/releases/latest";

/// Opens [`DOWNLOAD_PAGE`] in the browser, and no other page.
#[tauri::command]
pub async fn open_download_page(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(DOWNLOAD_PAGE, None::<&str>)
        .map_err(|e| format!("Could not open the browser: {e}"))
}

/// Download, verify and install the update the last check found, then
/// restart. Refused while in voice.
#[tauri::command]
pub async fn install_update(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    return desktop::install(&app).await;
    #[cfg(target_os = "android")]
    {
        let _ = app;
        Err("This build is updated through its store or package manager.".into())
    }
}

/// The bundle's THIRD-PARTY-NOTICES.txt (tools/tasks/notices.mjs writes it
/// beside index.html), for About (R4-09); None in a build without one. Read
/// here because the page's CSP lets it fetch nothing of its own.
#[tauri::command]
pub fn third_party_notices(app: tauri::AppHandle) -> Option<String> {
    let asset = app.asset_resolver().get("THIRD-PARTY-NOTICES.txt".into())?;
    notices_text(&asset.mime_type, asset.bytes)
}

/// The notices as text. A missing asset comes back as index.html (the
/// resolver's fallback), which is no notices file.
fn notices_text(mime: &str, bytes: Vec<u8>) -> Option<String> {
    if mime.contains("html") {
        return None;
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.trim().is_empty())
}

/// The "Check for updates" setting (default on). Switching it on looks at once.
#[tauri::command]
pub async fn set_check_updates(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    use tauri::Manager;
    {
        let state = app.state::<crate::app_state::AppState>();
        let mut config = state.config();
        config.check_updates = enabled;
        crate::config::save_config(&config)?;
    }
    #[cfg(not(target_os = "android"))]
    if enabled {
        let _ = desktop::check(&app).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_shows_the_address_the_button_opens() {
        let shown = include_str!("../../src/lib/connect.ts");
        assert!(shown.contains(&format!("DOWNLOAD_PAGE = \"{DOWNLOAD_PAGE}\"")));
    }

    /// L-5 (review): an update's restart says goodbye to every server first, before
    /// `install` (on Windows it exits by itself), and one that could not install brings the
    /// servers back. The restart was the quickest restart there is, and its first sign-in met
    /// the old session.
    #[test]
    fn an_update_says_goodbye_to_the_servers_before_it_installs() {
        let src = include_str!("updater.rs");
        let at = src.find("pub async fn install(").expect("install");
        let body = &src[at..];
        let body = &body[..body.find("\n    }\n").expect("its end")];
        let pos = |s: &str| {
            body.find(s)
                .unwrap_or_else(|| panic!("install does not {s}"))
        };
        let bye = pos("crate::network::quit_all(");
        let install = pos("if let Err(e) = update.install(&bytes) {");
        let undone = pos("crate::network::quit_undone(");
        let failed = pos("return Err(e);");
        let restart = pos("app.restart()");
        assert!(
            bye < install,
            "the update installs before the servers hear it"
        );
        assert!(
            install < undone && undone < failed && failed < restart,
            "the servers come back only after a failed install"
        );
    }

    /// CONN-10 (rc.8): a server or a proxy that keeps the connection and sends nothing more held
    /// "Updating" until the app was restarted. A slow download is not a stalled one.
    #[cfg(not(target_os = "android"))]
    #[tokio::test]
    async fn a_download_that_stands_still_fails_and_a_slow_one_does_not() {
        use std::time::Duration;
        use tokio::io::AsyncWriteExt as _;
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // Each answer: ten bytes, one every 50 ms; the first stops after five of them
        tokio::spawn(async move {
            for sent in [5, 10] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let head = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n";
                socket.write_all(head).await.unwrap();
                for _ in 0..sent {
                    socket.write_all(b"x").await.unwrap();
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    drop(socket);
                });
            }
        });
        let client = with_limits(
            reqwest::Client::builder().no_proxy(),
            Duration::from_millis(300),
        )
        .build()
        .unwrap();
        let get = || async {
            let answer = client.get(format!("http://{address}")).send().await?;
            answer.bytes().await
        };
        let stalled = tokio::time::timeout(Duration::from_secs(5), get())
            .await
            .expect("a download that stands still goes on for ever");
        assert!(stalled.unwrap_err().is_timeout());
        assert_eq!(get().await.unwrap().len(), 10);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_release_candidate_follows_the_rc_feed() {
        assert_eq!(feed("1.0.0-rc.1"), RC_FEED);
        assert_eq!(feed("1.0.0"), STABLE_FEED);
        assert_eq!(feed("1.2.3"), STABLE_FEED);
        // Published without the pre-release box, one stands in the stable feed
        assert!(!for_us("1.3.0-rc.1", "1.2.3") && for_us("1.3.0", "1.2.3"));
        assert!(for_us("1.3.0-rc.2", "1.3.0-rc.1") && for_us("1.3.0", "1.3.0-rc.1"));
    }

    /// R4-09: About shows the notices file, never the page that stands in
    /// for a missing one.
    #[test]
    fn a_missing_notices_file_is_not_the_page() {
        assert_eq!(
            notices_text("text/plain", b"MIT: foo".to_vec()).as_deref(),
            Some("MIT: foo")
        );
        assert_eq!(notices_text("text/html", b"<!doctype html>".to_vec()), None);
        assert_eq!(notices_text("text/plain", b" \n".to_vec()), None);
        assert_eq!(notices_text("text/plain", vec![0xff, 0xfe]), None);
    }

    #[test]
    fn the_feed_may_say_which_protocol_an_update_speaks() {
        let p = |v: serde_json::Value| protocol_of(&v, "protocol");
        assert_eq!(
            p(serde_json::json!({"version": "1.0.0", "protocol": 12})),
            Some(12)
        );
        assert_eq!(p(serde_json::json!({"version": "1.0.0"})), None);
        assert_eq!(p(serde_json::json!({"protocol": "12"})), None);
        assert_eq!(p(serde_json::json!({"protocol": -1})), None);
        assert_eq!(p(serde_json::json!({"protocol": 1u64 << 40})), None);
        let feed = serde_json::json!({"protocol": 16, "oldest_protocol": 13});
        assert_eq!(protocol_of(&feed, "oldest_protocol"), Some(13));
    }

    /// The key every update must be signed with, and the version binding, are
    /// in the shipped config: losing either quietly would let a tampered feed
    /// through (or every update fail).
    #[test]
    fn updates_must_be_signed_by_our_key_for_the_version_they_claim() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &conf["plugins"]["updater"];
        assert_eq!(
            updater["requireSignedVersion"], true,
            "requireSignedVersion must stay on"
        );
        assert!(
            updater.get("allowDowngrades").is_none_or(|v| v == false),
            "downgrades must stay off"
        );
        assert!(
            updater.get("endpoints").is_none(),
            "the feed is chosen in updater.rs, not in the config"
        );
        use base64::Engine;
        let key = base64::engine::general_purpose::STANDARD
            .decode(updater["pubkey"].as_str().unwrap())
            .unwrap();
        let key = String::from_utf8(key).unwrap();
        assert!(
            key.contains("minisign public key: 5F2A2C7C66012298"),
            "{key}"
        );
        // What the plugin does with it at start: a config it cannot read
        // would stop the app from starting at all
        #[cfg(not(target_os = "android"))]
        {
            let parsed: tauri_plugin_updater::Config =
                serde_json::from_value(updater.clone()).unwrap();
            assert!(parsed.require_signed_version && !parsed.allow_downgrades);
        }
    }
}
