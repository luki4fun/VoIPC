//! The performance check on the desktop (1.17): one run at a time and never in a call, its
//! commands to the page (encode the clips, replay them into the real view path as a share and
//! camera tiles, say how it goes, stop, try the webcam) and the run's state they share.
//! The browser's twin is `web/backend/perf-check.ts`; the page's runner `lib/perf-check.ts`.

#[cfg(not(target_os = "android"))]
mod clips;
#[cfg(not(target_os = "android"))]
mod encoder_log;
#[cfg(not(target_os = "android"))]
mod figures;
#[cfg(not(target_os = "android"))]
mod replay;
#[cfg(not(target_os = "android"))]
mod scene;
#[cfg(not(target_os = "android"))]
mod webcam;

use tauri::State;

use crate::app_state::AppState;

/// The words for a check asked for during a call.
const IN_CALL: &str =
    "The performance check does not run during a call. Leave the voice room first.";
/// The words for the Android app, which has no check.
#[cfg(target_os = "android")]
const NOT_HERE: &str = "The performance check is not in the Android app.";

/// Refuses during a call: the check never touches one.
fn not_in_call(state: &AppState) -> Result<(), String> {
    match state.voice_id() {
        Some(_) => Err(IN_CALL.into()),
        None => Ok(()),
    }
}

#[cfg(not(target_os = "android"))]
mod run {
    //! The one run: the clips encoded, the replay going, and whether a heavy step runs now.

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use super::clips::Clip;
    use super::replay::Shared;

    #[derive(Default)]
    pub(super) struct Run {
        /// The share's clip and the camera's, once encoded.
        pub clips: Option<(Arc<Clip>, Arc<Clip>)>,
        pub replay: Option<Arc<Shared>>,
        /// An encode or the webcam step runs: its stop flag, which the encode asks between
        /// pictures.
        pub busy: Option<Arc<AtomicBool>>,
    }

    impl Run {
        /// A replay that has not ended.
        pub fn replaying(&self) -> Option<&Arc<Shared>> {
            self.replay.as_ref().filter(|r| r.ended().is_none())
        }

        /// Ends the replay, if one runs.
        pub fn stop_replay(&mut self) {
            if let Some(r) = self.replay.take() {
                r.stop();
            }
        }

        /// Tells a heavy step that runs to stop at its next picture.
        pub fn stop_busy(&self) {
            if let Some(stop) = &self.busy {
                stop.store(true, Ordering::Relaxed);
            }
        }
    }

    static RUN: Mutex<Run> = Mutex::new(Run {
        clips: None,
        replay: None,
        busy: None,
    });

    pub(super) fn run() -> MutexGuard<'static, Run> {
        RUN.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A heavy step (an encode, the webcam) holds the run while it lives.
    pub(super) struct Busy(Arc<AtomicBool>);

    impl Busy {
        pub fn take() -> Result<Busy, String> {
            let mut r = run();
            if r.busy.is_some() || r.replaying().is_some() {
                return Err("A performance check is already running.".into());
            }
            let stop = Arc::new(AtomicBool::new(false));
            r.busy = Some(stop.clone());
            Ok(Busy(stop))
        }

        /// Whether `perf_check_stop` asked this step to stop.
        pub fn stopped(&self) -> Arc<AtomicBool> {
            self.0.clone()
        }
    }

    impl Drop for Busy {
        fn drop(&mut self) {
            run().busy = None;
        }
    }
}

/// Encodes the check's clips as a call would (the share's 1080p60 through its encoder chain,
/// the camera's through its own) and keeps them for the replay: what each cost, which share
/// encoder opened and why the ones before it did not. Err "stopped" when `perf_check_stop` or a
/// call that starts ends it between pictures.
#[tauri::command]
pub async fn perf_check_encode(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value, String> {
    not_in_call(&state)?;
    #[cfg(target_os = "android")]
    {
        let _ = app;
        Err(NOT_HERE.into())
    }
    #[cfg(not(target_os = "android"))]
    {
        use std::sync::atomic::Ordering;
        use tauri::Manager;
        let busy = run::Busy::take()?;
        let stop = busy.stopped();
        let stopped =
            move || stop.load(Ordering::Relaxed) || app.state::<AppState>().voice_id().is_some();
        let encoded = tauri::async_runtime::spawn_blocking(move || encode(&stopped))
            .await
            .map_err(|e| format!("The encode step failed: {e}"))?;
        drop(busy);
        let (share, share_figures, opened, camera, camera_figures) = encoded?;
        run::run().clips = Some((std::sync::Arc::new(share), std::sync::Arc::new(camera)));
        let mut share_json = serde_json::to_value(share_figures).map_err(|e| e.to_string())?;
        share_json["encoder"] = opened.encoder.unwrap_or_else(|| "unknown".into()).into();
        share_json["tried"] = serde_json::to_value(opened.tried).map_err(|e| e.to_string())?;
        share_json["forced_failed"] = opened.forced_failed.into();
        let mut camera_json = serde_json::to_value(camera_figures).map_err(|e| e.to_string())?;
        camera_json["encoder"] = "libx264".into();
        Ok(serde_json::json!({ "share": share_json, "camera": camera_json }))
    }
}

/// The share's and the camera's clips with their figures, and what the share's open said.
#[cfg(not(target_os = "android"))]
type Encoded = (
    clips::Clip,
    clips::ClipFigures,
    encoder_log::Opened,
    clips::Clip,
    clips::ClipFigures,
);

/// The encode step, asking `stopped` between pictures and between the clips.
#[cfg(not(target_os = "android"))]
fn encode(stopped: &dyn Fn() -> bool) -> Result<Encoded, String> {
    use l4f_video::encoder::Encoder;
    // What failed, or "stopped" when it was stopped
    let failed = |what: &str, e: anyhow::Error| {
        if e.is::<clips::Stopped>() {
            tracing::info!("performance check: the encode stopped");
            clips::Stopped.to_string()
        } else {
            format!("{what}: {e:#}")
        }
    };
    let (opened, lines) = encoder_log::caught(clips::open_share::<Encoder>);
    let said = encoder_log::opened(&lines);
    tracing::info!("{}", said.summary());
    let mut share_encoder = opened.map_err(|e| format!("No share encoder opened: {e:#}"))?;
    let (share, share_figures) = clips::share_clip(
        &mut share_encoder,
        clips::SHARE_SIZE,
        clips::SHARE_FPS,
        clips::share_rate(),
        clips::SHARE_FRAMES,
        stopped,
    )
    .map_err(|e| failed("The share encode failed", e))?;
    // A hardware session closed before the camera's opens, as a call never holds two of them
    drop(share_encoder);
    if stopped() {
        tracing::info!("performance check: the encode stopped");
        return Err(clips::Stopped.to_string());
    }
    let rung = clips::camera_rung();
    let mut camera_encoder =
        clips::open_camera::<Encoder>().map_err(|e| format!("No camera encoder opened: {e:#}"))?;
    let (camera, camera_figures) = clips::camera_clip(
        &mut camera_encoder,
        (rung.width, rung.height),
        rung.fps,
        rung.kbps,
        clips::CAMERA_FRAMES,
        stopped,
    )
    .map_err(|e| failed("The camera encode failed", e))?;
    tracing::info!(
        "performance check: share encode p95 {:.1} ms (delay {}), camera encode p95 {:.1} ms",
        share_figures.encode_ms.p95,
        share_figures.delay,
        camera_figures.encode_ms.p95
    );
    Ok((share, share_figures, said, camera, camera_figures))
}

/// Starts the replay: the share's clip looped into a watch of the check's own, which the page
/// pulls and draws as a watched share. Null where this window does not decode (Linux with
/// WebKit's DMA-BUF renderer off, `view_queue::host_decodes`) or not H.264: the page skips the
/// draw step and says why.
#[tauri::command]
pub async fn perf_check_play(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<serde_json::Value>, String> {
    not_in_call(&state)?;
    #[cfg(target_os = "android")]
    {
        let _ = app;
        Err(NOT_HERE.into())
    }
    #[cfg(not(target_os = "android"))]
    {
        use tauri::Manager;
        use voipc_protocol::types::VideoCodec;
        let mut r = run::run();
        if r.busy.is_some() {
            return Err("A performance check is already running.".into());
        }
        let Some((share, camera)) = r.clips.clone() else {
            return Err("The clips are not encoded yet.".into());
        };
        r.stop_replay();
        if !crate::view_queue::host_decodes() {
            return Ok(None);
        }
        let Some(gen) = crate::view_queue::watch(crate::view_queue::Watch {
            // Nobody's: the check's own share
            sharer: 0,
            codec: VideoCodec::H264,
            same_clock: false,
        }) else {
            return Ok(None);
        };
        let in_voice = move || app.state::<AppState>().voice_id().is_some();
        r.replay = Some(replay::start(share, camera, gen, in_voice)?);
        tracing::info!("performance check: replay started");
        Ok(Some(serde_json::json!({ "gen": gen, "codec": "H264" })))
    }
}

/// Sets the camera tiles beside the replayed share: `count` of them (at most four, none: the
/// share alone), each its own `CameraFeed` the page pulls as a tile. Their people and
/// generations.
#[tauri::command]
pub async fn perf_check_tiles(count: u32) -> Result<Vec<serde_json::Value>, String> {
    #[cfg(target_os = "android")]
    {
        let _ = count;
        Err(NOT_HERE.into())
    }
    #[cfg(not(target_os = "android"))]
    {
        use voipc_protocol::types::VideoCodec;
        let r = run::run();
        let Some(replay) = r.replaying() else {
            return Err("The check's share is not playing.".into());
        };
        let count = (count as usize).min(replay::TILE_USERS.len());
        let feeds: Option<Vec<_>> = (0..count)
            .map(|_| crate::view_queue::camera(VideoCodec::H264))
            .collect();
        let feeds = feeds.ok_or("This window does not decode the camera's codec.")?;
        let tiles = feeds
            .iter()
            .zip(replay::TILE_USERS)
            .map(|(f, user)| serde_json::json!({ "user_id": user, "gen": f.gen() }))
            .collect();
        replay.set_tiles(feeds);
        Ok(tiles)
    }
}

/// How the replay goes: frames handed to the share's watch and to the tiles, streams started
/// over for a sink that waited for a keyframe, every how many pictures the tiles hand on now
/// (`share_first`), and why it ended (null while it runs).
#[tauri::command]
pub async fn perf_check_status() -> serde_json::Value {
    #[cfg(target_os = "android")]
    {
        serde_json::json!({ "ended": "not_here" })
    }
    #[cfg(not(target_os = "android"))]
    {
        use std::sync::atomic::Ordering;
        let r = run::run();
        let every = crate::network::camera_view::share_first::picture_every();
        match &r.replay {
            Some(p) => serde_json::json!({
                "share_pushed": p.share_pushed.load(Ordering::Relaxed),
                "tile_pushed": p.tile_pushed.load(Ordering::Relaxed),
                "restarts": p.restarts.load(Ordering::Relaxed),
                "every": every,
                "ended": p.ended(),
            }),
            None => serde_json::json!({
                "share_pushed": 0, "tile_pushed": 0, "restarts": 0, "every": every, "ended": "stopped",
            }),
        }
    }
}

/// Ends the check: an encode stops at its next picture, the replay stops (its watch and tiles
/// end with it) and the clips go.
#[tauri::command]
pub async fn perf_check_stop() {
    #[cfg(not(target_os = "android"))]
    {
        let mut r = run::run();
        r.stop_busy();
        r.stop_replay();
        r.clips = None;
    }
}

/// The webcam step: `device_id` (null: the system's choice) opened as a call opens it, five
/// seconds of its pictures measured and encoded, then closed; a call that starts meanwhile ends
/// it at once. Err in plain words when it does not open.
#[tauri::command]
pub async fn perf_check_webcam(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> Result<serde_json::Value, String> {
    not_in_call(&state)?;
    #[cfg(target_os = "android")]
    {
        let _ = (app, device_id);
        Err(NOT_HERE.into())
    }
    #[cfg(not(target_os = "android"))]
    {
        use tauri::Manager;
        if device_id.as_ref().is_some_and(|d| d.len() > 512) {
            return Err("invalid deviceId".into());
        }
        let busy = run::Busy::take()?;
        let in_call = move || app.state::<AppState>().voice_id().is_some();
        let got = webcam::measure(device_id, in_call).await;
        drop(busy);
        let got = got?;
        tracing::info!(
            "performance check: webcam {}x{} {} at {:.1} fps, encode p95 {:.1} ms",
            got.width,
            got.height,
            got.pixels,
            got.fps,
            got.encode_ms.p95
        );
        serde_json::to_value(got).map_err(|e| e.to_string())
    }
}
