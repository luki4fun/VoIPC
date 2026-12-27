//! One member reaching another outside a channel's talk: invites and pokes.

use super::*;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::UserId;

/// A restriction or the wait holds their words: a poke rings, an invite pops up, and
/// a channel's name is public text.
pub(super) fn text_held(state: &ServerState, session_id: SessionId) -> bool {
    state
        .sessions
        .get(&session_id)
        .is_some_and(|s| s.silence.text())
}

/// Handle a channel invite: from the channel creator, or a summon, from a holder of
/// `voipc:channels` standing in the room (`check_invite`). Nothing happens to whoever
/// is asked without their yes. A summon writes its row first, as a moderator's channel
/// kick does; a creator's invite takes no privilege and leaves no row.
pub(super) async fn handle_send_invite(
    state: &Arc<ServerState>,
    requester_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    target_user_id: UserId,
    tx: &ControlTx,
) -> Result<()> {
    // Nobody reaches into a channel they cannot see, by id either
    if !state.may_reach(session_id, channel_id).await {
        channel_error(tx, "channel does not exist").await;
        return Ok(());
    }
    let manages = state.can(session_id, Powers::CHANNELS);
    let takes_a_row = match state
        .may_invite(channel_id, requester_id, target_user_id, manages)
        .await
    {
        Ok(takes_a_row) => takes_a_row,
        Err(e) => {
            channel_error(tx, e.to_string()).await;
            return Ok(());
        }
    };
    if takes_a_row {
        // By any channel: someone picked from an anonymous room's roster stays masked
        let (target, target_name) = modlog::target_of(state, target_user_id, None).await;
        let (channel_key, channel_name) = state
            .channels
            .read()
            .await
            .get(&channel_id)
            .map(|c| (c.gate_key.clone(), c.info.name.clone()))
            .unwrap_or_default();
        let row = crate::accounts::db::modlog::Entry {
            action: "summon",
            target,
            target_name: &target_name,
            channel_key: &channel_key,
            channel_name: &channel_name,
            ..Default::default()
        };
        if let Err(e) = modlog::put(state, session_id, row).await {
            warn!("keeping a summon: {e:#}");
            channel_error(tx, "the invite could not be kept").await;
            return Ok(());
        }
    }
    match state
        .add_invite(channel_id, requester_id, target_user_id, manages)
        .await
    {
        Ok((channel_name, mut invited_by)) => {
            // Bound to a `let` first: in an `if let` the DashMap guard lives
            // to the end of the block, and `display_name` takes the channels
            // lock (and this shard again) while it is held.
            let target_sid = state
                .sessions
                .contains_key(&target_user_id)
                .then_some(target_user_id);
            if let Some(sid) = target_sid {
                invited_by = state.display_name(requester_id, sid).await;
            }
            // Send InviteReceived to the target user
            if let Some(session) = state.sessions.get(&target_user_id) {
                let _ = send_msg(
                    &session.control_tx,
                    &ServerMessage::InviteReceived {
                        channel_id,
                        channel_name,
                        invited_by,
                    },
                );
            }
        }
        Err(e) => {
            channel_error(tx, e.to_string()).await;
        }
    }
    Ok(())
}

/// Handle a poke from one user to another.
/// The server only relays the opaque ciphertext — it cannot read the poke message.
pub(super) async fn handle_send_poke(
    state: &Arc<ServerState>,
    from_user_id: UserId,
    from_session_id: SessionId,
    target_user_id: UserId,
    ciphertext: Vec<u8>,
    message_type: u8,
    _tx: &ControlTx,
) -> Result<()> {
    // The name the target may see: a poke from an anonymous channel must not
    // carry the real one
    let target_session = state
        .sessions
        .contains_key(&target_user_id)
        .then_some(target_user_id);
    let (real, alias) = state.names_of(from_user_id).await;
    let from_account = state
        .sessions
        .get(&from_session_id)
        .and_then(|s| s.account_id());
    let (from_username, account) = match target_session {
        Some(sid) => {
            let admin = state.is_admin(sid);
            (
                crate::state::pick_name(&real, &alias, admin),
                crate::state::account_shown(from_account, alias.is_none(), admin),
            )
        }
        None => (String::new(), None),
    };

    // Relay the encrypted poke. One to an offline user is dropped silently,
    // which prevents user enumeration.
    if let Some(session) = state.sessions.get(&target_user_id) {
        let _ = send_msg(
            &session.control_tx,
            &ServerMessage::PokeReceived {
                from_user_id,
                from_username,
                ciphertext,
                message_type,
                account,
            },
        );
    }
    Ok(())
}

/// Handle a declined channel invite.
pub(super) async fn handle_decline_invite(
    state: &Arc<ServerState>,
    user_id: UserId,
    channel_id: ChannelId,
) -> Result<()> {
    // Look up who asked, to notify them
    let inviter_id = {
        let channels = state.channels.read().await;
        channels
            .get(&channel_id)
            .and_then(|ch| ch.inviter_of(user_id))
    };

    // A decline for a channel nobody invited us to is a message of the
    // sender's choosing aimed at a creator of their choosing; there is nothing
    // to decline and nobody to tell.
    if !state.remove_invite(channel_id, user_id).await {
        return Ok(());
    }

    // Notify them
    if let Some(inviter_id) = inviter_id {
        if let Some(session) = state.sessions.get(&inviter_id) {
            let _ = send_msg(
                &session.control_tx,
                &ServerMessage::InviteDeclined {
                    channel_id,
                    user_id,
                },
            );
        }
    }

    Ok(())
}

/// `ClientMessage::SendInvite`.
pub(super) async fn on_send_invite(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    target_user_id: UserId,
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
    // An invite raises a popup on the target's screen, every time it
    // is sent — the invite set dedupes, the notification does not. The
    // same budget as a poke, for the same reason.
    let allowed = state.spend(session_id, |s| &mut s.chat_rate);
    if !allowed {
        channel_error(tx, "sending too fast, slow down").await;
    } else {
        handle_send_invite(state, user_id, session_id, channel_id, target_user_id, tx).await?;
    }
    Ok(())
}

/// `ClientMessage::AcceptInvite`.
pub(super) async fn on_accept_invite(cx: &Cx<'_>, channel_id: ChannelId) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    // Whether there is anything to accept, and who asked, read before the
    // join spends the invite. The join answers Ok whether or not it went
    // through, so without this anybody could make anyone's client say that
    // somebody of their choosing had accepted.
    let inviter = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .filter(|ch| ch.invited_users.contains(&user_id))
        .map(|ch| ch.inviter_of(user_id));
    let Some(inviter) = inviter else {
        channel_error(tx, "That invite is no longer valid.").await;
        return Ok(());
    };
    // Join with no password — validate_join will check invite set
    handle_join_channel(state, user_id, session_id, channel_id, None, tx).await?;
    // Notify who asked, if the join really happened
    let joined = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .is_some_and(|ch| ch.members.contains(&user_id));
    if joined {
        if let Some(session) = inviter.and_then(|id| state.sessions.get(&id)) {
            let _ = send_msg(
                &session.control_tx,
                &ServerMessage::InviteAccepted {
                    channel_id,
                    user_id,
                },
            );
        }
    }
    Ok(())
}

/// `ClientMessage::SendPoke`.
pub(super) async fn on_send_poke(
    cx: &Cx<'_>,
    target_user_id: UserId,
    ciphertext: Vec<u8>,
    message_type: u8,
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
    if relayable(&ciphertext, tx).await {
        // Pokes play a sound and raise an OS notification — same budget as chat
        let allowed = state.spend(session_id, |s| &mut s.chat_rate);
        if !allowed {
            channel_error(tx, "sending too fast, slow down").await;
        } else {
            handle_send_poke(
                state,
                user_id,
                session_id,
                target_user_id,
                ciphertext,
                message_type,
                tx,
            )
            .await?;
        }
    }
    Ok(())
}
