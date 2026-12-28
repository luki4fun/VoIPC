//! What the page asks of our own screen share: the sources to pick from, starting, switching and
//! stopping it, its capture and preview, its codec and sound, and the figures the stats show.

use crate::app_state::{voice, voice_mut, AppState};
use crate::network;
use crate::screenshare;
use std::sync::atomic::Ordering;
#[cfg(not(target_os = "android"))]
use std::sync::PoisonError;
use tauri::State;
use voipc_protocol::messages::ClientMessage;
#[cfg(not(target_os = "android"))]
use voipc_share::ladder::{self, Content, Plan};

/// Our share as it ends on this connection, whoever ended it: the capture stops on its flag by
/// itself, and its task and session come back for a caller that waits for the one before it lets
/// go of the other. Dropped at once elsewhere, so the system's "sharing your screen" indicator
/// does not outlive the call. What we watch goes on. None when we do not share.
pub(crate) fn end_share(
    connection: &mut crate::app_state::ActiveConnection,
) -> Option<(
    Option<tokio::task::JoinHandle<()>>,
    Option<screenshare::CaptureSession>,
)> {
    connection.screen.active.store(false, Ordering::Relaxed);
    if !std::mem::replace(&mut connection.is_screen_sharing, false) {
        return None;
    }
    connection.screen.viewers.store(0, Ordering::Relaxed);
    Some((
        connection.screen_capture_task.take(),
        connection.capture_session.take(),
    ))
}

async fn wait_for_capture(capture: Option<tokio::task::JoinHandle<()>>) {
    if let Some(task) = capture {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), task).await;
    }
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

/// The words for a share whose room went while its source was being picked.
#[cfg_attr(target_os = "android", allow(dead_code))]
const ROOM_CHANGED: &str =
    "You changed rooms while choosing what to share. Start the share again to share it here.";

/// Whether a share asked for in `asked` (the call's server, its room) may start in `now`: only
/// where it was asked for. Picking a source takes as long as the person likes, and a move
/// meanwhile (their own, a moderator's) put the picture before people they did not pick.
#[cfg_attr(target_os = "android", allow(dead_code))]
fn still_there(asked: &(Option<String>, u32), now: &(Option<String>, u32)) -> Result<(), String> {
    if now.1 == 0 {
        Err("Join a voice channel first".into())
    } else if asked != now {
        Err(ROOM_CHANGED.into())
    } else {
        Ok(())
    }
}

/// Start sharing the screen — opens the capture session for the selected source.
/// The actual capture task starts lazily when
/// the frontend receives `viewer-count-changed` with count > 0.
/// `sound`: whether this computer's sound goes with it (`SHARE_SOUND_DEFAULT` when not said).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn start_screen_share(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    source_type: String,
    source_id: String,
    resolution: u16,
    _fps: u32,
    again: Option<bool>,
    sound: Option<bool>,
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
            sound,
        );
        return Err("Screen sharing is not available on Android".into());
    }

    #[cfg(not(target_os = "android"))]
    {
        // Open the screen capture session for the selected source.
        // This must happen BEFORE acquiring the connection lock because it may await
        // user interaction (e.g. portal dialog on Linux).
        // (fps is stored in the frontend and passed to start_screen_capture later)
        let asked = {
            let conns = state.connections.read().await;
            let room = &voice(&state, &conns)?.current_channel_id;
            (state.voice_id(), room.load(Ordering::Relaxed))
        };
        still_there(&asked, &asked)?;
        let session = capture_session(&window, &state, &source_type, &source_id, again).await?;

        let mut conns = state.connections.write().await;
        let connection = voice_mut(&state, &mut conns)?;

        let room = connection.current_channel_id.load(Ordering::Relaxed);
        still_there(&asked, &(state.voice_id(), room))?;

        if connection.is_screen_sharing {
            return Err("Already screen sharing".into());
        }

        connection.capture_session = Some(session);

        // Fixed for the life of this share: viewers are told this codec when
        // they start watching, and a source switch keeps encoding in it.
        let codec = crate::app_state::share_codec_from_str(&state.config().screen_share_codec);
        connection.screen_share_codec = codec;
        // A new share starts unwatched; the server counts its viewers afresh
        connection.screen.viewers.store(0, Ordering::Relaxed);
        connection.screen.audio_enabled.store(
            sound.unwrap_or(screenshare::SHARE_SOUND_DEFAULT),
            Ordering::Relaxed,
        );

        network::send_tcp_message(
            &connection.tcp_tx,
            &ClientMessage::StartScreenShare {
                source: "portal".into(),
                resolution,
                codec,
                // Our sound and picture are stamped at capture on one clock, the capture
                // task's start (row 5.6: screenshare::first_sample_at, voipc-share's
                // CapturedFrame::at)
                same_clock: true,
            },
        )
        .await?;

        connection.is_screen_sharing = true;
        Ok(())
    }
}

/// Stop screen sharing: the capture, the portal session, and the relay is told, unless it ended
/// the share itself (`tell` false).
#[tauri::command]
pub async fn stop_screen_share(
    state: State<'_, AppState>,
    tell: Option<bool>,
) -> Result<(), String> {
    let _gate = state.share_gate.lock().await;
    let ended = {
        let mut conns = state.connections.write().await;
        let connection = voice_mut(&state, &mut conns)?;
        let ended = end_share(connection);
        if ended.is_some() && tell.unwrap_or(true) {
            network::send_tcp_message(&connection.tcp_tx, &ClientMessage::StopScreenShare).await?;
        }
        ended
    };
    if let Some((task, session)) = ended {
        wait_for_capture(task).await;
        // Close the capture session (stops screen capture) once nothing reads it
        drop(session);
    }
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

/// Toggle screen share audio on/off. Returns the new enabled state.
#[tauri::command]
pub async fn toggle_screen_audio(state: State<'_, AppState>) -> Result<bool, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let now_enabled = !connection.screen.audio_enabled.load(Ordering::Relaxed);
    if now_enabled && screenshare::share_sound_gone() {
        return Err(
            "This share's sound stopped. Stop the share and start it again to send sound.".into(),
        );
    }
    connection
        .screen
        .audio_enabled
        .store(now_enabled, Ordering::Relaxed);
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
    let send = connection.screen.audio_send_count.load(Ordering::Relaxed);
    let recv = connection.screen.audio_recv_count.load(Ordering::Relaxed);
    Ok((send, recv))
}

/// What a share's stats show (row 6.1), all counted on this device: our own share as it goes
/// out, and the share we watch as it came and as its sound played. What the page drew of it, it
/// counts itself (`share-view-stats.ts`): every host draws in its page.
#[derive(serde::Serialize, Debug, Default, PartialEq, Eq)]
pub struct ShareStats {
    /// Our share: frames that went out whole, and their bytes.
    pub frames_sent: u32,
    pub bytes_sent: u64,
    /// The ladder level, size and frame rate our last frame went out at; none before one did.
    pub level: Option<u8>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// What it is encoded with: the codec (l4f-video does not say which of its encoders opened).
    pub codec: Option<String>,
    /// The share we watch: frames that came whole, frames lost before one did, their bytes, and
    /// the last picture's size, `(width << 16) | height` (0: none yet).
    pub frames_recv: u32,
    pub frames_dropped: u32,
    pub bytes_recv: u64,
    pub resolution: u32,
    /// Its sound: frames played, of those lost on the way, of those concealed.
    pub sound_frames: u32,
    pub sound_lost: u32,
    pub sound_concealed: u32,
}

impl ShareStats {
    pub(crate) fn of(s: &crate::app_state::ShareHandles) -> Self {
        let out = s.video_going_out.get();
        let sound = &s.share_sound;
        Self {
            frames_sent: s.video_frames_sent.load(Ordering::Relaxed),
            bytes_sent: s.video_bytes_sent.load(Ordering::Relaxed),
            level: out.map(|o| o.level),
            width: out.map_or(0, |o| o.width.into()),
            height: out.map_or(0, |o| o.height.into()),
            fps: out.map_or(0, |o| o.fps.into()),
            codec: None,
            frames_recv: s.video_frames_received.load(Ordering::Relaxed),
            frames_dropped: s.video_frames_dropped.load(Ordering::Relaxed),
            bytes_recv: s.video_bytes_received.load(Ordering::Relaxed),
            resolution: s.video_resolution.load(Ordering::Relaxed),
            sound_frames: sound.frames.load(Ordering::Relaxed),
            sound_lost: sound.network_lost.load(Ordering::Relaxed),
            sound_concealed: sound.concealed.load(Ordering::Relaxed),
        }
    }
}

/// The share's stats ([`ShareStats`]), polled by the page while a share is sent or watched.
#[tauri::command]
pub async fn get_screen_share_stats(state: State<'_, AppState>) -> Result<ShareStats, String> {
    let conns = state.connections.read().await;
    let c = voice(&state, &conns)?;
    Ok(ShareStats {
        codec: c
            .is_screen_sharing
            .then(|| format!("{:?}", c.screen_share_codec)),
        ..ShareStats::of(&c.screen)
    })
}

/// Drop the previous share's viewer loss reports so they cannot vote the new
/// one down. The viewer count is not in the tally: it stays what the server
/// last said (`share_viewers`), which a source switch does not change.
#[cfg(not(target_os = "android"))]
fn clear_loss_tally(connection: &crate::app_state::ActiveConnection) {
    let mut tally = connection
        .screen
        .loss_tally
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
    content: Option<String>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, resolution, fps, content);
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

        // What the share shows, the sharer's choice in the dialog: text when it said none
        let content = Content::from_name(content.as_deref().unwrap_or("text"));
        spawn_share_capture(connection, app, resolution, fps, content)
    }
}

/// Start capturing for this connection's share session at the given size.
#[cfg(not(target_os = "android"))]
fn spawn_share_capture(
    connection: &mut crate::app_state::ActiveConnection,
    app: tauri::AppHandle,
    resolution: u16,
    fps: u32,
    content: Content,
) -> Result<(), String> {
    // Its video starts one level lower over the TCP fallback (row 4.4)
    let plan = Plan {
        content,
        start: ladder::start_level(connection.conn.is_tunnel()),
    };
    let session = connection
        .capture_session
        .as_ref()
        .ok_or("No capture session — call start_screen_share first")?;

    let res = l4f_video::Resolution::from_height(resolution)
        .ok_or_else(|| format!("Unsupported resolution: {}", resolution))?;
    // Guard against fps=0 (division by zero in pacing/keyframe interval).
    let fps = fps.clamp(1, 60);

    connection.screen.active.store(true, Ordering::Relaxed);

    // Reset sender stats for this new capture session
    connection
        .screen
        .video_frames_sent
        .store(0, Ordering::Relaxed);
    connection
        .screen
        .video_bytes_sent
        .store(0, Ordering::Relaxed);
    connection.screen.video_going_out.clear();
    // A loss report from a previous share must not bump the new one
    connection.screen.loss_ms.store(0, Ordering::Relaxed);
    clear_loss_tally(connection);

    let task = screenshare::spawn_capture_task(
        session,
        res.width(),
        res.height(),
        fps,
        res.bitrate_kbps_at(fps),
        connection.screen_share_codec,
        connection.session_id,
        connection.screen.clone(),
        connection.video_tx.clone(),
        connection.screen_audio_tx.clone(),
        connection.current_media_key.clone(),
        connection.current_channel_id.clone(),
        app,
        plan,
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
        connection.screen.active.store(false, Ordering::Relaxed);
        connection.screen_capture_task.take()
    };
    wait_for_capture(task).await;
    Ok(())
}

/// Switch the screen share source without stopping/restarting the share.
/// Stops the current capture, replaces the session, and restarts capture
/// if viewers are present. The server is not notified — the stream continues, with its sound
/// on or off as `sound` says (as it was when it says nothing).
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
    content: Option<String>,
    sound: Option<bool>,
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
            content,
            sound,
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
            connection.screen.active.store(false, Ordering::Relaxed);
            if let Some(on) = sound {
                connection.screen.audio_enabled.store(on, Ordering::Relaxed);
            }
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
                let content = Content::from_name(content.as_deref().unwrap_or("text"));
                spawn_share_capture(connection, app, resolution, fps, content)?;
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

/// Whether the sharer's own preview is on screen, and how wide the page shows it (device
/// pixels; none: not said); the capture task renders to it only then, and no wider
/// (`screenshare-preview` events).
#[tauri::command]
pub async fn set_share_preview(
    state: State<'_, AppState>,
    on: bool,
    width: Option<u32>,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    connection.screen.preview.store(on, Ordering::Relaxed);
    connection
        .screen
        .preview_width
        .store(width.unwrap_or(0), Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_starts_only_in_the_room_it_was_asked_for_in() {
        let at = |server: &str, room: u32| (Some(server.to_string()), room);
        let asked = at("a.example:9987", 3);
        assert_eq!(still_there(&asked, &asked), Ok(()));
        let refused = |now| still_there(&asked, &now).unwrap_err();
        assert_eq!(refused(at("a.example:9987", 4)), ROOM_CHANGED);
        assert_eq!(refused(at("b.example:9987", 3)), ROOM_CHANGED);
        assert_eq!(
            refused(at("a.example:9987", 0)),
            "Join a voice channel first"
        );
    }
}
