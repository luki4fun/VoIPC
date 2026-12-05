//! Screen shares: starting, stopping and watching one, keyframes for viewers, and what a
//! sharer's leaving ends.

use super::*;
use voipc_protocol::types::UserId;
use voipc_protocol::types::VideoCodec;

/// Handle a screen share start request.
pub(super) async fn handle_start_screen_share(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    resolution: u16,
    codec: VideoCodec,
    tx: &ControlTx,
) -> Result<()> {
    let channel_id = state
        .sessions
        .get(&session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

    match state
        .start_screen_share(user_id, session_id, channel_id, codec, resolution)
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
            for (_, viewer_sid) in &viewer_sessions {
                if let Some(session) = state.sessions.get(viewer_sid) {
                    let _ = send_msg(
                        &session.control_tx,
                        &ServerMessage::StoppedWatchingScreenShare {
                            reason: "sharer_stopped".into(),
                        },
                    );
                }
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

/// Handle a request to watch a screen share.
pub(super) async fn handle_watch_screen_share(
    state: &Arc<ServerState>,
    viewer_user_id: UserId,
    viewer_session_id: SessionId,
    sharer_user_id: UserId,
    tx: &ControlTx,
) -> Result<()> {
    let channel_id = state
        .sessions
        .get(&viewer_session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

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
            // Confirm to viewer, with the codec its decoder needs
            let _ = send_msg(
                tx,
                &ServerMessage::WatchingScreenShare {
                    sharer_user_id,
                    codec: watched.codec,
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
            // one. Capped per share like viewer requests (a burst of joiners is one
            // IDR per second, not one each). Not for a share's first viewer: its
            // sharer starts encoding for it, and the first frame is a keyframe by
            // rule; asked too, it was a second one (FA-3 F2). The guard is dropped
            // before awaiting.
            let sharer = (!watched.first_viewer)
                .then(|| state.sessions.get_mut(&watched.sharer_sid))
                .flatten()
                .and_then(|mut session| {
                    let want_keyframe = session.keyframe_relay_rate.try_consume();
                    want_keyframe.then(|| session.control_tx.clone())
                });
            if let Some(sharer_tx) = sharer {
                let _ = send_msg(&sharer_tx, &ServerMessage::KeyframeRequested);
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

/// Handle a stop watching request.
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

    match state
        .stop_watching_screen_share(viewer_user_id, viewer_session_id, channel_id)
        .await
    {
        // The sharer was told the new count by the state (`ShareNews`)
        Ok(_) => {
            // Confirm to viewer
            let _ = send_msg(
                tx,
                &ServerMessage::StoppedWatchingScreenShare {
                    reason: "requested".into(),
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

/// Handle a keyframe request — relay to the sharer, at most ~1/s per share
/// however many viewers ask (each relayed request forces an IDR).
pub(super) async fn handle_request_keyframe(
    state: &Arc<ServerState>,
    sharer_user_id: UserId,
) -> Result<()> {
    let Some(sharer_sid) = state
        .sessions
        .contains_key(&sharer_user_id)
        .then_some(sharer_user_id)
    else {
        return Ok(());
    };
    state.relay_keyframe_request(sharer_sid);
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
    for viewer_sid in &cleanup.viewers_to_notify_stopped {
        if let Some(session) = state.sessions.get(viewer_sid) {
            let _ = send_msg(
                &session.control_tx,
                &ServerMessage::StoppedWatchingScreenShare {
                    reason: "sharer_left".into(),
                },
            );
        }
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
    codec: VideoCodec,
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
        return Ok(());
    }
    let clamped_resolution = resolution.clamp(240, 4320);
    handle_start_screen_share(state, user_id, session_id, clamped_resolution, codec, tx).await?;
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
    if !may_change_state(state, session_id, user_id) {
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
    // share may ask, and the relay is capped per share (not per
    // viewer, see handle_request_keyframe). Dropped silently: the
    // client re-requests within a second anyway.
    let watching = state
        .sessions
        .get(&session_id)
        .map(|s| s.watching_screenshare == Some(sharer_user_id))
        .unwrap_or(false);
    if watching {
        handle_request_keyframe(state, sharer_user_id).await?;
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
