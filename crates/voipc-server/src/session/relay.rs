//! Encrypted posts and history passed between members: direct and channel messages, and
//! history one member shares with another. The relay checks size and membership, never content.

use super::*;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::UserId;

/// A post at most, on every path (`post_fits`, `handle_epoch_post`): all the client will show
/// of one, and all a kept copy of it may be (`accounts/log.rs`). One goes to everyone online,
/// whatever it weighs.
pub(super) const MAX_TEXT_POST: usize = crate::accounts::log::MAX_ENTRY;

/// What a post past `MAX_TEXT_POST` is refused as, on every path: a text channel's, a voice
/// room's, and under the group key (owner, 2026-11-19). Words of its own, so the app tells it
/// from `relayable`'s "message too large", which any frame past what the relay passes on
/// gets (a history hand-off, a key), and says it plainly (chat-rules.ts `TOO_LARGE_REASON`).
pub(super) const POST_TOO_LARGE: &str = "post too large: one message holds at most 16 KiB";

/// The longest direct message echoed to its sender.
pub(super) const MAX_DM_ECHO: usize = 1024;

/// Whether a blob a client asked us to pass on is small enough to come back
/// out as a frame somebody can read.
///
/// The inbound limit is not the outbound one: everything relayed is re-wrapped
/// with the sender's id, the name they go by and a timestamp, so a blob that
/// only just fit through `try_decode_frame` on the way in makes a message no
/// recipient can decode on the way out — and their clients drop the connection
/// over it, which is how one message takes a whole channel down. See
/// `MAX_RELAY_CIPHERTEXT`.
///
/// The sender is told rather than dropped silently: an honest client that hit
/// this has a message it believes was sent.
pub(super) async fn relayable(ciphertext: &[u8], tx: &ControlTx) -> bool {
    if ciphertext.len() <= MAX_RELAY_CIPHERTEXT {
        return true;
    }
    channel_error(tx, "message too large").await;
    false
}

/// Whether a channel post is within `MAX_TEXT_POST`, a text channel's or a voice room's
/// (owner, 2026-11-19: with the key off a voice room's took up to `MAX_RELAY_CIPHERTEXT`, and
/// only a reader's cut held it), else the writer is told `POST_TOO_LARGE`. Under `relayable`'s
/// cap, so it stands for that one here.
pub(super) async fn post_fits(ciphertext: &[u8], tx: &ControlTx) -> bool {
    const _: () = assert!(MAX_TEXT_POST <= MAX_RELAY_CIPHERTEXT);
    if ciphertext.len() <= MAX_TEXT_POST {
        return true;
    }
    channel_error(tx, POST_TOO_LARGE).await;
    false
}

/// Whether both users are members of the channel a relay names.
pub(super) async fn both_in_channel(
    state: &Arc<ServerState>,
    channel_id: ChannelId,
    a: UserId,
    b: UserId,
) -> bool {
    let channels = state.channels.read().await;
    channels
        .get(&channel_id)
        .is_some_and(|ch| ch.members.contains(&a) && ch.members.contains(&b))
}

pub(super) async fn handle_request_channel_history(
    state: &Arc<ServerState>,
    from_user_id: UserId,
    channel_id: ChannelId,
    target_user_id: UserId,
) {
    if from_user_id == target_user_id
        || !both_in_channel(state, channel_id, from_user_id, target_user_id).await
    {
        return;
    }
    // No hand-off in an anonymous channel: the names in an archive are inside
    // the ciphertext, where the server cannot substitute them
    if state.is_anonymous_channel(channel_id).await {
        return;
    }
    let Some(target_sid) = state
        .sessions
        .contains_key(&target_user_id)
        .then_some(target_user_id)
    else {
        return;
    };
    // Two answers from the target's own session, and both of them are theirs
    // to give. `shares_history` is the flag they set and the server has been
    // announcing all along — until now nothing on this side ever read it, so a
    // client could ask anybody and the client at the other end was the only
    // thing deciding whether to answer. `history_serve_rate` is the budget of
    // the one being asked rather than the one asking: `history_request_rate`
    // bounds a single requester, but every member of a channel may aim at the
    // same person at once, and each request costs them an encrypt and up to
    // ~48 KiB. A non-sharer spends no token — there is nothing to protect them
    // from beyond the question itself.
    // Someone held would be refused the answer, so they are not asked and do not
    // pay for the encrypt.
    let serve = state
        .sessions
        .get_mut(&target_sid)
        .map(|mut s| s.shares_history && !s.silence.text() && s.history_serve_rate.try_consume())
        .unwrap_or(false);
    if !serve {
        return;
    }
    if let Some(session) = state.sessions.get(&target_sid) {
        let _ = send_msg(
            &session.control_tx,
            &ServerMessage::ChannelHistoryRequested {
                channel_id,
                from_user_id,
            },
        );
    }
}

pub(super) async fn handle_send_channel_history(
    state: &Arc<ServerState>,
    from_user_id: UserId,
    from_session_id: SessionId,
    channel_id: ChannelId,
    target_user_id: UserId,
    ciphertext: Vec<u8>,
    message_type: u8,
) {
    if !both_in_channel(state, channel_id, from_user_id, target_user_id).await {
        return;
    }
    // Recent chat handed to a newcomer is speech too, and only someone who shares offers it
    if state.sessions.get(&from_session_id).is_some_and(|s| {
        !s.shares_history || s.listen_only.contains(&channel_id) || s.silence.text()
    }) {
        return;
    }
    // An archive carries the names its owner stored, inside the ciphertext
    // where the server cannot substitute them — so an anonymous channel gets
    // no history hand-off at all.
    if state.is_anonymous_channel(channel_id).await {
        return;
    }
    let from_username = state
        .sessions
        .get(&from_session_id)
        .map(|s| s.username.clone())
        .unwrap_or_default();
    if let Some(session) = state.sessions.get(&target_user_id) {
        let _ = send_msg(
            &session.control_tx,
            &ServerMessage::ChannelHistoryReceived {
                channel_id,
                from_user_id,
                from_username,
                ciphertext,
                message_type,
            },
        );
    }
}

/// Handle an encrypted direct message — relay opaquely to the target user.
pub(super) async fn handle_encrypted_direct_message(
    state: &Arc<ServerState>,
    from_user_id: UserId,
    from_session_id: SessionId,
    target_user_id: UserId,
    ciphertext: Vec<u8>,
    message_type: u8,
    tx: &ControlTx,
) -> Result<()> {
    if state
        .sessions
        .get(&from_session_id)
        .is_some_and(|s| s.silence.direct())
    {
        channel_error(tx, crate::restrict::DIRECT_HELD).await;
        return Ok(());
    }
    let (real, alias) = state.names_of(from_user_id).await;
    let from_account = state
        .sessions
        .get(&from_session_id)
        .and_then(|s| s.account_id());

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    // Under a pseudonym, as on a roster: no account but to an admin
    let message = |username: String, admin: bool| ServerMessage::EncryptedDirectChatMessage {
        from_user_id,
        from_username: username,
        to_user_id: target_user_id,
        ciphertext: ciphertext.clone(),
        message_type,
        timestamp,
        account: crate::state::account_shown(from_account, alias.is_none(), admin),
    };

    let mut delivered = false;
    if let Some(session) = state.sessions.get(&target_user_id) {
        let name = crate::state::pick_name(&real, &alias, session.is_admin);
        let _ = send_msg(&session.control_tx, &message(name, session.is_admin));
        // A full queue is a client still here and not reading; a closed
        // one is a session on its way out
        delivered = !session.control_tx.is_closed();
    }
    // Nobody to hand it to: they left. The sender is told, or they go on
    // writing to somebody who is gone. It says nothing an id's owner did not
    // already make public by leaving — ids are never reused, and
    // RequestPreKeyBundle answers the same question.
    if !delivered {
        let _ = send_msg(
            tx,
            &ServerMessage::DirectMessageUndelivered { target_user_id },
        );
    }

    // Echo back to sender regardless of delivery success, under the name the sender
    // themselves goes by. Their app shows its own copy and reads none of this: past a
    // short one it is a sealed history answer coming back up to 48 KiB for nothing.
    if ciphertext.len() <= MAX_DM_ECHO {
        let admin = state.is_admin(from_session_id);
        let own = crate::state::pick_name(&real, &alias, admin);
        let _ = send_msg(tx, &message(own, admin));
    }

    Ok(())
}

/// Handle an encrypted channel message — relay opaquely to channel members.
pub(super) async fn handle_encrypted_channel_message(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    ciphertext: Vec<u8>,
    tx: &ControlTx,
) -> Result<()> {
    if state.sessions.get(&session_id).is_none() {
        return Ok(());
    }

    // Its size is held at the door, a voice room's too (`post_fits`)
    let text = state.is_text_channel(channel_id).await;
    if text {
        let bytes = ciphertext.len() as f64;
        let budget = state
            .sessions
            .get_mut(&session_id)
            .is_some_and(|mut s| s.post_bytes_rate.try_consume_n(bytes));
        if !budget {
            channel_error(tx, "sending too fast, slow down").await;
            return Ok(());
        }
    }

    // The same rules hold the channel's stored log to (accounts.rs LogAppend).
    if let Err(reason) = state
        .post_rules(
            session_id,
            user_id,
            channel_id,
            crate::state::PostStamp::Live,
        )
        .await
    {
        channel_error(tx, reason).await;
        return Ok(());
    }

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;

    if text {
        post_to_keyed(
            state, user_id, session_id, channel_id, ciphertext, timestamp,
        )
        .await;
        return Ok(());
    }

    // Encrypted channel messages go to channel members except the sender
    // (sender can't decrypt their own sender key ciphertext), each under the
    // name they may see
    let (real, alias) = state.names_of_in(channel_id, user_id).await;
    let members: Vec<SessionId> = {
        let channels = state.channels.read().await;
        match channels.get(&channel_id) {
            Some(channel) => channel
                .members
                .iter()
                .filter(|&&uid| uid != user_id)
                .filter_map(|uid| state.sessions.contains_key(uid).then_some(*uid))
                .collect(),
            None => Vec::new(),
        }
    };
    for sid in members {
        if let Some(session) = state.sessions.get(&sid) {
            let msg = ServerMessage::EncryptedChannelChatMessage {
                channel_id,
                user_id,
                username: crate::state::pick_name(&real, &alias, session.is_admin),
                ciphertext: ciphertext.clone(),
                timestamp,
            };
            let _ = send_msg(&session.control_tx, &msg);
        }
    }

    Ok(())
}

/// `ClientMessage::SendEncryptedDirectMessage`.
pub(super) async fn on_send_encrypted_direct_message(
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
    if relayable(&ciphertext, tx).await {
        let allowed = state.spend(session_id, |s| &mut s.chat_rate)
            && state.may_send_to(session_id, target_user_id, ciphertext.len());
        if !allowed {
            channel_error(tx, "sending too fast, slow down").await;
        } else {
            handle_encrypted_direct_message(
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

/// `ClientMessage::SendEncryptedChannelMessage`.
pub(super) async fn on_send_encrypted_channel_message(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    ciphertext: Vec<u8>,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !legacy_refused(state, session_id, channel_id, tx).await
        && !room_refused(state, session_id, channel_id, tx).await
        && post_fits(&ciphertext, tx).await
    {
        let allowed = state.spend(session_id, |s| &mut s.chat_rate);
        if !allowed {
            channel_error(tx, "sending too fast, slow down").await;
        } else {
            handle_encrypted_channel_message(
                state, user_id, session_id, channel_id, ciphertext, tx,
            )
            .await?;
        }
    }
    Ok(())
}

/// `ClientMessage::RequestChannelHistory`.
pub(super) async fn on_request_channel_history(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    target_user_id: UserId,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    let allowed = state.spend(session_id, |s| &mut s.history_request_rate);
    if allowed {
        handle_request_channel_history(state, user_id, channel_id, target_user_id).await;
    }
    Ok(())
}

/// `ClientMessage::SendChannelHistory`.
pub(super) async fn on_send_channel_history(
    cx: &Cx<'_>,
    channel_id: ChannelId,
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
    if relayable(&ciphertext, tx).await {
        let allowed = state.spend(session_id, |s| &mut s.chat_rate)
            && state.may_send_to(session_id, target_user_id, ciphertext.len());
        if allowed {
            handle_send_channel_history(
                state,
                user_id,
                session_id,
                channel_id,
                target_user_id,
                ciphertext,
                message_type,
            )
            .await;
        }
    }
    Ok(())
}
