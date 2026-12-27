//! Our own camera on one connection (1.17), the browser's `web/backend/camera.ts`: open for its
//! local preview after the camera button, on only after "Turn on", encoded only while someone
//! watches (`camera/run.rs`), its frames sent under the share's (`camera/lane.rs`). The device
//! is closed when the camera is turned off or its preview closed, on a refusal, when the relay
//! ends it, on leaving voice or switching channel, and when the connection ends; a reconnect or
//! a new channel never turns it on again by itself. The page's commands for it are here; the
//! cameras we watch are `camera_view.rs`, the device `crate::camera_capture`.

mod lane;
pub(crate) mod probe;
mod run;

#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tauri::State;
use tracing::info;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::VideoCodec;
use voipc_share::camera;

pub(crate) use self::lane::{
    camera_stream_task, camera_tunnel_task, CameraLane, Tunnel, Way, FRAMES_QUEUED,
};
use super::camera_view::Emit;
use super::{ConnCtx, ControlTx};
use crate::app_state::{voice, AppState};
use crate::camera_capture::{Facing, CLOSE_WITHIN};

/// The refusal a relay without cameras gives (1.16: `session/camera.rs` NO_CAMERAS_YET): the
/// button goes for that server (`relayHasNoCameras` on the page).
pub(crate) const NO_CAMERAS_YET: &str = "This server does not carry cameras yet.";

/// What this host can do with a camera (`camera_support`, `CameraSupport` on the page).
#[derive(Debug, serde::Serialize, PartialEq)]
pub(crate) struct Support {
    pub send: bool,
    pub view: bool,
}

/// What this machine shows.
pub(crate) fn support() -> Support {
    support_where(crate::camera_capture::ready().is_ok())
}

/// What a host shows: the camera button only where a camera can open there (not on a Windows
/// without Media Foundation, nor on a phone without a camera, `camera_capture::ready`), others'
/// cameras everywhere.
fn support_where(can_capture: bool) -> Support {
    Support {
        send: can_capture,
        view: true,
    }
}

/// What the camera's thread needs of its connection beyond the camera's own state.
pub(crate) struct Sending {
    pub(crate) session_id: u32,
    pub(crate) media_key: Arc<Mutex<voipc_crypto::MediaKeyRing>>,
    pub(crate) lane: CameraLane,
    /// Our preview's pictures to the page (None: the preview closed).
    pub(crate) preview: Arc<dyn Fn(Option<String>) + Send + Sync>,
}

/// Our camera on one connection: the one owner of its device and its on/off (CLAUDE.md rule 6).
pub(crate) struct OwnCamera {
    me: Weak<OwnCamera>,
    emit: Emit,
    tcp_tx: ControlTx,
    /// Only the connection that carries the call has a camera.
    is_voice: Arc<AtomicBool>,
    channel_id: Arc<AtomicU32>,
    shared: Arc<run::Shared>,
    sending: Sending,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    device: Option<run::Device>,
    /// Bumped by every open and stop: an open that waited meanwhile (the portal's question) is
    /// void.
    gen: u64,
    on: bool,
}

impl OwnCamera {
    pub(crate) fn new(
        emit: Emit,
        tcp_tx: ControlTx,
        is_voice: Arc<AtomicBool>,
        channel_id: Arc<AtomicU32>,
        sending: Sending,
    ) -> Arc<Self> {
        Arc::new_cyclic(|me| OwnCamera {
            me: me.clone(),
            emit,
            tcp_tx,
            is_voice,
            channel_id,
            shared: Arc::default(),
            sending,
            inner: Mutex::new(Inner::default()),
        })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether this connection carries the call in a room: a camera needs one.
    fn in_voice(&self) -> bool {
        self.is_voice.load(Ordering::Relaxed) && self.channel_id.load(Ordering::Relaxed) != 0
    }

    /// What the camera is now (`camera-own` on the page; the browser's `CameraState`).
    pub(crate) fn state(&self) -> serde_json::Value {
        let inner = self.inner();
        let (viewers, level, paused) = self.ladder();
        serde_json::json!({
            "preview": inner.device.is_some(),
            "on": inner.on,
            "viewers": if inner.on { viewers } else { 0 },
            "level": level,
            "paused": inner.on && paused,
            "facing": inner.device.as_ref().and_then(run::Device::facing),
        })
    }

    fn ladder(&self) -> (u32, u32, bool) {
        let s = &self.shared;
        (
            s.viewers.load(Ordering::Relaxed),
            s.counts.level.load(Ordering::Relaxed),
            s.paused.load(Ordering::Relaxed),
        )
    }

    fn emit_state(&self) {
        (self.emit)("camera-own", self.state());
    }

    /// Whether the camera is on.
    pub(crate) fn is_on(&self) -> bool {
        self.inner().on
    }

    /// Opens the camera `device` (None: the system's choice) at the quality `top`
    /// (`voipc_share::camera::top`) for the local preview: nothing goes out until
    /// [`Self::turn_on`]. Another device or quality while on replaces the picture the viewers get.
    /// The open one closes first where the two may be the same (a camera sends one size at a time)
    /// and on a phone, which opens one of its cameras at a time; it opens again if the new one does
    /// not.
    pub(crate) async fn open_preview(
        &self,
        device: Option<String>,
        top: usize,
    ) -> Result<(), String> {
        self.open_with(device, top, crate::camera_capture::open)
            .await
    }

    /// [`Self::open_preview`], its devices opened with `open` (a test's stand-ins).
    async fn open_with<O, F>(
        &self,
        device: Option<String>,
        top: usize,
        open: O,
    ) -> Result<(), String>
    where
        O: Fn(Option<String>, usize, Arc<crate::camera_capture::PictureSlot>) -> F,
        F: std::future::Future<Output = Result<crate::camera_capture::Capture, String>>,
    {
        if !self.in_voice() {
            return Err("Join a voice channel first".into());
        }
        let (gen, in_the_way) = {
            let mut inner = self.inner();
            inner.gen += 1;
            let open = inner.device.as_ref().map(|d| d.opened_as().0);
            // The system's choice may be any of them
            let same = open.is_some_and(|o| o.is_none() || device.is_none() || o == device);
            (inner.gen, same || cfg!(target_os = "android"))
        };
        let before = match in_the_way {
            true => self.close_for_the_next().await,
            false => None,
        };
        let slot = crate::camera_capture::PictureSlot::new();
        let failed = match open(device, top, slot.clone()).await {
            Ok(capture) => return self.adopt(gen, capture, slot),
            Err(e) => e,
        };
        // Back to the one that was open, unless a stop or another open came meanwhile
        if let Some((device, top)) = before.filter(|_| self.inner().gen == gen) {
            let slot = crate::camera_capture::PictureSlot::new();
            if let Ok(capture) = open(device, top, slot.clone()).await {
                let _ = self.adopt(gen, capture, slot);
            }
        }
        self.did_not_open(gen);
        Err(failed)
    }

    /// The device open now closes, waited for up to [`CLOSE_WITHIN`]; the camera stays on, its
    /// viewers waiting for the next one's picture. What it was opened as, None when none was.
    async fn close_for_the_next(&self) -> Option<(Option<String>, usize)> {
        let open = self.inner().device.take()?;
        let was = open.opened_as();
        let (closed_tx, closed) = tokio::sync::oneshot::channel();
        crate::camera_capture::close_apart(open.finish()?, CLOSE_WITHIN, move |_| {
            let _ = closed_tx.send(());
        });
        let _ = closed.await;
        Some(was)
    }

    /// The open numbered `gen` failed: a camera on that has no device left goes off.
    fn did_not_open(&self, gen: u64) {
        let nothing_to_show = {
            let inner = self.inner();
            inner.gen == gen && inner.on && inner.device.is_none()
        };
        if nothing_to_show {
            self.stop(true);
        }
    }

    /// A device opened by the open numbered `gen` becomes the camera's, unless a stop or
    /// another open came meanwhile or the call left this connection: then it closes at once.
    fn adopt(
        &self,
        gen: u64,
        capture: crate::camera_capture::Capture,
        slot: Arc<crate::camera_capture::PictureSlot>,
    ) -> Result<(), String> {
        let old = {
            let mut inner = self.inner();
            // Stopped, or opened again, while the portal asked: this one is not wanted, and
            // closes at once
            if gen != inner.gen || !self.in_voice() {
                drop(inner);
                crate::camera_capture::close_apart(capture, CLOSE_WITHIN, |_| {});
                return Err("The camera was closed meanwhile".into());
            }
            let device = run::start(capture, slot, self.thread_ctx())?;
            inner.device.replace(device)
        };
        // Another device chosen in the preview: the old one closes outside the lock
        if let Some(capture) = old.and_then(run::Device::finish) {
            self.close_apart(capture);
        }
        // The new one starts at its quality's rung, whatever the link did to the one before
        self.shared.paused.store(false, Ordering::Relaxed);
        info!("camera preview open");
        self.emit_state();
        Ok(())
    }

    /// Closes a device whose thread ended, apart from the caller ([`close_apart`]: the callers
    /// hold `connections`, or are the control reader); the page hears the camera's state once
    /// it closed, or once [`CLOSE_WITHIN`] passed with it left behind (cam-b review F1).
    ///
    /// [`close_apart`]: crate::camera_capture::close_apart
    fn close_apart(&self, capture: crate::camera_capture::Capture) {
        let me = self.me.clone();
        let preview = self.sending.preview.clone();
        crate::camera_capture::close_apart(capture, CLOSE_WITHIN, move |in_time| {
            let Some(me) = me.upgrade() else {
                // The connection is gone: only the picture is left to take down
                preview(None);
                return;
            };
            // Unless another device opened meanwhile, our picture goes with it
            if me.inner().device.is_none() {
                preview(None);
            }
            if in_time {
                info!("camera device closed");
            }
            me.emit_state();
        });
    }

    /// What a new device's thread gets: the connection's parts, and how it tells us.
    fn thread_ctx(&self) -> run::Ctx {
        let changed = self.me.clone();
        let failed = self.me.clone();
        let preview = self.sending.preview.clone();
        let runtime = tokio::runtime::Handle::try_current().ok();
        run::Ctx {
            session_id: self.sending.session_id,
            media_key: self.sending.media_key.clone(),
            channel_id: self.channel_id.clone(),
            lane: self.sending.lane.clone(),
            shared: self.shared.clone(),
            preview: Box::new(move |url| preview(Some(url))),
            changed: Box::new(move || {
                if let Some(me) = changed.upgrade() {
                    me.emit_state();
                }
            }),
            // Off from another thread: the stop waits for this one to end
            failed: Box::new(move |reason| {
                let Some(runtime) = runtime.as_ref() else {
                    return;
                };
                let failed = failed.clone();
                runtime.spawn_blocking(move || {
                    if let Some(me) = failed.upgrade() {
                        me.stop(true);
                        (me.emit)("camera-error", serde_json::json!({ "reason": reason }));
                    }
                });
            }),
        }
    }

    /// "Turn on": the room is told (`StartCamera`); frames go once someone watches.
    pub(crate) fn turn_on(&self) -> Result<(), String> {
        let mut inner = self.inner();
        if inner.on {
            return Ok(());
        }
        let Some(top) = inner.device.as_ref().map(run::Device::top) else {
            return Err("Open the camera preview first".into());
        };
        if !self.in_voice() {
            return Err("Join a voice channel first".into());
        }
        let (width, height) = self.start_size(top);
        // same_clock false: its frames are stamped on the camera's own clock, not the voice's.
        // Sent under the lock with `on` set, so the relay's answer finds the camera on; a start
        // that cannot go (a relay below protocol 28 lacks the message, or the writer is gone)
        // leaves it off, its preview open (EB E3).
        let sent = self.tcp_tx.send(&ClientMessage::StartCamera {
            codec: VideoCodec::H264,
            width,
            height,
            same_clock: false,
        });
        if sent.is_err() {
            return Err(if self.tcp_tx.is_closed() {
                "The connection to this server is gone.".into()
            } else {
                NO_CAMERAS_YET.into()
            });
        }
        inner.on = true;
        let s = &self.shared;
        s.viewers.store(0, Ordering::Relaxed);
        s.paused.store(false, Ordering::Relaxed);
        s.counts.frames_sent.store(0, Ordering::Relaxed);
        s.counts.bytes_sent.store(0, Ordering::Relaxed);
        s.counts.yields.store(0, Ordering::Relaxed);
        s.on.store(true, Ordering::Relaxed);
        drop(inner);
        info!(width, height, "camera on");
        self.emit_state();
        Ok(())
    }

    /// The size it starts at: the device's picture in the box of its quality's rung (that box
    /// before the first picture came).
    fn start_size(&self, top: usize) -> (u16, u16) {
        let source = match self.shared.source.load(Ordering::Relaxed) {
            0 => (camera::LEVELS[top].width, camera::LEVELS[top].height),
            s => (s >> 16, s & 0xffff),
        };
        let (w, h) = camera::size(source, top);
        (w as u16, h as u16)
    }

    /// Off: the encode stopped, the room told (`StopCamera`) unless `tell` is false (the relay
    /// ended it, or the connection is going), the device closed. Also closes a preview never
    /// turned on. Returns at once: the camera's thread has ended (nothing of ours is sealed
    /// after), the device closes on a thread of its own, and the page hears "off" once it
    /// closed (`close_apart`). Callers hold `connections` or are the control reader.
    pub(crate) fn stop(&self, tell: bool) {
        let (was_on, device) = {
            let mut inner = self.inner();
            inner.gen += 1;
            let was_on = std::mem::take(&mut inner.on);
            (was_on, inner.device.take())
        };
        self.shared.on.store(false, Ordering::Relaxed);
        self.shared.viewers.store(0, Ordering::Relaxed);
        // Its thread ends before anything is said: no frame of ours follows the stop
        let capture = device.and_then(run::Device::finish);
        if was_on && tell {
            let _ = self.tcp_tx.send(&ClientMessage::StopCamera);
        }
        if was_on || capture.is_some() {
            info!(was_on, "camera off");
        }
        match capture {
            Some(capture) => self.close_apart(capture),
            None if was_on => self.emit_state(),
            None => {}
        }
    }

    /// The preview closed without "Turn on": the device closes (a camera on stays on).
    pub(crate) fn close_preview(&self) {
        if !self.is_on() {
            self.stop(true);
        }
    }

    /// The window that shows our camera went to the tray: off, its device closed, the room
    /// told; the call keeps running. Privacy rule 3: the device is closed when the window
    /// closes, and there the button and our own tile are on no screen (cam-b review F2). One still
    /// opening (a slow device, the portal's question) is not taken once it is there.
    pub(crate) fn window_gone(&self) {
        let open = {
            let inner = self.inner();
            inner.on || inner.device.is_some()
        };
        if open {
            info!("the window went to the tray: camera off");
        }
        self.stop(true);
    }

    // ── what the relay says of our camera ──

    /// `CameraStarted` for us: the room was told.
    pub(crate) fn on_started(&self) {
        if self.is_on() {
            self.emit_state();
        }
    }

    /// `CameraStopped` for us: the relay ended it (a move, the channel's option, our right to
    /// speak).
    pub(crate) fn on_stopped_by_relay(&self) {
        if self.is_on() {
            self.stop(false);
        }
    }

    /// `CameraRefused`: never on, or no longer; the device closes either way.
    pub(crate) fn on_refused(&self, reason: String) {
        self.stop(false);
        let no_cameras = reason == NO_CAMERAS_YET;
        (self.emit)(
            "camera-refused",
            serde_json::json!({ "reason": reason, "no_cameras": no_cameras }),
        );
    }

    /// Cameras came on or went off in our room: `count` are on now, ours included. Ours goes out
    /// smaller while there are many (`camera::top_among`).
    pub(crate) fn on_cameras_on(&self, count: usize) {
        let on = u32::try_from(count).unwrap_or(u32::MAX);
        self.shared.signals.cameras_on.store(on, Ordering::Relaxed);
    }

    /// `CameraViewerCount`: encode only while someone watches.
    pub(crate) fn on_viewer_count(&self, count: u32) {
        if !self.is_on() {
            return;
        }
        self.shared.viewers.store(count, Ordering::Relaxed);
        self.emit_state();
    }

    /// `CameraKeyframeRequested`: a viewer needs one (the relay spaces them per camera).
    pub(crate) fn on_keyframe_requested(&self) {
        self.shared.signals.key_asked.store(true, Ordering::Relaxed);
    }

    /// `CameraLinkSummary`: most viewers dropping or behind is trouble for the ladder.
    pub(crate) fn on_link_summary(&self, viewers: u32, reporters: u32, dropped: u32, behind: u32) {
        if camera::link_trouble(viewers, reporters, dropped, behind) {
            self.shared.signals.trouble(
                crate::screenshare::epoch_ms(),
                format!(
                    "of {viewers} viewers {dropped} dropped, {behind} behind, {reporters} reports"
                ),
            );
        }
    }

    /// Whether a device is open for the call (opening, or on).
    pub(crate) fn holds_device(&self) -> bool {
        self.inner().device.is_some()
    }

    /// Whether the open device died under us (unplugged, taken by the OS, stalled).
    pub(crate) fn device_dead(&self) -> bool {
        self.death().is_some()
    }

    /// Why the open device died under us, when it did: its capture's words, or [`DIED`].
    fn death(&self) -> Option<String> {
        let inner = self.inner();
        let device = inner.device.as_ref()?;
        (!device.alive()).then(|| device.why_ended().unwrap_or_else(|| DIED.into()))
    }

    /// The device died: closed and said, as the browser's track `ended`.
    pub(crate) fn device_died(&self) {
        let Some(reason) = self.death() else {
            return;
        };
        self.stop(true);
        (self.emit)("camera-error", serde_json::json!({ "reason": reason }));
    }

    /// Ours and its counts, as the page's `Camera.getStats`.
    pub(crate) fn stats(&self) -> serde_json::Value {
        let mut out = self.state();
        let c = &self.shared.counts;
        let size = c.size.load(Ordering::Relaxed);
        out["frames_sent"] = c.frames_sent.load(Ordering::Relaxed).into();
        out["bytes_sent"] = c.bytes_sent.load(Ordering::Relaxed).into();
        out["yields"] = c.yields.load(Ordering::Relaxed).into();
        out["width"] = (size >> 16).into();
        out["height"] = (size & 0xffff).into();
        out
    }
}

/// The words for a device that died without saying why (its capture gave no reason).
const DIED: &str = "The camera stopped (it was unplugged or taken by another app).";

/// How often a connection looks whether its open camera died under it.
const DEVICE_CHECK: std::time::Duration = std::time::Duration::from_millis(500);

/// One connection's watch on its camera device: an unplugged camera turns it off.
pub(crate) async fn device_task(camera: Arc<OwnCamera>) {
    let mut tick = tokio::time::interval(DEVICE_CHECK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if camera.device_dead() {
            camera.device_died();
        }
    }
}

/// The main window went to the tray (its close while a tray is there, or the tray's hide): our
/// camera on the call's connection goes off ([`OwnCamera::window_gone`]); the call keeps
/// running.
#[cfg(not(target_os = "android"))]
pub(crate) fn main_window_hidden(app: &tauri::AppHandle) {
    use tauri::Manager;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let camera = {
            let conns = state.connections.read().await;
            voice(&state, &conns).ok().map(|c| c.camera.clone())
        };
        if let Some(camera) = camera {
            camera.window_gone();
        }
    });
}

/// Our preview's pictures to the main window, where the preview and our tile are (None: the
/// device closed).
pub(crate) fn own_picture_out(
    app: &tauri::AppHandle,
    server: &Arc<str>,
) -> Arc<dyn Fn(Option<String>) + Send + Sync> {
    use tauri::Emitter;
    let (app, server) = (app.clone(), server.clone());
    Arc::new(move |url| {
        let _ = app.emit_to(
            "main",
            "camera-own-picture",
            serde_json::json!({ "server": &*server, "data": { "url": url } }),
        );
    })
}

// ── the relay's news (network.rs routes them here) ──

/// `ServerMessage::CameraViewerCount`.
pub(super) fn on_camera_viewer_count(cx: &ConnCtx, count: u32) {
    cx.camera.on_viewer_count(count);
}

/// `ServerMessage::CameraKeyframeRequested`.
pub(super) fn on_camera_keyframe_requested(cx: &ConnCtx) {
    cx.camera.on_keyframe_requested();
}

/// `ServerMessage::CameraLinkSummary`.
pub(super) fn on_camera_link_summary(
    cx: &ConnCtx,
    viewers: u32,
    reporters: u32,
    dropped: u32,
    behind: u32,
) {
    cx.camera
        .on_link_summary(viewers, reporters, dropped, behind);
}

/// `ServerMessage::CameraRefused`.
pub(super) fn on_camera_refused(cx: &ConnCtx, reason: String) {
    // The device closes apart from the control reader (`OwnCamera::stop`)
    cx.camera.on_refused(reason);
}

// ── the page's commands ──

/// A device id from the list `camera_devices` gave, or None for the system's choice.
pub(crate) fn device_id(id: Option<String>) -> Result<Option<String>, String> {
    match id {
        None => Ok(None),
        Some(id) if id.is_empty() => Ok(None),
        Some(id) if id.len() > 256 => Err("invalid deviceId".into()),
        Some(id) => Ok(Some(id)),
    }
}

/// The call's connection's camera.
async fn own(state: &State<'_, AppState>) -> Result<Arc<OwnCamera>, String> {
    let conns = state.connections.read().await;
    Ok(voice(state, &conns)?.camera.clone())
}

/// What this host can do: the page shows the camera button and draws cameras by it.
#[tauri::command]
pub async fn camera_support() -> Support {
    support()
}

/// The cameras this device has (their names once a camera was allowed, as a browser's).
#[tauri::command]
pub async fn camera_devices() -> Vec<serde_json::Value> {
    crate::camera_capture::known_devices()
        .into_iter()
        .filter_map(|d| serde_json::to_value(d).ok())
        .collect()
}

/// The device opens for our own tile (or switches while on): nothing goes out until
/// `start_camera`, which the camera button asks for at once. `facing` asks for a camera that
/// looks that way (a phone's): `device_id` if it does. `resolution`: the quality picked, by its
/// picture's height (none: the default). A camera test in Settings gives the device up first.
#[tauri::command]
pub async fn open_camera_preview(
    state: State<'_, AppState>,
    test: State<'_, crate::camera_test::CameraTest>,
    device_id: Option<String>,
    facing: Option<Facing>,
    resolution: Option<u32>,
) -> Result<(), String> {
    let picked = self::device_id(device_id)?;
    let device = facing
        .and_then(|f| crate::camera_capture::device_facing(f, picked.as_deref()))
        .or(picked);
    let camera = own(&state).await?;
    test.close().await;
    camera.open_preview(device, camera::top(resolution)).await
}

/// Whether the call's camera holds a device now (opening, or on): the camera test is refused
/// then.
pub(crate) async fn call_holds_device(state: &AppState) -> bool {
    let conns = state.connections.read().await;
    voice(state, &conns)
        .ok()
        .is_some_and(|c| c.camera.holds_device())
}

/// The preview closed without "Turn on": the device closes.
#[tauri::command]
pub async fn close_camera_preview(state: State<'_, AppState>) -> Result<(), String> {
    own(&state).await?.close_preview();
    Ok(())
}

/// "Turn on": the room is told, frames go once someone watches.
#[tauri::command]
pub async fn start_camera(state: State<'_, AppState>) -> Result<(), String> {
    own(&state).await?.turn_on()
}

/// Off: the device closes and the room is told.
#[tauri::command]
pub async fn stop_camera(state: State<'_, AppState>) -> Result<(), String> {
    own(&state).await?.stop(true);
    Ok(())
}

/// Ours and the cameras we watch on the call's connection, as the browser's `get_camera_stats`.
#[tauri::command]
pub async fn get_camera_stats(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let conns = state.connections.read().await;
    let c = voice(&state, &conns)?;
    Ok(serde_json::json!({
        "own": c.camera.stats(),
        "watched": c.cameras.stats(),
        "on": c.cameras.cameras_on(),
    }))
}
