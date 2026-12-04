//! Screen sharing on this connection: the share we watch (whose, from where) and what viewers say
//! of ours (keyframes asked for, losses).

use super::*;
use voipc_protocol::types::EdgeView;
use voipc_protocol::types::UserId;
use voipc_protocol::types::VideoCodec;

/// `ServerMessage::VideoLossReported`.
pub(super) fn on_video_loss_reported(
    cx: &ConnCtx,
    viewer_user_id: UserId,
    frames_dropped: u32,
    frames_received: u32,
) {
    let share_loss_ms = &cx.share_loss_ms;
    let share_loss_tally = &cx.share_loss_tally;
    let share_viewers: &AtomicU32 = &cx.share_viewers;
    // A viewer lost frames. Only a majority of the current viewers
    // steps the encoder down (screenshare::FrameProcessor::adapt) — one
    // viewer on a bad link is that viewer's problem, not the share's.
    if frames_dropped > 0 {
        let now = screenshare::epoch_ms();
        let mut tally = share_loss_tally
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        tally.reports.insert(viewer_user_id, now);
        tally
            .reports
            .retain(|_, at| now.saturating_sub(*at) < LOSS_REPORT_TTL_MS);
        let (reporters, viewers) = (tally.reports.len(), share_viewers.load(Ordering::Relaxed));
        drop(tally);
        if majority_reached(reporters, viewers) {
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
) {
    let app_handle = &cx.app;
    let watching_codec = &cx.watching_codec;
    let edge_cmd = &cx.edge_cmd;
    let server: &str = &cx.server;
    // A watch starts over the session. When the relay puts us on an edge its
    // `WatchAt` follows at once, a watch of the same share again included (it
    // revoked the old ticket for a new one).
    let _ = edge_cmd.send(EdgeCmd::Close).await;
    // Before the first fragment arrives: the decode task builds its
    // decoder from this and rebuilds it when the value changes.
    watching_codec.store(codec as u8, Ordering::Relaxed);
    // A codec the WebView decodes goes to it from the first frame (view_queue.rs)
    let gen = crate::view_queue::watch(codec);
    emit_server(
        app_handle,
        server,
        "watching-screenshare",
        serde_json::json!({
            "sharer_user_id": sharer_user_id,
            "codec": format!("{codec:?}"),
            "view": if gen.is_some() { "webview" } else { "native" },
            "gen": gen.unwrap_or(0),
        }),
    );
}

/// `ServerMessage::StoppedWatchingScreenShare`.
pub(super) async fn on_stopped_watching_screen_share(cx: &ConnCtx, reason: String) {
    let app_handle = &cx.app;
    let edge_cmd = &cx.edge_cmd;
    let server: &str = &cx.server;
    let _ = edge_cmd.send(EdgeCmd::Close).await;
    crate::view_queue::native();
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
    let share_viewers: &AtomicU32 = &cx.share_viewers;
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
    // A viewer needs an IDR now: the capture loop reads the flag
    if let Some(c) = app_handle
        .state::<AppState>()
        .connections
        .read()
        .await
        .get(server)
    {
        c.keyframe_requested.store(true, Ordering::Relaxed);
    }
}

/// `ServerMessage::WatchAt`.
pub(super) async fn on_watch_at(
    cx: &ConnCtx,
    sharer_user_id: UserId,
    placement: u64,
    edge: Option<EdgeView>,
) {
    let watching_user_id_shared = &cx.watching_user_id;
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
    let share_loss_ms = &cx.share_loss_ms;
    // In place of each viewer's report past 8 viewers: the same majority, counted
    // by the relay
    if loss_summary_steps_down(reporters, viewers, share_loss_ms, screenshare::epoch_ms()) {
        info!(reporters, viewers, "most viewers report frame loss");
    }
}
