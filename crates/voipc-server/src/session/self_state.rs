//! A member's own state as others see it: mute, deafen, history sharing and audio filter,
//! within the budget for changing it.

use super::*;
use voipc_protocol::types::UserId;

/// Spend one of this session's `state_change_rate` tokens, or say no.
///
/// Every message that has to ask is a flag the server keeps about the sender
/// and then announces to other people: nothing to store, a fan-out to tell.
/// A refusal is silent — no honest client comes near the budget, and answering
/// would be one more message going out.
pub(super) fn may_change_state(
    state: &Arc<ServerState>,
    session_id: SessionId,
    user_id: UserId,
) -> bool {
    let allowed = state.spend(session_id, |s| &mut s.state_change_rate);
    if !allowed {
        debug!(user_id, "state change rate limit exceeded, dropping");
    }
    allowed
}

/// `ClientMessage::SetMuted`.
pub(super) async fn on_set_muted(cx: &Cx<'_>, muted: bool) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    if !may_change_state(state, session_id, user_id) {
        return Ok(());
    }
    if let Some(mut session) = state.sessions.get_mut(&session_id) {
        session.is_muted = muted;
    }

    // Broadcast to channel members
    let channel_id = state
        .sessions
        .get(&session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

    let msg = ServerMessage::UserMuted { user_id, muted };
    broadcast_to_channel(state, channel_id, &msg, Some(user_id)).await;
    Ok(())
}

/// `ClientMessage::SetHistorySharing`.
pub(super) async fn on_set_history_sharing(cx: &Cx<'_>, enabled: bool) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    if !may_change_state(state, session_id, user_id) {
        return Ok(());
    }
    // Setting the flag to what it already holds is news to nobody,
    // and this particular announcement goes to every session on the
    // server — so a client re-sending its state on reconnect, or
    // toggling a switch back and forth, must not cost a fan-out each
    // time.
    //
    // Where there are accounts it takes the privilege too (`may_share_history`
    // says the same for the app): a `true` without it changes nothing here.
    let changed = state
        .sessions
        .get_mut(&session_id)
        .map(|mut s| {
            let on =
                enabled && (state.accounts.is_none() || crate::accounts::holds_share_history(&s));
            let changed = s.shares_history != on;
            s.shares_history = on;
            changed.then_some(on)
        })
        .unwrap_or(None);
    // Kept at rest too, even with nothing changed here: a switch turned off
    // on a device away from this relay reaches it as this `false` at connect
    let at_rest = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| (a.user.id.0, s.shares_history)));
    if let (Some(relay), Some((account, on))) = (state.accounts.as_ref(), at_rest) {
        if let Err(e) = crate::accounts::log::chains::set_shares(relay.store(), &account, on).await
        {
            tracing::warn!("keeping who shares: {e:#}");
        }
    }
    // To everyone, unlike mute and deafen, and including the sender.
    // Everyone, because a text channel's subscribers are standing in
    // voice channels of their own, so "this channel" is not a place
    // the news would reach them. The sender too, because their own row
    // in their own member list has to show what everyone else sees —
    // the mute flag not being echoed is exactly what made that one
    // disagree with itself.
    if let Some(enabled) = changed {
        broadcast_to_all(
            state,
            &ServerMessage::UserHistorySharing { user_id, enabled },
            None,
        )
        .await;
    }
    Ok(())
}

/// `ClientMessage::SetDeafened`.
pub(super) async fn on_set_deafened(cx: &Cx<'_>, deafened: bool) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    if !may_change_state(state, session_id, user_id) {
        return Ok(());
    }
    if let Some(mut session) = state.sessions.get_mut(&session_id) {
        session.is_deafened = deafened;
    }

    // Broadcast to channel members
    let channel_id = state
        .sessions
        .get(&session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

    let msg = ServerMessage::UserDeafened { user_id, deafened };
    broadcast_to_channel(state, channel_id, &msg, Some(user_id)).await;
    Ok(())
}

/// `ClientMessage::SetAudioFilter`.
pub(super) async fn on_set_audio_filter(cx: &Cx<'_>, allow: Option<Vec<UserId>>) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    // Its own budget, not the one for flags the server announces: a
    // game drives this one, and dropping an update silently leaves the
    // relay culling by a filter the game has moved on from. See
    // `audio_filter_rate`.
    let allowed = state.spend(session_id, |s| &mut s.audio_filter_rate);
    if !allowed {
        debug!(user_id, "audio filter rate limit exceeded, dropping");
        return Ok(());
    }
    // Only honoured in a channel that says it is routed; everywhere
    // else the client is told nothing about it and we keep nothing
    // about them, which is the point of the flag being opt-in.
    let here = state
        .sessions
        .get(&session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);
    let routed = {
        let channels = state.channels.read().await;
        channels.get(&here).is_some_and(|ch| ch.info.routed)
    };
    if routed {
        // Bounded by the roster: a client cannot make us hold a set
        // larger than the server can ever have members.
        let allow = allow.map(|mut ids| {
            // Truncate first. Sorting and deduplicating a list whose
            // length the client chose is work done on ids we have
            // already decided not to keep — and the list is a
            // `Vec<u32>` that arrived over the wire, so its length is
            // bounded only by the 64 KiB frame.
            ids.truncate(state.max_users as usize);
            ids.sort_unstable();
            ids.dedup();
            ids
        });
        state.routing.set_filter(session_id, allow);
    } else {
        state.routing.clear_session(session_id);
    }
    Ok(())
}
