use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

use pipewire::stream::StreamState;
use tokio::sync::mpsc;
use tracing::{error, info, warn};

use voipc_share::codec::ShareEncoder;
use voipc_share::ladder::{level_rate, Change, Plan, CLIMB_AFTER_MS};
use voipc_share::pacing::run_encode_loop;
use voipc_share::sender::FrameProcessor;
use voipc_share::slot::{CapturedFrame, FrameSlot, PixFmt};

use super::linux_sound::ShareSound;
use super::{
    AudioProcessor, DisplayInfo, SharePreview, VideoTx, WindowInfo, SCREEN_AUDIO_FRAME_SIZE,
};
use crate::app_state::ShareHandles;

/// An active XDG Desktop Portal ScreenCast session.
/// Dropping this signals the keep-alive task to call `Session::close()` on
/// the D-Bus portal session, which tells the compositor to stop the screencast.
pub struct CaptureSession {
    /// Dropping this sender signals the keep-alive task to close the portal session.
    _shutdown_guard: Option<tokio::sync::oneshot::Sender<()>>,
    /// Task that holds the D-Bus session alive; closes it on shutdown signal.
    _keep_alive: tokio::task::JoinHandle<()>,
    pw_fd: OwnedFd,
    node_id: u32,
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        // Only the signal: the task closes the session itself (bounded, see
        // below). Aborting it here as well cancelled that close every time,
        // which left the compositor's "sharing" indicator up after a stop.
        self._shutdown_guard.take();
    }
}

/// Enumerate available displays. On Linux/Wayland, the portal handles source
/// enumeration — returns an empty list. The frontend shows a message instead.
pub fn enumerate_displays() -> Vec<DisplayInfo> {
    Vec::new()
}

/// Enumerate available windows. On Linux/Wayland, the portal handles source
/// enumeration — returns an empty list. The frontend shows a message instead.
pub fn enumerate_windows() -> Vec<WindowInfo> {
    Vec::new()
}

/// How a share asks the portal: with the stored token when the person chose "Share again",
/// which restores their last choice without the dialog, else afresh.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ask {
    Again(String),
    Fresh,
}

pub(crate) fn first_ask(stored: Option<&str>, again: bool) -> Ask {
    match stored.filter(|t| again && !t.is_empty()) {
        Some(t) => Ask::Again(t.to_owned()),
        None => Ask::Fresh,
    }
}

/// The portal's dialog was closed without a choice. The page looks for exactly this and says
/// nothing (failure-rules.ts); the browser's share answers the same (web/backend/share.ts).
pub(crate) const CHOICE_CANCELLED: &str = "Screen choice cancelled.";

/// After a portal refusal (`why`): a refused token is asked once more without it; a fresh ask
/// that failed, or a person who closed the dialog, is the answer. A token the portal cannot
/// restore is no cancel: it shows its dialog then, as for a fresh ask.
pub(crate) fn after_refusal(ask: &Ask, why: &str) -> Option<Ask> {
    match ask {
        Ask::Again(_) if why != CHOICE_CANCELLED => Some(Ask::Fresh),
        _ => None,
    }
}

/// A portal error in words: `step` is what was asked of it.
fn portal_error(step: &str, e: ashpd::Error) -> String {
    use ashpd::desktop::ResponseError;
    use ashpd::{Error, PortalError};
    if matches!(
        e,
        Error::Response(ResponseError::Cancelled) | Error::Portal(PortalError::Cancelled(_))
    ) {
        return CHOICE_CANCELLED.into();
    }
    portal_words(step, &e.to_string())
}

/// `portal_error` for what the bus said: nobody answers for the portal, or it has no part for
/// this desktop that can share a screen.
fn portal_words(step: &str, e: &str) -> String {
    let missing = [
        "ServiceUnknown",
        "UnknownMethod",
        "UnknownInterface",
        "was not found",
    ];
    if missing.iter().any(|m| e.contains(m)) {
        warn!("screen share portal: {step}: {e}");
        return "Your desktop has no screen sharing portal. Install xdg-desktop-portal and its \
                part for your desktop (xdg-desktop-portal-kde, -gnome, -wlr), then log in again."
            .into();
    }
    format!("Could not open your system's share dialog ({step}: {e}).")
}

/// What the stored token becomes after a share: the portal's new one (each start returns
/// one), cleared after a refused one that brought none back, else as it was (None).
pub(crate) fn token_change(
    ask: &Ask,
    refused: bool,
    returned: Option<String>,
) -> Option<Option<String>> {
    match returned {
        Some(t) => Some(Some(t)),
        None if refused || matches!(ask, Ask::Again(_)) => Some(None),
        None => None,
    }
}

/// The X11 id of the app window a share was asked from, for the portal dialog's parent; None
/// on Wayland (see `request_screencast_restoring`).
pub fn x11_parent(window: &tauri::WebviewWindow) -> Option<u64> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().ok()?.as_raw() {
        // c_ulong: u32 on a 32-bit build
        #[allow(clippy::unnecessary_cast)]
        RawWindowHandle::Xlib(h) => Some(h.window as u64),
        RawWindowHandle::Xcb(h) => Some(h.window.get() as u64),
        _ => None,
    }
}

/// A screen-cast session for a share (L2, D5): asks with the stored token when `again`,
/// retries once without it when the portal refuses it, and says what the stored token becomes
/// (`token_change`).
pub async fn share_session(
    source_type: &str,
    stored: Option<String>,
    again: bool,
    parent: Option<u64>,
) -> Result<(CaptureSession, Option<Option<String>>), String> {
    let mut ask = first_ask(stored.as_deref(), again);
    let mut refused = false;
    loop {
        let restore = match &ask {
            Ask::Again(t) => Some(t.clone()),
            Ask::Fresh => None,
        };
        match request_screencast_restoring(source_type, restore, parent).await {
            Ok((session, returned)) => return Ok((session, token_change(&ask, refused, returned))),
            Err(e) => match after_refusal(&ask, &e) {
                Some(next) => {
                    warn!("the portal did not take the remembered choice ({e}): asking afresh");
                    refused = true;
                    ask = next;
                }
                None => return Err(e),
            },
        }
    }
}

/// A ScreenCast session through the XDG Desktop Portal, and the token that restores this
/// choice without the dialog next time (portal version 4 and later, which keeps a choice
/// until the person revokes it).
///
/// `source_type` controls which sources the portal picker shows: `"display"` monitors only,
/// `"window"` windows only, anything else (`"any"`, the Linux picker's one button) both. The
/// session stays alive until the `CaptureSession` is dropped. `parent`: the app window's X11
/// id, so the dialog opens over it (1.13 L3); on Wayland that takes an xdg-foreign export, not
/// done yet, and the dialog opens unparented as before.
async fn request_screencast_restoring(
    source_type: &str,
    restore: Option<String>,
    parent: Option<u64>,
) -> Result<(CaptureSession, Option<String>), String> {
    use ashpd::desktop::screencast::{
        CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
        StartCastOptions,
    };
    use ashpd::desktop::{CreateSessionOptions, PersistMode};
    use ashpd::WindowIdentifier;

    let portal_source_type = match source_type {
        "display" => SourceType::MONITOR,
        "window" => SourceType::WINDOW,
        _ => SourceType::MONITOR | SourceType::WINDOW,
    };

    let (result_tx, result_rx) =
        tokio::sync::oneshot::channel::<Result<(OwnedFd, u32, Option<String>), String>>();
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let keep_alive = tokio::spawn(async move {
        let setup = async {
            let proxy = Screencast::new()
                .await
                .map_err(|e| portal_error("ScreenCast", e))?;

            let session = proxy
                .create_session(CreateSessionOptions::default())
                .await
                .map_err(|e| portal_error("CreateSession", e))?;

            // Version 4 keeps a choice for a token; before it there is nothing to remember
            let keeps = proxy.version() >= 4;
            let persist = if keeps {
                PersistMode::ExplicitlyRevoked
            } else {
                PersistMode::DoNot
            };
            let restore = restore.as_deref().filter(|_| keeps);
            proxy
                .select_sources(
                    &session,
                    SelectSourcesOptions::default()
                        .set_cursor_mode(CursorMode::EMBEDDED)
                        .set_sources(portal_source_type)
                        .set_multiple(false)
                        .set_restore_token(restore)
                        .set_persist_mode(persist),
                )
                .await
                .map_err(|e| portal_error("SelectSources", e))?;

            let parent = parent.map(|xid| WindowIdentifier::from_xid(xid as std::os::raw::c_ulong));
            let response = proxy
                .start(&session, parent.as_ref(), StartCastOptions::default())
                .await
                .map_err(|e| portal_error("Start", e))?
                .response()
                .map_err(|e| portal_error("Start", e))?;

            let streams = response.streams();
            if streams.is_empty() {
                return Err("No streams returned by portal".into());
            }
            let node_id = streams[0].pipe_wire_node_id();
            let token = response.restore_token().map(str::to_owned);

            let fd = proxy
                .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
                .await
                .map_err(|e| format!("Failed to open PipeWire remote: {e}"))?;

            let fd_clone = fd
                .try_clone()
                .map_err(|e| format!("Failed to dup PipeWire FD: {e}"))?;

            Ok::<_, String>((fd_clone, node_id, token, fd, session))
        };

        match setup.await {
            Ok((fd_clone, node_id, token, _fd, session)) => {
                let _ = result_tx.send(Ok((fd_clone, node_id, token)));
                let _ = shutdown_rx.await;
                match tokio::time::timeout(std::time::Duration::from_secs(5), session.close()).await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => warn!("failed to close portal session: {e}"),
                    Err(_) => warn!("portal session close timed out"),
                }
                info!("portal session closed");
            }
            Err(e) => {
                let _ = result_tx.send(Err(e));
            }
        }
    });

    match result_rx.await {
        Ok(Ok((fd, node_id, token))) => Ok((
            CaptureSession {
                _shutdown_guard: Some(shutdown_tx),
                _keep_alive: keep_alive,
                pw_fd: fd,
                node_id,
            },
            token,
        )),
        Ok(Err(e)) => {
            keep_alive.abort();
            Err(e)
        }
        Err(_) => {
            keep_alive.abort();
            Err("Portal session task panicked".into())
        }
    }
}

/// Spawn the PipeWire screen capture + encode + fragment task.
#[allow(clippy::too_many_arguments)]
pub fn spawn_capture_task(
    session: &CaptureSession,
    target_width: u32,
    target_height: u32,
    target_fps: u32,
    bitrate: u32,
    codec: voipc_protocol::types::VideoCodec,
    session_id: u32,
    share: ShareHandles,
    video_tx: mpsc::Sender<Vec<u8>>,
    audio_tx: mpsc::Sender<Vec<u8>>,
    media_key: Arc<std::sync::Mutex<voipc_crypto::MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    app: tauri::AppHandle,
    plan: Plan,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let fd = session
        .pw_fd
        .try_clone()
        .map_err(|e| format!("Failed to dup PipeWire FD: {e}"))?;
    let node_id = session.node_id;
    let (events, active) = (app.clone(), share.active.clone());

    Ok(tokio::task::spawn_blocking(move || {
        if let Err(e) = run_pipewire_capture(
            fd,
            node_id,
            target_width,
            target_height,
            target_fps,
            bitrate,
            codec,
            session_id,
            share,
            video_tx,
            audio_tx,
            media_key,
            channel_id,
            app,
            plan,
        ) {
            error!("PipeWire capture error: {}", e);
            super::capture_ended(&events, &active, Some(&e));
        }
    }))
}

/// PipeWire capture main loop.
#[allow(clippy::too_many_arguments)]
fn run_pipewire_capture(
    pw_fd: OwnedFd,
    node_id: u32,
    target_width: u32,
    target_height: u32,
    target_fps: u32,
    bitrate: u32,
    codec: voipc_protocol::types::VideoCodec,
    session_id: u32,
    share: ShareHandles,
    video_tx: mpsc::Sender<Vec<u8>>,
    audio_tx: mpsc::Sender<Vec<u8>>,
    media_key: Arc<std::sync::Mutex<voipc_crypto::MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    app: tauri::AppHandle,
    plan: Plan,
) -> Result<(), String> {
    // Our share's handles (rule 7), by the names the capture uses
    let ShareHandles {
        active,
        keyframe_requests,
        loss_ms,
        audio_enabled,
        audio_send_count,
        sound_loss_ms,
        sound_channels,
        video_frames_sent: frames_sent,
        video_bytes_sent: bytes_sent,
        video_going_out: going_out,
        preview,
        preview_width,
        viewers,
        video_in_flight,
        ..
    } = share;
    pipewire::init();

    let mainloop =
        pipewire::main_loop::MainLoopRc::new(None).map_err(|e| format!("MainLoopRc::new: {e}"))?;
    let context = pipewire::context::ContextRc::new(&mainloop, None)
        .map_err(|e| format!("ContextRc::new: {e}"))?;
    let core = context
        .connect_fd_rc(pw_fd, None)
        .map_err(|e| format!("connect_fd: {e}"))?;

    let props = {
        use pipewire::properties::properties;
        properties! {
            *pipewire::keys::MEDIA_TYPE => "Video",
            *pipewire::keys::MEDIA_CATEGORY => "Capture",
            *pipewire::keys::MEDIA_ROLE => "Screen",
        }
    };

    let stream = pipewire::stream::StreamRc::new(core.clone(), "voipc-screenshare", props)
        .map_err(|e| format!("StreamRc::new: {e}"))?;

    // The portal's node goes when the compositor ends the cast (the shared window closed,
    // or the desktop's own "stop sharing"). Nothing else says so: a stream whose source is
    // gone just stops getting buffers, and the share stood frozen, still "live" (1.13). It may
    // be gone before this capture opens, which it does only once somebody watches: the
    // registry lists every node there is before it answers the sync. PipeWire gives a freed
    // id out again, so only a node with the id is the source.
    let source = std::rc::Rc::new(std::cell::Cell::new(Source::Unseen));
    let registry = core
        .get_registry_rc()
        .map_err(|e| format!("PipeWire registry: {e}"))?;
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let source = source.clone();
            move |global| {
                if global.id == node_id && global.type_ == pipewire::types::ObjectType::Node {
                    source.set(Source::There);
                }
            }
        })
        .global_remove({
            let source = source.clone();
            move |id| {
                if id == node_id {
                    source.set(Source::Gone);
                }
            }
        })
        .register();
    let listed = core.sync(0).map_err(|e| format!("PipeWire: {e}"))?;
    let _core_listener = core
        .add_listener_local()
        .done({
            let source = source.clone();
            move |id, seq| {
                if id == pipewire::core::PW_ID_CORE
                    && seq == listed
                    && source.get() == Source::Unseen
                {
                    source.set(Source::Gone);
                }
            }
        })
        .register();
    let events = app.clone();

    let format_pod = build_video_format_pod(target_width, target_height, target_fps)?;

    let start_time = Instant::now();

    // ── Create encoder + processor upfront (like Windows) ────────────────
    // At the ladder's start level, which the first watched frame starts from
    let (start_kbps, start_fps) = level_rate(bitrate, target_fps, plan.start, plan.content);
    // Through the frame path's own open (the chain: the forced encoder or the hardware ones in
    // order, then software), as every rebuild opens one
    let encoder = <l4f_video::encoder::Encoder as ShareEncoder>::open(
        codec,
        target_width,
        target_height,
        start_kbps,
        start_fps,
    )
    .map_err(|e| format!("Failed to create the {codec:?} encoder: {e}"))?;

    let processor = FrameProcessor {
        encoder: Some(encoder),
        codec,
        i420_buf: Vec::new(),
        full_res_i420_buf: Vec::new(),
        converter: None,
        keys: Default::default(),
        start_time,
        // The tier's box until the first watched frame tells the source's size (`follow_source`)
        target_width,
        target_height,
        tier: (target_width, target_height),
        content: plan.content,
        start_level: plan.start,
        source: (0, 0),
        resize: None,
        active: active.clone(),
        keyframe_requests,
        loss_ms: loss_ms.clone(),
        base_bitrate_kbps: bitrate,
        base_fps: target_fps,
        level: plan.start,
        level_changed: Instant::now(),
        last_change: Change::Start,
        climb_wait_ms: CLIMB_AFTER_MS,
        sent_since_start: false,
        video_tx: VideoTx {
            tx: video_tx,
            in_flight: video_in_flight,
        },
        session_id,
        media_key: media_key.clone(),
        channel_id: channel_id.clone(),
        frames_sent,
        bytes_sent,
        going_out,
        viewers: viewers.clone(),
        watched: false,
        clock: Instant::now,
        times: Default::default(),
    };
    let preview = SharePreview {
        preview,
        want_width: preview_width,
        app,
        preview_conv: None,
        preview_dims: (0, 0),
        preview_jpeg: None,
        preview_at: None,
        tier: (target_width, target_height),
    };

    // ── Shared frame slot between PipeWire callback and encode thread ────
    let slot = Arc::new(FrameSlot::new(active.clone()));

    // ── Spawn encode thread ──────────────────────────────────────────────
    let encode_slot = slot.clone();
    let encode_thread = std::thread::Builder::new()
        .name("pw-encode".into())
        .spawn(move || {
            run_encode_loop(&encode_slot, processor, preview);
            info!("PipeWire encode thread stopped");
        })
        .map_err(|e| format!("Failed to spawn encode thread: {e}"))?;

    info!(
        "PipeWire capture started: encode {}x{} @ {} fps",
        target_width, target_height, target_fps
    );

    // ── PipeWire video stream ────────────────────────────────────────────
    // The process callback is now lightweight (memcpy only); encoding
    // happens on the separate encode thread via the FrameSlot.
    let capture_state = RefCell::new(PwVideoState {
        slot: slot.clone(),
        reuse_buf: Vec::new(),
        negotiated_width: 0,
        negotiated_height: 0,
        negotiated_stride: 0,
        negotiated_format: PixFmt::Unknown,
    });

    // Why the stream failed (no common format, PipeWire gone), and when: no picture comes then
    let failed: Rc<RefCell<Option<(String, Instant)>>> = Rc::default();

    let _listener = stream
        .add_local_listener_with_user_data(capture_state)
        .state_changed({
            let failed = failed.clone();
            move |_stream, _user_data, old, new| {
                info!(?old, ?new, "screen share stream");
                if let StreamState::Error(why) = new {
                    failed.borrow_mut().get_or_insert((why, Instant::now()));
                }
            }
        })
        .param_changed(|_stream, user_data, id, param| {
            let Some(param) = param else { return };
            if id != pipewire::spa::param::ParamType::Format.as_raw() {
                return;
            }
            if let Some((w, h, stride, fmt)) = parse_video_format(param) {
                let mut state = user_data.borrow_mut();
                state.negotiated_width = w;
                state.negotiated_height = h;
                state.negotiated_stride = stride;
                state.negotiated_format = fmt;
                info!(
                    "PipeWire negotiated: {}x{} stride={} {:?}",
                    w, h, stride, fmt
                );
            }
        })
        .process(|stream, user_data| {
            let mut buf = match stream.dequeue_buffer() {
                None => return,
                Some(buf) => buf,
            };

            let datas = buf.datas_mut();
            if datas.is_empty() {
                return;
            }
            let data = &mut datas[0];

            let chunk = data.chunk();
            let offset = chunk.offset() as usize;
            let size = chunk.size() as usize;
            let chunk_stride = chunk.stride() as usize;

            let Some(raw_data) = data.data() else {
                return;
            };

            if size == 0 || offset + size > raw_data.len() {
                return;
            }

            let Ok(mut state) = user_data.try_borrow_mut() else {
                return;
            };

            if state.negotiated_width == 0 || state.negotiated_height == 0 {
                return; // Format not fully negotiated yet
            }

            // Copy frame data out of PipeWire buffer (returned to PipeWire on callback exit).
            // Every buffer is copied and put; the newest wins and the encode
            // thread paces, so it always sees the frame a burst ended on.
            // ponytail: one memcpy per compositor frame, including those the
            // encoder replaces unseen (~1.2 GB/s for 1080p at 144 Hz);
            // upgrade: hold the newest pw_buffer and copy it only when the
            // encoder takes it.
            if state.reuse_buf.capacity() == 0 {
                if let Some(b) = state.slot.take_spare() {
                    state.reuse_buf = b;
                }
            }
            let mut pixels = std::mem::take(&mut state.reuse_buf);
            pixels.clear();
            pixels.extend_from_slice(&raw_data[offset..offset + size]);

            // Use per-buffer stride from PipeWire (handles compositor alignment padding).
            // Fall back to width*4 if PipeWire reports 0 (some compositors don't set it).
            let stride = if chunk_stride > 0 {
                chunk_stride
            } else if state.negotiated_stride > 0 {
                state.negotiated_stride as usize
            } else {
                tracing::warn!("PipeWire: both chunk and negotiated stride are 0, skipping frame");
                state.reuse_buf = pixels;
                return;
            };

            let captured = CapturedFrame {
                pixels,
                width: state.negotiated_width as usize,
                height: state.negotiated_height as usize,
                stride,
                fmt: state.negotiated_format,
                at: std::time::Instant::now(),
            };

            // Store latest frame; get back old buffer for reuse (zero-alloc steady state).
            if let Some(old) = state.slot.put(captured) {
                state.reuse_buf = old.pixels;
            }
        })
        .register()
        .map_err(|e| format!("Stream listener: {e}"))?;

    let pod = pipewire::spa::pod::Pod::from_bytes(&format_pod)
        .ok_or("Failed to parse serialized format pod")?;
    stream
        .connect(
            pipewire::spa::utils::Direction::Input,
            Some(node_id),
            pipewire::stream::StreamFlags::AUTOCONNECT | pipewire::stream::StreamFlags::MAP_BUFFERS,
            &mut [pod],
        )
        .map_err(|e| format!("Stream connect: {e}"))?;

    info!("PipeWire video stream started (node {})", node_id);

    // ── The share's sound (what this computer plays) ─────────────────────
    let mut sound = ShareSound::new(
        context,
        Some(core.clone()),
        AudioProcessor {
            encoder: None,
            accumulator: Vec::with_capacity(SCREEN_AUDIO_FRAME_SIZE * 2),
            sequence: 0,
            session_id,
            start_time,
            audio_tx,
            active: active.clone(),
            audio_enabled: audio_enabled.clone(),
            packet_count: audio_send_count,
            sample_rate: 0,
            channels: 0,
            media_key: media_key.clone(),
            channel_id: channel_id.clone(),
            resampler: None,
            side_buf: Default::default(),
            out_channels: sound_channels,
            silence: super::SilenceFill::new(start_time),
            viewers,
            weights: Vec::new(),
            sound_loss_ms,
            last_sent: None,
            filled_at: start_time,
        },
    );

    let loop_ = mainloop.loop_();
    // A failed stream is given a moment: a share ended in the desktop's own panel can fail it
    // before its source goes
    let gave_up = || matches!(&*failed.borrow(), Some((_, at)) if at.elapsed() > FAILED_WAIT);
    while active.load(Ordering::Relaxed) && source.get() != Source::Gone && !gave_up() {
        loop_.iterate(pipewire::loop_::Timeout::Finite(
            std::time::Duration::from_millis(5),
        ));
        if let Err(why) = sound.turn(Instant::now()) {
            super::share_sound_failed(&events, &audio_enabled, &why);
        }
    }
    if source.get() == Source::Gone {
        info!("the screen share's source went away");
        // Not said when it was stopped first: leaving voice drops the portal session after
        // clearing `active`, and that removal is ours
        super::capture_ended(&events, &active, None);
    } else if let Some((why, _)) = failed.take() {
        // Nothing else said so: the share stood "live" and the viewers waited for a picture
        error!("the screen share's stream failed: {why}");
        let words = format!(
            "your system does not hand over this picture ({why}). Share another screen or window."
        );
        super::capture_ended(&events, &active, Some(&words));
    }

    // Wait for encode thread to finish (it will exit when active becomes false)
    let _ = encode_thread.join();
    info!("PipeWire capture stopped");
    Ok(())
}

// ── Internal PipeWire state ──────────────────────────────────────────────

/// How long after the stream failed its source may still be seen going.
const FAILED_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// The portal's node, as the capture's registry shows it.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Unseen,
    There,
    Gone,
}

/// Lightweight video callback state for the PipeWire process callback.
/// Only stores format info and the FrameSlot — encoding happens on a
/// separate thread that reads from the slot.
struct PwVideoState {
    slot: Arc<FrameSlot>,
    reuse_buf: Vec<u8>,
    negotiated_width: u32,
    negotiated_height: u32,
    negotiated_stride: u32,
    negotiated_format: PixFmt,
}

// ── SPA format pod building/parsing ─────────────────────────────────────

fn build_video_format_pod(width: u32, height: u32, fps: u32) -> Result<Vec<u8>, String> {
    use pipewire::spa;
    use pipewire::spa::pod::serialize::PodSerializer;

    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBx,
            spa::param::video::VideoFormat::RGBA
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle { width, height },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 16384,
                height: 16384
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: fps, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 60, denom: 1 }
        ),
    );

    Ok(PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| format!("Failed to serialize SPA format pod: {e:?}"))?
    .0
    .into_inner())
}

fn parse_video_format(param: &pipewire::spa::pod::Pod) -> Option<(u32, u32, u32, PixFmt)> {
    use pipewire::spa::param::format_utils;
    use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};

    let (media_type, media_subtype) = format_utils::parse_format(param).ok()?;

    if media_type != pipewire::spa::param::format::MediaType::Video
        || media_subtype != pipewire::spa::param::format::MediaSubtype::Raw
    {
        return None;
    }

    let mut video_info = VideoInfoRaw::new();
    video_info.parse(param).ok()?;

    let size = video_info.size();
    let width = size.width;
    let height = size.height;

    if width == 0 || height == 0 {
        return None;
    }

    let format = match video_info.format() {
        VideoFormat::BGRx => PixFmt::Bgrx,
        VideoFormat::BGRA => PixFmt::Bgra,
        VideoFormat::RGBx => PixFmt::Rgbx,
        VideoFormat::RGBA => PixFmt::Rgba,
        _ => PixFmt::Unknown,
    };

    if format == PixFmt::Unknown {
        return None;
    }

    let stride = width * 4;
    Some((width, height, stride, format))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_again_asks_with_the_token_and_nothing_else_does() {
        assert_eq!(first_ask(Some("t1"), true), Ask::Again("t1".into()));
        assert_eq!(
            first_ask(Some("t1"), false),
            Ask::Fresh,
            "choose something else"
        );
        assert_eq!(first_ask(None, true), Ask::Fresh, "nothing remembered");
        assert_eq!(first_ask(Some(""), true), Ask::Fresh);
    }

    /// VOX-06c (rc.8): a picture of more pixels than our largest offer (an 8K screen, three 4K
    /// monitors as one desktop: PipeWire compares sizes by their area) found no common format,
    /// and the share stood "live" without a picture.
    #[test]
    fn the_offer_takes_a_very_large_desktop() {
        use pipewire::spa::pod::{deserialize::PodDeserializer, ChoiceValue, Value};
        use pipewire::spa::utils::{Choice, ChoiceEnum};
        let bytes = build_video_format_pod(1920, 1080, 30).unwrap();
        let Ok((_, Value::Object(offer))) = PodDeserializer::deserialize_any_from(&bytes) else {
            panic!("not an object");
        };
        let size = offer
            .properties
            .iter()
            .find(|p| p.key == pipewire::spa::param::format::FormatProperties::VideoSize.as_raw())
            .expect("a size");
        let Value::Choice(ChoiceValue::Rectangle(Choice(_, ChoiceEnum::Range { min, max, .. }))) =
            &size.value
        else {
            panic!("a range of sizes: {:?}", size.value);
        };
        for (width, height) in [(5120, 1440), (7680, 4320), (11520, 2160), (640, 480)] {
            assert!(
                (min.width..=max.width).contains(&width)
                    && (min.height..=max.height).contains(&height),
                "{width}x{height} is not offered"
            );
        }
    }

    #[test]
    fn a_refused_token_is_asked_once_more_without_it() {
        let again = Ask::Again("t1".into());
        assert_eq!(after_refusal(&again, "Start: gone"), Some(Ask::Fresh));
        assert_eq!(
            after_refusal(&Ask::Fresh, "Start: gone"),
            None,
            "a fresh refusal is the answer"
        );
    }

    /// FV-5: closing the dialog is an answer, not a failure: not asked a second time, and in
    /// the one text the page says nothing about.
    #[test]
    fn a_closed_dialog_is_not_asked_again() {
        use ashpd::desktop::ResponseError;
        let closed = portal_error("Start", ashpd::Error::Response(ResponseError::Cancelled));
        assert_eq!(closed, CHOICE_CANCELLED);
        assert_eq!(after_refusal(&Ask::Again("t1".into()), &closed), None);
        assert_eq!(after_refusal(&Ask::Fresh, &closed), None);
        let failed = portal_error("Start", ashpd::Error::Response(ResponseError::Other));
        assert_ne!(failed, CHOICE_CANCELLED);
    }

    #[test]
    fn a_missing_portal_says_what_to_install() {
        for text in [
            "ZBus Error: org.freedesktop.DBus.Error.ServiceUnknown: The name is not activatable",
            "ZBus Error: org.freedesktop.DBus.Error.UnknownMethod: No such interface \
             \u{201c}org.freedesktop.portal.ScreenCast\u{201d} on object",
            "A portal frontend implementing `org.freedesktop.portal.ScreenCast` was not found",
        ] {
            assert!(portal_words("CreateSession", text).contains("Install xdg-desktop-portal"));
        }
        assert!(portal_words("Start", "IO: broken pipe").contains("broken pipe"));
    }

    #[test]
    fn the_stored_token_follows_every_start() {
        let again = Ask::Again("t1".into());
        // Each start brings a new one, whatever was asked
        assert_eq!(
            token_change(&Ask::Fresh, false, Some("t2".into())),
            Some(Some("t2".into()))
        );
        assert_eq!(
            token_change(&again, true, Some("t3".into())),
            Some(Some("t3".into()))
        );
        // Refused, and the fresh ask kept nothing (a portal before version 4): forgotten
        assert_eq!(token_change(&Ask::Fresh, true, None), Some(None));
        assert_eq!(token_change(&again, false, None), Some(None));
        // A fresh share on a portal that keeps nothing leaves the store alone
        assert_eq!(token_change(&Ask::Fresh, false, None), None);
    }
}
