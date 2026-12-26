//! Changing channels: creating them, their password, proximity and options, kicking someone
//! out of one, and deleting one left empty.

use super::*;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::ChannelOptions;
use voipc_protocol::types::ProximityMode;

/// Handle a create channel request.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_create_channel(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    name: String,
    password: Option<String>,
    proximity: ProximityMode,
    anonymous: bool,
    text: bool,
    tx: &ControlTx,
) -> Result<()> {
    // Validate and sanitize name
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > state.settings.max_channel_name_len {
        channel_error(
            tx,
            format!(
                "channel name must be 1-{} characters",
                state.settings.max_channel_name_len
            ),
        )
        .await;
        return Ok(());
    }

    // One of only what draws nothing is a blank row in everyone's list (W1-36)
    if name.chars().any(bad_name_char) || !voipc_protocol::names::draws_something(&name) {
        channel_error(tx, "channel name contains invalid characters").await;
        return Ok(());
    }

    // Store password for the join call (create_channel takes ownership)
    let join_password = password.clone();

    match state
        .create_channel(name, password, proximity, anonymous, text, user_id)
        .await
    {
        Ok(info) => {
            let channel_id = info.channel_id;
            // Broadcast ChannelCreated to all users; an anonymous room names its creator to
            // them and to admins only (`channel_seen_by`)
            if info.anonymous {
                for entry in state.sessions.iter() {
                    let s = entry.value();
                    let channel = crate::state::channel_seen_as(&info, s.user_id, s.is_admin);
                    let _ = send_msg(&s.control_tx, &ServerMessage::ChannelCreated { channel });
                }
            } else {
                let msg = ServerMessage::ChannelCreated { channel: info };
                broadcast_to_all(state, &msg, None).await;
            }

            // Before the auto-join, not after it: the join below can be
            // refused — the creator is out of join budget, the password they
            // set is wrong for the channel they just made — and a channel that
            // nobody ever joined has no leave to start its timer from. It would
            // then sit in the map with no members for as long as the server
            // ran, and enough of them fill `max_channels` for everybody. A join
            // that does go through aborts this timer (`join_channel`).
            start_channel_delete_timer(state, channel_id).await;

            // Auto-join the creator into the new channel
            handle_join_channel(
                state,
                user_id,
                session_id,
                channel_id,
                join_password.as_deref(),
                tx,
            )
            .await?;
        }
        Err(e) => {
            channel_error(tx, e.to_string()).await;
        }
    }

    Ok(())
}

/// Handle a password change request from the channel creator.
pub(super) async fn handle_set_channel_password(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    password: Option<String>,
    tx: &ControlTx,
) -> Result<()> {
    // Nobody reaches into a channel they cannot see, by id either
    if !state.may_reach(session_id, channel_id).await {
        channel_error(tx, "channel does not exist").await;
        return Ok(());
    }
    let overrides = state.can(session_id, Powers::CHANNELS);
    let locks = password.is_some();
    match state
        .set_channel_password(channel_id, user_id, password, overrides)
        .await
    {
        // None: the password it already had. Re-sending the options a channel
        // has is something a client may do, and every one of those would
        // otherwise be a message to every session on the server.
        Ok(None) => {}
        Ok(Some(updated_info)) => {
            if locks {
                crate::accounts::locked_log(state, channel_id).await;
            }
            let kept = channel_updated(state, updated_info).await;
            say_if_not_kept(kept, tx).await;
            if locks {
                crate::layout::welcome_locked(state, channel_id).await;
            }
        }
        Err(e) => {
            channel_error(tx, e.to_string()).await;
        }
    }
    Ok(())
}

/// Handle a proximity-mode change from the channel creator or an admin.
pub(super) async fn handle_set_channel_proximity(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    proximity: ProximityMode,
    tx: &ControlTx,
) -> Result<()> {
    // Nobody reaches into a channel they cannot see, by id either
    if !state.may_reach(session_id, channel_id).await {
        channel_error(tx, "channel does not exist").await;
        return Ok(());
    }
    let overrides = state.can(session_id, Powers::CHANNELS);
    match state
        .set_channel_proximity(channel_id, user_id, proximity, overrides)
        .await
    {
        // None: the mode it was already in — see the password handler above.
        Ok(None) => {}
        Ok(Some(updated_info)) => {
            let kept = channel_updated(state, updated_info).await;
            say_if_not_kept(kept, tx).await;
        }
        Err(e) => {
            channel_error(tx, e.to_string()).await;
        }
    }
    Ok(())
}

/// Handle a change to the other channel options (creator or admin).
pub(super) async fn handle_set_channel_options(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    request: ChannelOptions,
    tx: &ControlTx,
) -> Result<()> {
    // Nobody reaches into a channel they cannot see, by id either
    if !state.may_reach(session_id, channel_id).await {
        channel_error(tx, "channel does not exist").await;
        return Ok(());
    }
    // Turning anonymity off shows everyone in there by their real name: an
    // unmasking, so an admin's or the channel creator's alone.
    if request.anonymous == Some(false) && !state.is_admin(session_id) {
        let unmasks = state
            .channels
            .read()
            .await
            .get(&channel_id)
            .is_some_and(|c| c.info.anonymous && c.info.created_by != Some(user_id));
        if unmasks {
            channel_error(
                tx,
                "only an admin or the channel's creator can turn anonymity off".to_string(),
            )
            .await;
            return Ok(());
        }
    }
    // A hidden member list is the admins' to see (THREAT-MODEL): switched off for a moment,
    // it would hand the list to someone standing outside, with no row in the log (W1-26)
    if request.hide_members == Some(false) && !state.is_admin(session_id) {
        let shows = state
            .channels
            .read()
            .await
            .get(&channel_id)
            .is_some_and(|c| c.info.hide_members && c.info.created_by != Some(user_id));
        if shows {
            channel_error(
                tx,
                "only an admin or the channel's creator can show its member list again".to_string(),
            )
            .await;
            return Ok(());
        }
    }
    let overrides = state.can(session_id, Powers::CHANNELS);
    match state
        .set_channel_options(channel_id, user_id, request, overrides)
        .await
    {
        Ok((updated_info, changed)) => {
            let sharing_off = !updated_info.screen_share;
            let cameras_off = !updated_info.cameras;
            // Nothing moved means nothing to tell anybody, and this one goes
            // to every session on the server: a client re-sending the options
            // a channel already has must not cost a fan-out each time.
            if changed.any {
                let kept = channel_updated(state, updated_info).await;
                say_if_not_kept(kept, tx).await;
            }

            // Switching sharing off stops the shares already running: leaving
            // them relaying would make the option a lie, and the sharer's UI
            // has no reason to keep a Stop button for a channel that forbids it.
            if sharing_off {
                let sharers: Vec<(UserId, SessionId)> = {
                    let channels = state.channels.read().await;
                    channels
                        .get(&channel_id)
                        .map(|ch| {
                            ch.screen_shares
                                .values()
                                .map(|s| (s.sharer_user_id, s.sharer_session_id))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                for (sharer_uid, sharer_sid) in sharers {
                    cleanup_and_notify_screen_shares(state, sharer_uid, sharer_sid, channel_id)
                        .await;
                    // Tell the sharer's own client to stop capturing
                    if let Some(session) = state.sessions.get(&sharer_sid) {
                        let _ = send_msg(
                            &session.control_tx,
                            &ServerMessage::ScreenShareError {
                                reason: "screen sharing was switched off in this channel".into(),
                            },
                        );
                    }
                }
            }

            // Switching cameras off ends the ones on, as for shares: each sender is told
            // why and closes its camera
            if cameras_off {
                end_cameras_in(state, channel_id).await;
            }

            // Anonymity changed the names the members go by, and their client
            // stores hold the old ones: hand each member a fresh list. Only
            // when it really flipped — this builds one roster per member and
            // re-takes the channels lock for each of them, and being asked to
            // set `anonymous` to what it already is must not cost that.
            if changed.anonymity {
                resend_user_list(state, channel_id).await;
            }
        }
        Err(e) => {
            channel_error(tx, e.to_string()).await;
        }
    }
    Ok(())
}

/// Handle a kick request from the channel creator.
pub(super) async fn handle_kick_user(
    state: &Arc<ServerState>,
    requester_id: UserId,
    requester_session_id: SessionId,
    channel_id: ChannelId,
    target_id: UserId,
    tx: &ControlTx,
) -> Result<()> {
    // Nobody reaches into a channel they cannot see, by id either
    if !state.may_reach(requester_session_id, channel_id).await {
        channel_error(tx, "channel does not exist").await;
        return Ok(());
    }
    let admin = state.is_admin(requester_session_id);
    let moderates = state.can(requester_session_id, Powers::KICK);
    // A moderator moderates people, not the ones who moderate (but still
    // has a creator's say in their own channel).
    let spared = moderates
        && !admin
        && state
            .sessions
            .get(&target_id)
            .is_some_and(|t| t.is_admin || t.is_moderator);
    let is_text = state.is_text_channel(channel_id).await;
    let (creator, channel_key, channel_name) = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .map(|c| {
            (
                c.info.created_by == Some(requester_id),
                c.gate_key.clone(),
                c.info.name.clone(),
            )
        })
        .unwrap_or_default();
    // A creator's kick in their own channel takes no privilege, whatever else they
    // hold, and leaves no row
    if moderates && !creator {
        if let Err(e) = state
            .may_kick(channel_id, requester_id, target_id, moderates, spared)
            .await
        {
            channel_error(tx, e.to_string()).await;
            return Ok(());
        }
        let (target, target_name) = modlog::target_of(state, target_id, Some(channel_id)).await;
        let row = crate::accounts::db::modlog::Entry {
            action: "channel_kick",
            target,
            target_name: &target_name,
            channel_key: &channel_key,
            channel_name: &channel_name,
            ..Default::default()
        };
        if let Err(e) = modlog::put(state, requester_session_id, row).await {
            warn!("keeping a kick: {e:#}");
            channel_error(tx, "the kick could not be kept").await;
            return Ok(());
        }
    }
    match state
        .kick_user(channel_id, requester_id, target_id, moderates, spared)
        .await
    {
        Ok((target_session_id, remaining_count, moved)) => {
            let reason = if admin {
                "You were kicked from the channel by an admin"
            } else if moderates {
                "You were kicked from the channel by a moderator"
            } else {
                "You were kicked by the channel creator"
            };
            after_kick(
                state,
                channel_id,
                target_id,
                target_session_id,
                remaining_count,
                moved,
                is_text,
                false,
                reason.into(),
            )
            .await;
        }
        Err(e) => {
            channel_error(tx, e.to_string()).await;
        }
    }
    Ok(())
}

/// Out of a channel, as a kick does it: the log, files and shares go, the
/// room is told, a voice member lands in General.
#[allow(clippy::too_many_arguments)]
pub(super) async fn after_kick(
    state: &Arc<ServerState>,
    channel_id: ChannelId,
    target_id: UserId,
    target_session_id: SessionId,
    remaining_count: usize,
    moved: bool,
    is_text: bool,
    evicted: bool,
    reason: String,
) {
    if evicted {
        crate::accounts::gated_out_of_log(state, channel_id, target_session_id).await;
    } else {
        crate::accounts::out_of_log(state, channel_id, target_session_id).await;
    }
    crate::files::left_channel(state, target_session_id, channel_id);
    // Same teardown as leave/disconnect: otherwise a kicked viewer
    // keeps receiving the share's video and a kicked sharer leaves
    // its viewers stuck. A text channel carries neither.
    if !is_text {
        cleanup_and_notify_screen_shares(state, target_id, target_session_id, channel_id).await;
        cleanup_and_notify_cameras(state, target_id).await;
    }

    // Notify the kicked user. A kick leaves a mark and they stay out, and a lost gate leaves
    // none: they follow it again if they win it back.
    if let Some(session) = state.sessions.get(&target_session_id) {
        let msg = if evicted {
            ServerMessage::Evicted { channel_id, reason }
        } else {
            ServerMessage::Kicked { channel_id, reason }
        };
        let _ = send_msg(&session.control_tx, &msg);
    }

    if is_text {
        if let Some(session) = state.sessions.get(&target_session_id) {
            let _ = send_msg(
                &session.control_tx,
                &ServerMessage::UserLeft {
                    user_id: target_id,
                    channel_id,
                },
            );
        }
        member_gone(state, channel_id, target_id).await;
    } else {
        // Broadcast UserLeft to everyone, the leaver included: they always learn about
        // themselves.
        broadcast_user_left(state, target_id, channel_id, None).await;
    }

    // `kick_user` moved them to General under the channel lock; out of
    // a text channel nobody moves. Not told if they have moved on
    // since: their own join has already said where they are.
    let still_there = moved
        && state
            .sessions
            .get(&target_session_id)
            .is_some_and(|s| s.channel_id == 0);
    if still_there {
        // Their own row, as a join of General answers with
        let user_info = user_info_for(state, target_id, target_session_id, 0);
        if let Some(session) = state.sessions.get(&target_session_id) {
            send_roster(&session.control_tx, 0, vec![user_info.clone()], user_list);
        }

        // Broadcast UserJoined (to General) to everyone
        broadcast_user_joined(state, user_info).await;
    }

    // Start auto-delete timer if the channel is now empty
    if remaining_count == 0 {
        start_channel_delete_timer(state, channel_id).await;
    }
}

/// Out of a channel they may no longer enter (`gates`), as a kick does it,
/// and the channel is gone from their list.
pub(crate) async fn evict(state: &Arc<ServerState>, channel_id: ChannelId, target_id: UserId) {
    let is_text = state.is_text_channel(channel_id).await;
    // User ids start at 1, so 0 is nobody's: the relay itself, which moderates
    if let Ok((sid, remaining, moved)) =
        state.kick_user(channel_id, 0, target_id, true, false).await
    {
        after_kick(
            state,
            channel_id,
            target_id,
            sid,
            remaining,
            moved,
            is_text,
            true,
            "You no longer have access to this channel".into(),
        )
        .await;
    }
    if let Some(s) = state.sessions.get(&target_id) {
        let _ = send_msg(&s.control_tx, &ServerMessage::ChannelDeleted { channel_id });
    }
}

/// A channel change that went through: every session that sees the channel
/// hears of it. Whether the next start will know it.
pub(crate) async fn channel_updated(state: &Arc<ServerState>, channel: ChannelInfo) -> bool {
    let kept = crate::layout::keep_through(state, channel.channel_id)
        .await
        .inspect_err(|e| warn!(channel = %channel.name, "keeping a channel's change: {e:#}"))
        .is_ok();
    let gate = {
        let channels = state.channels.read().await;
        channels
            .get(&channel.channel_id)
            .map(|c| c.gate.groups.clone())
            .unwrap_or_default()
    };
    if channel.anonymous && channel.created_by.is_some() {
        // Its creator named to them and to admins only (`channel_seen_by`)
        for entry in state.sessions.iter() {
            let s = entry.value();
            if crate::gates::passes(s, &gate) {
                let seen = crate::state::channel_seen_as(&channel, s.user_id, s.is_admin);
                let _ = send_msg(
                    &s.control_tx,
                    &ServerMessage::ChannelUpdated { channel: seen },
                );
            }
        }
        return kept;
    }
    let Ok(data) =
        encode_server_msg(&ServerMessage::ChannelUpdated { channel }).map(bytes::Bytes::from)
    else {
        return kept;
    };
    for entry in state.sessions.iter() {
        if crate::gates::passes(entry.value(), &gate) {
            let _ = entry.value().control_tx.try_send(data.clone());
        }
    }
    kept
}

/// To whoever made a change that `channel_updated` could not keep: a room they locked would
/// stand open after the next restart, with nobody told.
async fn say_if_not_kept(kept: bool, tx: &ControlTx) {
    if !kept {
        channel_error(
            tx,
            "This change lasts only until the server restarts: the server could not save it. Tell whoever runs the server.",
        )
        .await;
    }
}

/// A `ChannelError` for the sender alone: what they asked for was refused.
pub(super) async fn channel_error(tx: &ControlTx, reason: impl Into<String>) {
    let _ = send_msg(
        tx,
        &ServerMessage::ChannelError {
            reason: reason.into(),
        },
    );
}

/// Start an auto-delete timer for an empty channel.
/// Persistent channels (from channels.json) are never auto-deleted.
pub(super) async fn start_channel_delete_timer(state: &Arc<ServerState>, channel_id: ChannelId) {
    // Skip persistent channels — they must never be auto-deleted
    {
        let channels = state.channels.read().await;
        if let Some(ch) = channels.get(&channel_id) {
            if ch.persistent {
                return;
            }
        }
    }

    let state_for_task = state.clone();
    let timeout_secs = state.settings.empty_channel_timeout_secs;

    let handle = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(timeout_secs)).await;

        match state_for_task.delete_channel(channel_id).await {
            Ok(()) => {
                info!(channel_id, "auto-deleted empty channel after timeout");
                let msg = ServerMessage::ChannelDeleted { channel_id };
                broadcast_to_all(&state_for_task, &msg, None).await;
            }
            Err(_) => {
                // Channel not empty or already deleted — no action needed
            }
        }
    });

    state.set_channel_delete_timer(channel_id, handle).await;
}

/// `ClientMessage::CreateChannel`.
pub(super) async fn on_create_channel(
    cx: &Cx<'_>,
    name: String,
    password: Option<String>,
    proximity: ProximityMode,
    anonymous: bool,
    text: bool,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if text_held(state, session_id) {
        channel_error(tx, crate::restrict::TEXT_HELD).await;
        return Ok(());
    }
    let allowed = state.spend(session_id, |s| &mut s.create_channel_rate);
    if !allowed {
        channel_error(tx, "rate limit exceeded, try again later").await;
    } else {
        handle_create_channel(
            state, user_id, session_id, name, password, proximity, anonymous, text, tx,
        )
        .await?;
    }
    Ok(())
}

/// `ClientMessage::SetChannelPassword`.
pub(super) async fn on_set_channel_password(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    password: Option<String>,
) -> Result<()> {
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
    handle_set_channel_password(state, user_id, session_id, channel_id, password, tx).await?;
    Ok(())
}

/// `ClientMessage::SetChannelProximity`.
pub(super) async fn on_set_channel_proximity(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    proximity: ProximityMode,
) -> Result<()> {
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
    handle_set_channel_proximity(state, user_id, session_id, channel_id, proximity, tx).await?;
    Ok(())
}

/// `ClientMessage::SetChannelOptions`.
pub(super) async fn on_set_channel_options(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    options: ChannelOptions,
) -> Result<()> {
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
    handle_set_channel_options(state, user_id, session_id, channel_id, options, tx).await?;
    Ok(())
}
