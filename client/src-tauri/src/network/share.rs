//! Screen sharing on this connection: the share we watch (whose, from where, and the page's
//! commands to watch, stop, pop out or change its decoder) and what viewers say of ours
//! (keyframes asked for, losses). Our own share's commands are screenshare/control.rs.
//!
//! A watch starts when the relay confirms it (`WatchingScreenShare`): asking changes nothing
//! here, so a refused one leaves the share watched before as it is. The browser's
//! share-watch.ts does the same.

use super::*;
use crate::app_state::{voice, AppState, ShareHandles};
use crate::screenshare;
use crate::screenshare::control::end_share;
use std::sync::atomic::Ordering;
use tauri::State;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::EdgeView;
use voipc_protocol::types::UserId;
use voipc_protocol::types::VideoCodec;

#[cfg(test)]
mod tests;

/// Whose share's frames and sound are taken: the one we watch, as the relay confirmed it, and the
/// one asked for, whose first keyframe can come before that. Anyone else's in the room opens here
/// just as well, and showed under the name of the one watched. The browser's share-watch.ts and
/// the edge's `sent_by` go by the same.
#[derive(Clone)]
pub(crate) struct WatchedIds {
    pub(super) watching: Arc<AtomicU32>,
    asked: Arc<AtomicU32>,
}

impl WatchedIds {
    pub(super) fn of(screen: &ShareHandles) -> Self {
        Self {
            watching: screen.watching_user_id.clone(),
            asked: screen.watch_asked.clone(),
        }
    }

    pub(super) fn takes(&self, sender: UserId) -> bool {
        sender != 0
            && (sender == self.watching.load(Ordering::Relaxed)
                || sender == self.asked.load(Ordering::Relaxed))
    }

    /// The one watched and nobody asked for, for a receive task run with no connection around it.
    #[cfg(test)]
    pub(super) fn only(watching: Arc<AtomicU32>) -> Self {
        Self {
            watching,
            asked: Arc::default(),
        }
    }
}

/// Ask the relay for a share.
async fn ask_watch(
    tcp_tx: &ControlTx,
    screen: &ShareHandles,
    sharer_user_id: UserId,
) -> Result<(), String> {
    screen.watch_wanted.store(true, Ordering::SeqCst);
    screen.watch_asked.store(sharer_user_id, Ordering::SeqCst);
    send_tcp_message(
        tcp_tx,
        // Nothing said of our decoders: no sharer picks AV1 yet, and l4f-video has none
        &ClientMessage::WatchScreenShare {
            sharer_user_id,
            decodes: 0,
        },
    )
    .await
}

/// The relay confirmed a watch: this share is the one watched from here on, with stats of its
/// own. False when it was stopped, or the call left, while the ask was out: the relay is told
/// to stop it, and nothing starts.
async fn watch_confirmed(
    tcp_tx: &ControlTx,
    screen: &ShareHandles,
    sharer_user_id: UserId,
    codec: VideoCodec,
) -> bool {
    // Before the first fragment arrives: the decode task builds its
    // decoder from this and rebuilds it when the value changes.
    screen.watching_codec.store(codec as u8, Ordering::Relaxed);
    screen.video_frames_received.store(0, Ordering::Relaxed);
    screen.video_frames_dropped.store(0, Ordering::Relaxed);
    screen.video_bytes_received.store(0, Ordering::Relaxed);
    screen.video_resolution.store(0, Ordering::Relaxed);
    // The id first, then the flag, as `stop_watch` goes the other way round: a Stop on another
    // task at this moment sees the id, or its flag is seen here
    screen
        .watching_user_id
        .store(sharer_user_id, Ordering::SeqCst);
    if screen.watch_wanted.load(Ordering::SeqCst) {
        return true;
    }
    stop_watch(tcp_tx, screen).await;
    false
}

/// Stop what we watch, and an ask still out; the relay is told only of a watch there was.
/// Whether there was one.
pub(super) async fn stop_watch(tcp_tx: &ControlTx, screen: &ShareHandles) -> bool {
    screen.watch_wanted.store(false, Ordering::SeqCst);
    screen.watch_asked.store(0, Ordering::SeqCst);
    let was = watch_ended(screen);
    if was {
        let _ = send_tcp_message(tcp_tx, &ClientMessage::StopWatchingScreenShare).await;
    }
    was
}

/// The watch is over here, whoever ended it. Whether there was one.
pub(super) fn watch_ended(screen: &ShareHandles) -> bool {
    let watched = screen.watching_user_id.swap(0, Ordering::SeqCst);
    let was = watched != 0;
    if was {
        // An ask still out for another share stays
        ask_over(screen, watched);
        screen.watches_ended.fetch_add(1, Ordering::SeqCst);
        crate::view_queue::native();
    }
    was
}

/// `ServerMessage::WatchRefused`: nothing more is taken of the share asked for. The one watched
/// before stays watched, and the page is told by `passthrough`.
pub(super) fn ask_over(screen: &ShareHandles, sharer_user_id: UserId) {
    let _ =
        screen
            .watch_asked
            .compare_exchange(sharer_user_id, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// Our share and what we watch end with the room they belonged to: a move the relay confirmed,
/// the call left, or voice gone to another server. A join only asked for ends neither: the relay
/// may refuse it. The relay is told of both, for one that did not end them itself. Whether there
/// was either.
pub(super) async fn leave_shares(c: &mut ActiveConnection) -> bool {
    // Its capture stops on its flag by itself: nobody here may wait for it
    let shared = end_share(c).is_some();
    if shared {
        let _ = send_tcp_message(&c.tcp_tx, &ClientMessage::StopScreenShare).await;
    }
    stop_watch(&c.tcp_tx, &c.screen).await || shared
}

/// `ServerMessage::VideoLossReported`.
pub(super) fn on_video_loss_reported(
    cx: &ConnCtx,
    viewer_user_id: UserId,
    frames_dropped: u32,
    frames_received: u32,
) {
    let share_loss_ms = &cx.screen.loss_ms;
    let share_loss_tally = &cx.screen.loss_tally;
    let share_viewers: &AtomicU32 = &cx.screen.viewers;
    // A viewer lost frames. Only a strict majority of the current viewers steps the encoder
    // down (voipc_share::sender::FrameProcessor::adapt): one viewer on a bad link is that
    // viewer's problem, not the share's; a single viewer, only with the relay's link counts
    // behind it (`reports_step_down`)
    if frames_dropped > 0 {
        let now = screenshare::epoch_ms();
        // Any viewer's loss: the share's sound repeats each packet for a while (row 5.4)
        cx.screen.sound_loss_ms.store(now, Ordering::Relaxed);
        let mut tally = share_loss_tally
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        tally.reports.insert(viewer_user_id, now);
        tally
            .reports
            .retain(|_, at| now.saturating_sub(*at) < LOSS_REPORT_TTL_MS);
        let (reporters, viewers) = (tally.reports.len(), share_viewers.load(Ordering::Relaxed));
        drop(tally);
        let counts_links = cx.tcp_tx.proto() >= LINK_COUNTS_PROTOCOL;
        let link_said =
            now.saturating_sub(cx.screen.link_ms.load(Ordering::Relaxed)) < LOSS_REPORT_TTL_MS;
        if reports_step_down(reporters, viewers, counts_links, link_said) {
            share_loss_ms.store(now, Ordering::Relaxed);
        }
        info!(
            viewer_user_id,
            frames_dropped, frames_received, reporters, viewers, "viewer reported frame loss"
        );
    }
}

/// `ServerMessage::WatchingScreenShare`.
pub(super) async fn on_watching_screen_share(
    cx: &ConnCtx,
    sharer_user_id: UserId,
    codec: VideoCodec,
    same_clock: bool,
) {
    let app_handle = &cx.app;
    let edge_cmd = &cx.edge_cmd;
    let server: &str = &cx.server;
    // A watch starts over the session. When the relay puts us on an edge its
    // `WatchAt` follows at once, a watch of the same share again included (it
    // revoked the old ticket for a new one).
    let _ = edge_cmd.send(EdgeCmd::Close).await;
    if !watch_confirmed(&cx.tcp_tx, &cx.screen, sharer_user_id, codec).await {
        return;
    }
    // A codec the WebView decodes goes to it from the first frame (view_queue.rs)
    let gen = crate::view_queue::watch(crate::view_queue::Watch {
        sharer: sharer_user_id,
        codec,
        same_clock,
    });
    emit_server(
        app_handle,
        server,
        "watching-screenshare",
        serde_json::json!({
            "sharer_user_id": sharer_user_id,
            "codec": format!("{codec:?}"),
            "view": if gen.is_some() { "webview" } else { "native" },
            "gen": gen.unwrap_or(0),
            // The sharer stamps sound and picture on one clock (protocol 28): the WebView
            // viewer holds the picture to the share's sound (row 5.6, native-view.ts)
            "same_clock": same_clock,
        }),
    );
}

/// `ServerMessage::StoppedWatchingScreenShare`.
pub(super) async fn on_stopped_watching_screen_share(cx: &ConnCtx, reason: String) {
    let app_handle = &cx.app;
    let edge_cmd = &cx.edge_cmd;
    let server: &str = &cx.server;
    let _ = edge_cmd.send(EdgeCmd::Close).await;
    watch_ended(&cx.screen);
    emit_server(
        app_handle,
        server,
        "stopped-watching-screenshare",
        serde_json::json!({"reason": reason}),
    );
}

/// `ServerMessage::ViewerCountChanged`.
pub(super) fn on_viewer_count_changed(cx: &ConnCtx, viewer_count: u32) {
    let app_handle = &cx.app;
    let share_viewers: &AtomicU32 = &cx.screen.viewers;
    let server: &str = &cx.server;
    share_viewers.store(viewer_count, Ordering::Relaxed);
    emit_server(
        app_handle,
        server,
        "viewer-count-changed",
        serde_json::json!({"viewer_count": viewer_count}),
    );
}

/// `ServerMessage::KeyframeRequested`.
pub(super) async fn on_keyframe_requested(cx: &ConnCtx) {
    let app_handle = &cx.app;
    let server: &str = &cx.server;
    // A viewer needs an IDR now: the capture loop takes the count (voipc_share::keys::Keys)
    if let Some(c) = app_handle
        .state::<AppState>()
        .connections
        .read()
        .await
        .get(server)
    {
        c.screen.keyframe_requests.fetch_add(1, Ordering::Relaxed);
    }
}

/// `ServerMessage::WatchAt`.
pub(super) async fn on_watch_at(
    cx: &ConnCtx,
    sharer_user_id: UserId,
    placement: u64,
    edge: Option<EdgeView>,
) {
    let watching_user_id_shared = &cx.screen.watching_user_id;
    let edge_cmd = &cx.edge_cmd;
    // Only for the share we watch: an edge is dialled for nothing else
    if watching_user_id_shared.load(Ordering::Relaxed) != sharer_user_id {
        debug!(sharer_user_id, "WatchAt for a share not watched, ignoring");
    } else {
        let cmd = match edge {
            Some(view) => EdgeCmd::Open {
                sharer: sharer_user_id,
                placement,
                view,
            },
            None => EdgeCmd::Close,
        };
        let _ = edge_cmd.send(cmd).await;
    }
}

/// `ServerMessage::VideoLossSummary`.
pub(super) fn on_video_loss_summary(cx: &ConnCtx, reporters: u32, viewers: u32) {
    let share_loss_ms = &cx.screen.loss_ms;
    if reporters > 0 {
        // Some viewer lost frames: the share's sound repeats each packet (row 5.4)
        cx.screen
            .sound_loss_ms
            .store(screenshare::epoch_ms(), Ordering::Relaxed);
    }
    // In place of each viewer's report past 8 viewers: the same majority, counted
    // by the relay
    if loss_summary_steps_down(reporters, viewers, share_loss_ms, screenshare::epoch_ms()) {
        info!(reporters, viewers, "most viewers report frame loss");
    }
}

/// The protocol whose relays count our viewers' links (`ShareLinkSummary`, 1.16).
const LINK_COUNTS_PROTOCOL: u32 = 28;

/// `ServerMessage::ShareLinkSummary`.
pub(super) fn on_share_link_summary(cx: &ConnCtx, viewers: u32, dropped: u32, behind: u32) {
    // Most viewers dropped for or behind: the share's rate on their downlinks
    if link_summary_steps_down(
        viewers,
        dropped,
        behind,
        &cx.screen.loss_ms,
        &cx.screen.link_ms,
        screenshare::epoch_ms(),
    ) {
        info!(viewers, dropped, behind, "most viewers' links are full");
    }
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
            c.screen
                .video_resolution
                .store(report.resolution, Ordering::Relaxed);
        }
    }
    // Camera tiles give way while the share is drawn behind what reaches the page (rule 6)
    super::camera_view::share_first::share_drew(report.arrived, report.drawn);
    crate::view_timing::view(report);
    Ok(())
}

/// Whether this host's WebView decodes watched streams itself (view_queue.rs `host_decodes`):
/// the page probes its decoders only where it does.
#[tauri::command]
pub async fn view_decoder_wanted() -> bool {
    crate::view_queue::host_decodes()
}

/// The share codecs this WebView decodes itself (1.13 Android, 1.17 the desktop where its host
/// rule says so): a watch of one of them comes to it over `voipcframe` (view_queue.rs) instead
/// of the native decoder.
#[tauri::command]
pub async fn set_view_decoder(codecs: Vec<String>) {
    crate::view_queue::offer(&codecs);
}

/// The share's pop-out draws the watched share from now on: what its WebView pulls and holds
/// the picture to, under a generation of its own that ends the main window's pulls; null while
/// the native decoder shows the share (its JPEG pictures go to the pop-out then).
#[tauri::command]
pub async fn take_share_view() -> Option<serde_json::Value> {
    let (gen, w) = crate::view_queue::handover()?;
    Some(serde_json::json!({
        "sharer_user_id": w.sharer,
        "codec": format!("{:?}", w.codec),
        "gen": gen,
        "same_clock": w.same_clock,
    }))
}

/// The WebView cannot show the share it was handed: the native decoder takes it over from
/// its next keyframe.
#[tauri::command]
pub async fn view_fallback() {
    crate::view_queue::native();
}

/// Ask to watch another user's screen share (`on_watching_screen_share` starts it).
#[tauri::command]
pub async fn watch_screen_share(
    state: State<'_, AppState>,
    sharer_user_id: u32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let c = voice(&state, &conns)?;
    ask_watch(&c.tcp_tx, &c.screen, sharer_user_id).await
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

/// Stop watching the current screen share; not watching, it only takes back an ask still out.
#[tauri::command]
pub async fn stop_watching_screen_share(state: State<'_, AppState>) -> Result<(), String> {
    let conns = state.connections.read().await;
    let c = voice(&state, &conns)?;
    stop_watch(&c.tcp_tx, &c.screen).await;
    Ok(())
}
