//! A member's camera messages (protocol 28, 1.17): its own camera on and off, the cameras it
//! watches, keyframe asks and loss reports for them; and the words the relay sends when it
//! ends a camera (its channel's option, its sender's gate or restriction, a move, a
//! disconnect). Who may, and what each costs, is `state::camera`'s.

use super::dispatch::Cx;
use super::*;
use crate::state::CameraFormat;
use voipc_protocol::types::VideoCodec;

/// The largest set of users a `WatchCameras` is read for: far past `[media] cameras_watched`,
/// so an honest app's set is never cut, and a long one costs nothing more.
const WATCH_LIST_MAX: usize = 64;

/// Why a start over the "something about me changed" budget is refused: answered, not dropped,
/// so the app closes the camera it opened for the start.
pub(super) const TOO_FAST: &str = "Too many changes at once. Try again in a moment.";

/// `ClientMessage::StartCamera`: on in the member's channel, every member there told
/// `CameraStarted` (the sender too: its start went through), or `CameraRefused` with why.
pub(super) async fn on_start_camera(
    cx: &Cx<'_>,
    codec: VideoCodec,
    width: u16,
    height: u16,
    same_clock: bool,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
    } = *cx;
    // A start tells a whole channel, as the other "something about me changed" messages do
    if !may_change_state(state, session_id, user_id) {
        let _ = send_msg(
            tx,
            &ServerMessage::CameraRefused {
                reason: TOO_FAST.into(),
            },
        );
        return Ok(());
    }
    let channel_id = state.sessions.get(&session_id).map_or(0, |s| s.channel_id);
    let format = CameraFormat {
        codec,
        width,
        height,
        same_clock,
    };
    match state.start_camera(user_id, channel_id, format).await {
        Ok(members) => tell(state, &members, &format.started(user_id)),
        Err(reason) => {
            let _ = send_msg(
                tx,
                &ServerMessage::CameraRefused {
                    reason: reason.into(),
                },
            );
        }
    }
    Ok(())
}

/// `ClientMessage::StopCamera`: off, every member of its room told `CameraStopped`. Never over
/// a budget: a stop the relay dropped would leave the camera shown as on to the room after its
/// sender closed it. A stop follows a start, which is on the budget; one with no camera on
/// costs nothing.
pub(super) async fn on_stop_camera(cx: &Cx<'_>) -> Result<()> {
    let Cx { state, user_id, .. } = *cx;
    if state.camera_channel(user_id).is_none() {
        return Ok(());
    }
    if let Some(members) = state.stop_camera(user_id).await {
        tell(state, &members, &ServerMessage::CameraStopped { user_id });
    }
    Ok(())
}

/// `ClientMessage::WatchCameras`: the whole set the viewer shows now, capped by the relay. A
/// camera it starts watching that others watch already is asked for a keyframe on its behalf
/// (a first viewer's sender starts encoding on one).
pub(super) async fn on_watch_cameras(
    cx: &Cx<'_>,
    mut user_ids: Vec<UserId>,
    decodes: u16,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    // Each one refans the cameras it changes. Past the budget it is dropped without a word:
    // the app sends the whole set each time, so its next one puts it right
    let (allowed, channel_id) = state
        .sessions
        .get_mut(&session_id)
        .map_or((false, 0), |mut s| {
            (s.camera_watch_rate.try_consume(), s.channel_id)
        });
    if !allowed {
        state.limits.count("camera watch", "over rate");
        return Ok(());
    }
    user_ids.truncate(WATCH_LIST_MAX);
    let asks = state
        .watch_cameras(user_id, channel_id, &user_ids, decodes)
        .await;
    for camera in asks {
        state.viewer_camera_keyframe_request(session_id, camera);
    }
    Ok(())
}

/// `ClientMessage::RequestCameraKeyframe`: only a viewer of that camera, within its gap for
/// it and the camera's own budget (`state::camera`). Dropped silently otherwise: the app asks
/// again while it waits.
pub(super) fn on_request_camera_keyframe(cx: &Cx<'_>, sender: UserId) -> Result<()> {
    let watching = cx
        .state
        .sessions
        .get(&cx.session_id)
        .is_some_and(|s| s.watching_cameras.contains(&sender));
    if watching {
        cx.state
            .viewer_camera_keyframe_request(cx.session_id, sender);
    }
    Ok(())
}

/// `ClientMessage::CameraLossReport`: only a viewer of that camera, within its rate, counted
/// for the camera's sender (`CameraLinkSummary`), never passed on with who.
pub(super) fn on_camera_loss_report(
    cx: &Cx<'_>,
    sender: UserId,
    frames_dropped: u32,
    _frames_received: u32,
) -> Result<()> {
    let allowed = cx
        .state
        .sessions
        .get_mut(&cx.session_id)
        .is_some_and(|mut s| {
            s.watching_cameras.contains(&sender) && s.camera_loss_rate.try_consume()
        });
    if allowed {
        cx.state
            .camera_loss_reported(sender, cx.user_id, frames_dropped);
    }
    Ok(())
}

/// A joiner of `channel_id` hears of every camera on there, as each member heard it start.
pub(super) async fn tell_cameras_on(
    state: &Arc<ServerState>,
    channel_id: ChannelId,
    tx: &ControlTx,
) {
    if channel_id == 0 {
        return;
    }
    for msg in state.cameras_on_in(channel_id).await {
        let _ = send_msg(tx, &msg);
    }
}

/// What ends with a member leaving its room (a move, a kick, a disconnect): its camera, every
/// member there told `CameraStopped`, and its watching of every camera.
pub(crate) async fn cleanup_and_notify_cameras(state: &Arc<ServerState>, user_id: UserId) {
    if let Some(members) = state.cleanup_cameras_for_user(user_id).await {
        tell(state, &members, &ServerMessage::CameraStopped { user_id });
    }
}

/// The relay ends `user_id`'s camera, which it may no longer have on (its channel's option
/// went off, its gate lets it only listen, a restriction holds it): every member of its
/// channel told `CameraStopped`, and its sender, which closes its camera on either, why
/// (`CameraRefused`).
pub(crate) async fn end_camera(state: &Arc<ServerState>, user_id: UserId, reason: &str) {
    if state.camera_channel(user_id).is_none() {
        return;
    }
    let Some(members) = state.stop_camera(user_id).await else {
        return;
    };
    tell(state, &members, &ServerMessage::CameraStopped { user_id });
    if let Some(session) = state.sessions.get(&user_id) {
        let _ = send_msg(
            &session.control_tx,
            &ServerMessage::CameraRefused {
                reason: reason.into(),
            },
        );
    }
}

/// Every camera on in `channel_id` ends: its `cameras` option went off.
pub(crate) async fn end_cameras_in(state: &Arc<ServerState>, channel_id: ChannelId) {
    for user in state.cameras_in(channel_id).await {
        end_camera(state, user, crate::state::CAMERAS_SWITCHED_OFF).await;
    }
}

/// `msg` to each of `members`.
fn tell(state: &ServerState, members: &[SessionId], msg: &ServerMessage) {
    for sid in members {
        if let Some(session) = state.sessions.get(sid) {
            let _ = send_msg(&session.control_tx, msg);
        }
    }
}
