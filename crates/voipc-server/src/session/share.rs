//! Screen shares: starting, stopping and watching one, keyframes for viewers, and what a
//! sharer's leaving ends.

use super::*;
use crate::state::ShareFormat;
use voipc_protocol::types::UserId;

/// Handle a screen share start request.
pub(super) async fn handle_start_screen_share(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    resolution: u16,
    format: ShareFormat,
    tx: &ControlTx,
) -> Result<()> {
    let channel_id = state
        .sessions
        .get(&session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

    match state
        .start_screen_share(user_id, session_id, channel_id, format, resolution)
        .await
    {
        Ok(member_sessions) => {
            let (real, alias) = state.names_of_in(channel_id, user_id).await;

            // Broadcast to all channel members (including sender for confirmation),
            // each under the name they may see
            for sid in &member_sessions {
                if let Some(session) = state.sessions.get(sid) {
                    let msg = ServerMessage::ScreenShareStarted {
                        user_id,
                        username: crate::state::pick_name(&real, &alias, session.is_admin),
                        resolution,
                    };
                    let _ = send_msg(&session.control_tx, &msg);
                }
            }
            // Also send to the sharer themselves, under their own name here
            let _ = send_msg(
                tx,
                &ServerMessage::ScreenShareStarted {
                    user_id,
                    username: crate::state::pick_name(&real, &alias, state.is_admin(session_id)),
                    resolution,
                },
            );
        }
        Err(e) => {
            let _ = send_msg(
                tx,
                &ServerMessage::ScreenShareError {
                    reason: e.to_string(),
                },
            );
        }
    }
    Ok(())
}

/// Tells a viewer of a share that it ended (`ended`). Not one that watches another by now (its
/// own message may be handled between the share's end and this): `ended` names no sharer, and
/// would end that watch in the app.
pub(super) fn tell_watch_ended(state: &ServerState, viewer: SessionId, ended: &ServerMessage) {
    if let Some(session) = state.sessions.get(&viewer) {
        if session.watching_screenshare.is_none() {
            let _ = send_msg(&session.control_tx, ended);
        }
    }
}

/// Handle a screen share stop request.
pub(crate) async fn handle_stop_screen_share(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    tx: &ControlTx,
) -> Result<()> {
    let channel_id = state
        .sessions
        .get(&session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

    match state
        .stop_screen_share(user_id, session_id, channel_id)
        .await
    {
        Ok((viewer_sessions, member_sessions)) => {
            // Notify each viewer that their watch stopped
            let ended = ServerMessage::StoppedWatchingScreenShare {
                reason: "sharer_stopped".into(),
            };
            for (_, viewer_sid) in &viewer_sessions {
                tell_watch_ended(state, *viewer_sid, &ended);
            }

            // Broadcast ScreenShareStopped to all channel members
            let msg = ServerMessage::ScreenShareStopped { user_id };
            for sid in &member_sessions {
                if let Some(session) = state.sessions.get(sid) {
                    let _ = send_msg(&session.control_tx, &msg);
                }
            }
            let _ = send_msg(tx, &msg);
        }
        Err(e) => {
            let _ = send_msg(
                tx,
                &ServerMessage::ScreenShareError {
                    reason: e.to_string(),
                },
            );
        }
    }
    Ok(())
}

/// A `WatchScreenShare` past `share_watch_rate`.
const WATCHED_TOO_OFTEN: &str = "You are switching between shares too fast. Try again in a moment.";

/// Handle a request to watch a screen share.
pub(super) async fn handle_watch_screen_share(
    state: &Arc<ServerState>,
    viewer_user_id: UserId,
    viewer_session_id: SessionId,
    sharer_user_id: UserId,
    tx: &ControlTx,
) -> Result<()> {
    let (within, channel_id) = state
        .sessions
        .get_mut(&viewer_session_id)
        .map_or((false, 0), |mut s| {
            (s.share_watch_rate.try_consume(), s.channel_id)
        });
    if !within {
        state.limits.count("share watch", "over rate");
        let _ = send_msg(
            tx,
            &ServerMessage::WatchRefused {
                sharer_user_id,
                reason: WATCHED_TOO_OFTEN.into(),
            },
        );
        return Ok(());
    }

    match state
        .watch_screen_share(
            viewer_user_id,
            viewer_session_id,
            sharer_user_id,
            channel_id,
        )
        .await
    {
        // The sharer, and the one of a share this viewer left for it, were told the new
        // counts by the state (`ShareNews`)
        Ok(watched) => {
            // Confirm to viewer, with the codec its decoder needs and the sharer's clock
            let _ = send_msg(
                tx,
                &ServerMessage::WatchingScreenShare {
                    sharer_user_id,
                    codec: watched.codec,
                    same_clock: watched.same_clock,
                },
            );
            // On an edge: where, with its ticket. The edge asks for the keyframe once the
            // viewer is there.
            if let Some((placement, view)) = watched.edge {
                let _ = send_msg(
                    tx,
                    &ServerMessage::WatchAt {
                        sharer_user_id,
                        placement,
                        edge: Some(view),
                    },
                );
                return Ok(());
            }

            // Get the newcomer a keyframe: it would otherwise wait for the periodic
            // one. As the viewer's own ask (its own, coming right after, is then within
            // its gap: one keyframe for both), and capped per share (a burst of joiners
            // is one IDR per second, not one each). Not for a share's first viewer: its
            // sharer starts encoding for it, and the first frame is a keyframe by
            // rule; asked too, it was a second one (FA-3 F2).
            if !watched.first_viewer {
                state.viewer_keyframe_request(viewer_session_id, watched.sharer_sid);
            }
        }
        // Its own message: an app read `ScreenShareError` as its own share failing
        Err(e) => {
            let _ = send_msg(
                tx,
                &ServerMessage::WatchRefused {
                    sharer_user_id,
                    reason: e.to_string(),
                },
            );
        }
    }
    Ok(())
}

/// Handle a stop watching request. Answered as the watch's end also with nothing watched, or a
/// share that is gone: what was asked for holds, and `ScreenShareError` ends the viewer's own
/// share in apps before 1.18.0-rc.3.
pub(super) async fn handle_stop_watching(
    state: &Arc<ServerState>,
    viewer_user_id: UserId,
    viewer_session_id: SessionId,
    tx: &ControlTx,
) -> Result<()> {
    let channel_id = state
        .sessions
        .get(&viewer_session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

    // The sharer was told the new count by the state (`ShareNews`)
    if let Err(e) = state
        .stop_watching_screen_share(viewer_user_id, viewer_session_id, channel_id)
        .await
    {
        debug!(viewer_user_id, "a stop with nothing to stop: {e}");
    }
    let _ = send_msg(
        tx,
        &ServerMessage::StoppedWatchingScreenShare {
            reason: "requested".into(),
        },
    );
    Ok(())
}

/// Handle a keyframe request — relay to the sharer, at most one per 2 s for this viewer
/// while its path has room and one per 4-16 s while it cannot carry the share (`video_link`),
/// and ~1/s per share however many viewers ask (each relayed request forces an IDR that every
/// viewer is sent).
pub(super) async fn handle_request_keyframe(
    state: &Arc<ServerState>,
    viewer_session_id: SessionId,
    sharer_user_id: UserId,
) -> Result<()> {
    let Some(sharer_sid) = state
        .sessions
        .contains_key(&sharer_user_id)
        .then_some(sharer_user_id)
    else {
        return Ok(());
    };
    state.viewer_keyframe_request(viewer_session_id, sharer_sid);
    Ok(())
}

/// Tear down a user's screen-share state in `channel_id` (their own share
/// and/or the share they were watching) and notify everyone affected.
/// Used by every path that removes a user from a channel: leave, kick,
/// disconnect.
pub(crate) async fn cleanup_and_notify_screen_shares(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
) {
    let cleanup = state
        .cleanup_screen_shares_for_user(user_id, session_id, channel_id)
        .await;

    // Notify viewers that the share stopped
    let ended = ServerMessage::StoppedWatchingScreenShare {
        reason: "sharer_left".into(),
    };
    for viewer_sid in &cleanup.viewers_to_notify_stopped {
        tell_watch_ended(state, *viewer_sid, &ended);
    }

    // Broadcast ScreenShareStopped to the channel
    if let Some(sharer_uid) = cleanup.stopped_sharer_user_id {
        let msg = ServerMessage::ScreenShareStopped {
            user_id: sharer_uid,
        };
        for &sid in &cleanup.channel_member_sessions {
            if let Some(session) = state.sessions.get(&sid) {
                let _ = send_msg(&session.control_tx, &msg);
            }
        }
    }
    // The sharer of what the user watched was told the new count by the state (`ShareNews`)
}

/// `ClientMessage::StartScreenShare`.
pub(super) async fn on_start_screen_share(
    cx: &Cx<'_>,
    resolution: u16,
    format: ShareFormat,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    // Starting and stopping each tell a whole channel, so they cost
    // what the other "something about me changed" messages cost.
    if !may_change_state(state, session_id, user_id) {
        // Said, or the app goes on as if it shared
        let reason = "starting and stopping too fast, try again in a few seconds".into();
        let _ = send_msg(tx, &ServerMessage::ScreenShareError { reason });
        return Ok(());
    }
    let clamped_resolution = resolution.clamp(240, 4320);
    handle_start_screen_share(state, user_id, session_id, clamped_resolution, format, tx).await?;
    Ok(())
}

/// `ClientMessage::StopScreenShare`.
pub(super) async fn on_stop_screen_share(cx: &Cx<'_>) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    // The end of a share is never dropped: the relay would keep a share the app has ended, and
    // refuse its next start. Only a stop with nothing shared costs a change
    let sharing = state
        .sessions
        .get(&session_id)
        .is_some_and(|s| s.is_screen_sharing);
    if !sharing && !may_change_state(state, session_id, user_id) {
        return Ok(());
    }
    handle_stop_screen_share(state, user_id, session_id, tx).await?;
    Ok(())
}

/// `ClientMessage::RequestKeyframe`.
pub(super) async fn on_request_keyframe(cx: &Cx<'_>, sharer_user_id: UserId) -> Result<()> {
    let Cx {
        state, session_id, ..
    } = *cx;
    // Forcing IDRs is expensive for the sharer — only viewers of that
    // share may ask, and the relay caps each viewer and the share (see
    // handle_request_keyframe). Dropped silently: the client re-requests
    // within a second anyway.
    let watching = state
        .sessions
        .get(&session_id)
        .map(|s| s.watching_screenshare == Some(sharer_user_id))
        .unwrap_or(false);
    if watching {
        handle_request_keyframe(state, session_id, sharer_user_id).await?;
    }
    Ok(())
}

/// `ClientMessage::VideoLossReport`.
pub(super) fn on_video_loss_report(
    cx: &Cx<'_>,
    sharer_user_id: UserId,
    frames_dropped: u32,
    frames_received: u32,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    // Relayed to the sharer, which lowers its bitrate/fps; past 8 viewers
    // summed up once a second (`ShareNews`). Only viewers of that share
    // may report, at most ~1/s each.
    let allowed = state
        .sessions
        .get_mut(&session_id)
        .map(|mut s| {
            s.watching_screenshare == Some(sharer_user_id) && s.loss_report_rate.try_consume()
        })
        .unwrap_or(false);
    if allowed {
        state.loss_reported(sharer_user_id, user_id, frames_dropped, frames_received);
    }
    Ok(())
}

/// `ClientMessage::EdgeFailed`.
pub(super) async fn on_edge_failed(
    cx: &Cx<'_>,
    sharer_user_id: UserId,
    placement: u64,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    // Only a viewer of that share, at most one in 2 s; the state checks the rest
    // (its placement, the share's own silence) and moves it
    let watching = state.sessions.get_mut(&session_id).map(|mut s| {
        (
            s.watching_screenshare == Some(sharer_user_id),
            s.channel_id,
            s.edge_failed_rate.try_consume(),
        )
    });
    match watching {
        Some((true, channel_id, true)) => {
            state
                .edge_failed(user_id, sharer_user_id, placement, channel_id)
                .await;
        }
        Some((true, _, false)) => state.limits.count("edge failed", "over rate"),
        _ => {}
    }
    Ok(())
}
