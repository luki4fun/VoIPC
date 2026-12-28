//! The relay's part in end-to-end keys: prekey bundles, pairwise sessions, and the sender
//! and media keys members hand each other. It forwards them and reads none.

use super::*;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::OneTimePreKey;
use voipc_protocol::types::UserId;

/// One-time pre-keys stored per user. A bundle request consumes one and
/// uploads replenish them at 0.2/s, so 100 is a deep supply — and it is also
/// the point past which a client is no longer replenishing but filling our
/// memory with blobs we never read. Applied at every door: the upload handler
/// and the pre-key bundle a client offers at authentication, which is the
/// same list arriving under another name.
pub(super) const MAX_PREKEYS: usize = 100;

/// Longest public key we will store on a client's behalf, and longest
/// signature.
///
/// Every one of these is opaque to us — a Curve25519 public key is 33 bytes on
/// the wire and an Ed25519 signature 64 — but they arrive as byte strings with
/// no length in the type, and we hold them until the session ends and hand them
/// to whoever asks for a bundle. Unbounded, one client can park 100 pre-keys of
/// 60 KiB each in our memory, and a bundle built from them comes back out as a
/// message too long to frame: `encode_server_msg` refuses it, the requester is
/// told nothing, and they can never open a session with that person again.
pub(super) const MAX_KEY_BYTES: usize = 64;

pub(super) const MAX_SIGNATURE_BYTES: usize = 128;

/// A Kyber1024 public key: a type byte and 1568 bytes (protocol v12).
pub(super) const MAX_KEM_KEY_BYTES: usize = 1569;

/// When a bundle request leaves this many one-time pre-keys, the owner is
/// asked for more (`PreKeysLow`). Once per crossing, so it cannot be used to
/// make a client spin.
pub(super) const PREKEYS_LOW: usize = 10;

/// Whether a pre-key bundle is the shape a client is supposed to send.
pub(super) fn bundle_is_sane(bundle: &PreKeyBundleData) -> bool {
    bundle.identity_key.len() <= MAX_KEY_BYTES
        && bundle.signed_prekey.len() <= MAX_KEY_BYTES
        && bundle.signed_prekey_signature.len() <= MAX_SIGNATURE_BYTES
        && bundle.kyber_prekey.len() <= MAX_KEM_KEY_BYTES
        && bundle.kyber_prekey_signature.len() <= MAX_SIGNATURE_BYTES
        && bundle
            .prekeys
            .iter()
            .all(|k| k.public_key.len() <= MAX_KEY_BYTES)
}

/// Whether a key distribution may be relayed: both ends in the channel it
/// names, and the sender still inside their budget **for that target**.
///
/// The membership check comes first and is what bounds the budget map — it can
/// only grow an entry for somebody this user really shares a channel with.
/// A refusal is silent: an honest client hands its key to each peer once per
/// channel and never comes near this, and a dishonest one is owed nothing.
pub(super) async fn may_relay_key(
    state: &Arc<ServerState>,
    session_id: SessionId,
    from_user_id: UserId,
    channel_id: ChannelId,
    target_user_id: UserId,
) -> bool {
    if !both_in_channel(state, channel_id, from_user_id, target_user_id).await {
        // debug, not warn: clients hand their sender key to every peer they
        // establish a session with, wherever that peer is; this check is the
        // filter, not an anomaly.
        debug!(
            from_user_id,
            target_user_id, channel_id, "key relay rejected: not both members"
        );
        return false;
    }
    let allowed = state
        .sessions
        .get_mut(&session_id)
        .map(|mut s| s.may_relay_key_to(target_user_id))
        .unwrap_or(false);
    if !allowed {
        debug!(
            from_user_id,
            target_user_id, "key relay rate limit exceeded, dropping"
        );
    }
    allowed
}

/// Handle a pre-key bundle request — return the target user's bundle (consuming one pre-key).
pub(super) async fn handle_request_prekey_bundle(
    state: &Arc<ServerState>,
    target_user_id: UserId,
    tx: &ControlTx,
) -> Result<()> {
    let msg = match take_bundle(state, target_user_id) {
        Some(bundle) => ServerMessage::PreKeyBundle {
            user_id: target_user_id,
            bundle,
        },
        None => ServerMessage::PreKeyBundleUnavailable {
            user_id: target_user_id,
        },
    };
    let _ = send_msg(tx, &msg);
    Ok(())
}

/// One bundle of `owner`'s, spending one of their one-time pre-keys, which they are told
/// to refill as the pool runs low. `None`: they are gone, or brought none.
pub(super) fn take_bundle(state: &ServerState, owner: UserId) -> Option<PreKeyBundleData> {
    let (bundle, running_low) = {
        let mut session = state.sessions.get_mut(&owner)?;

        // Need the identity key and a bundle at minimum
        let (Some(identity_key), Some(b)) = (session.identity_key.clone(), session.bundle.as_mut())
        else {
            return None;
        };

        // Pop one one-time pre-key (consumed by the requester). Any of them
        // will do — a one-time pre-key has no order — and taking the last one
        // is a move instead of shifting the other 99 down on every request.
        let prekeys: Vec<OneTimePreKey> = b.prekeys.pop().into_iter().collect();
        let running_low = !prekeys.is_empty() && b.prekeys.len() == PREKEYS_LOW;

        let bundle = PreKeyBundleData {
            registration_id: b.registration_id,
            device_id: b.device_id,
            identity_key,
            signed_prekey_id: b.signed_prekey_id,
            signed_prekey: b.signed_prekey.clone(),
            signed_prekey_signature: b.signed_prekey_signature.clone(),
            prekeys,
            kyber_prekey_id: b.kyber_prekey_id,
            kyber_prekey: b.kyber_prekey.clone(),
            kyber_prekey_signature: b.kyber_prekey_signature.clone(),
        };
        (bundle, running_low.then(|| session.control_tx.clone()))
    };
    if let Some(owner) = running_low {
        let _ = send_msg(
            &owner,
            &ServerMessage::PreKeysLow {
                remaining: PREKEYS_LOW as u32,
            },
        );
    }
    Some(bundle)
}

/// Handle uploaded pre-keys — replenish the user's one-time pre-key supply.
/// Caps total stored pre-keys at 100 per user to prevent memory exhaustion.
pub(super) async fn handle_upload_prekeys(
    state: &Arc<ServerState>,
    session_id: SessionId,
    prekeys: Vec<OneTimePreKey>,
) {
    if let Some(b) = state
        .sessions
        .get_mut(&session_id)
        .as_deref_mut()
        .and_then(|s| s.bundle.as_mut())
    {
        let remaining_capacity = MAX_PREKEYS.saturating_sub(b.prekeys.len());
        if remaining_capacity > 0 {
            b.prekeys.extend(
                prekeys
                    .into_iter()
                    // The same bound the bundle at authentication passes. A key
                    // longer than this is not one we could hand on in a
                    // frameable message, so storing it only buys the memory and
                    // a bundle request nobody can answer.
                    .filter(|k| k.public_key.len() <= MAX_KEY_BYTES)
                    .take(remaining_capacity),
            );
        }
    }
}

/// A writer asks whom it owes its key before a post. Someone who may not post wraps
/// nothing, and hears so here as well as why: their post is waiting on this answer.
pub(super) async fn handle_key_check(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    restart: bool,
    tx: &ControlTx,
) {
    let refused = || ServerMessage::KeysOwed {
        channel_id,
        ids: Vec::new(),
        rows: Vec::new(),
        more: false,
        refused: true,
    };
    if !state.spend(session_id, |s| &mut s.key_check_rate) {
        channel_error(tx, "sending too fast, slow down").await;
        let _ = send_msg(tx, &refused());
        return;
    }
    if let Err(reason) = state
        .post_rules(
            session_id,
            user_id,
            channel_id,
            crate::state::PostStamp::Check,
        )
        .await
    {
        channel_error(tx, reason).await;
        let _ = send_msg(tx, &refused());
        return;
    }
    let Some(frames) = state.keys_owed(channel_id, user_id, restart).await else {
        let _ = send_msg(tx, &refused());
        return;
    };
    if frames.is_empty() {
        let _ = send_msg(
            tx,
            &ServerMessage::KeysOwed {
                channel_id,
                ids: Vec::new(),
                rows: Vec::new(),
                more: false,
                refused: false,
            },
        );
        return;
    }
    let last = frames.len() - 1;
    for (i, (ids, rows)) in frames.into_iter().enumerate() {
        let _ = send_msg(
            tx,
            &ServerMessage::KeysOwed {
                channel_id,
                ids,
                rows,
                more: i < last,
                refused: false,
            },
        );
    }
}

/// The reader opens the session: each of these followers gets the writer's bundle and is
/// asked to. Only someone whole: a quiet member is owed no key, and uploads nothing for one.
/// Each costs the writer a bundle token and a one-time key, and notes the pair, which is
/// the one thing a hello may then answer. Past the budget the rest are just not asked: the
/// writer tries them again, and a reader who never hears gets a ring.
pub(super) async fn handle_open_sessions(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    targets: Vec<UserId>,
    tx: &ControlTx,
) {
    if let Err(reason) = state
        .post_rules(
            session_id,
            user_id,
            channel_id,
            crate::state::PostStamp::Keys,
        )
        .await
    {
        channel_error(tx, reason).await;
        return;
    }
    let targets: Vec<UserId> = {
        let channels = state.channels.read().await;
        let Some(channel) = channels.get(&channel_id) else {
            return;
        };
        targets
            .into_iter()
            .filter(|t| *t != user_id && channel.follow.joined.contains_key(t))
            .collect()
    };
    let Some((account, name)) = state
        .sessions
        .get(&session_id)
        .map(|s| (s.account_id(), s.username.clone()))
    else {
        return;
    };
    for target in targets {
        if !state.sessions.contains_key(&target) {
            continue;
        }
        if !state.spend(session_id, |s| &mut s.prekey_bundle_rate) {
            debug!(user_id, "session opening rate limit exceeded");
            return;
        }
        let Some(bundle) = take_bundle(state, user_id) else {
            return;
        };
        if let Some(mut reader) = state.sessions.get_mut(&target) {
            if reader.session_asked.len() >= crate::state::MAX_ASKED {
                reader.session_asked.clear();
            }
            reader.session_asked.insert(user_id);
            let _ = send_msg(
                &reader.control_tx,
                &ServerMessage::SessionAsked {
                    channel_id,
                    from: user_id,
                    account,
                    name: name.clone(),
                    bundle,
                },
            );
        }
    }
}

/// A follower's first message of a session it was asked to open. Goes only for that ask,
/// which it uses up: otherwise it is a way to make anyone decrypt a post-quantum handshake.
pub(super) fn handle_session_hello(
    state: &ServerState,
    user_id: UserId,
    session_id: SessionId,
    to: UserId,
    message_type: u8,
    ciphertext: Vec<u8>,
) {
    let asked = state
        .sessions
        .get_mut(&session_id)
        .is_some_and(|mut s| s.session_asked.remove(&to));
    if !asked {
        debug!(user_id, "a session hello nobody asked for: dropped");
        return;
    }
    if let Some(writer) = state.sessions.get(&to) {
        let _ = send_msg(
            &writer.control_tx,
            &ServerMessage::SessionHello {
                from: user_id,
                message_type,
                ciphertext,
            },
        );
    }
}

/// A writer's sender key, wrapped for each of these: each target checked against one view
/// of the channel, and against the writer's budget for them, which is what
/// `DistributeSenderKey` does one frame at a time.
pub(super) async fn handle_distribute_sender_keys(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    keys: Vec<(UserId, u8, Vec<u8>)>,
) {
    let keys: Vec<(UserId, u8, Vec<u8>)> = {
        let channels = state.channels.read().await;
        let Some(channel) = channels
            .get(&channel_id)
            .filter(|c| c.info.text && c.members.contains(&user_id))
        else {
            return;
        };
        keys.into_iter()
            .filter(|(target, _, ciphertext)| {
                channel.follow.joined.contains_key(target)
                    && ciphertext.len() <= MAX_RELAY_CIPHERTEXT
            })
            .collect()
    };
    let (keys, account) = {
        let Some(mut session) = state.sessions.get_mut(&session_id) else {
            return;
        };
        let keys: Vec<_> = keys
            .into_iter()
            .filter(|(target, _, _)| session.may_relay_key_to(*target))
            .collect();
        (keys, session.account_id())
    };
    for (target, message_type, ciphertext) in keys {
        if !state.may_send_key_to(session_id, target, ciphertext.len()) {
            continue;
        }
        if let Some(session) = state.sessions.get(&target) {
            let _ = send_msg(
                &session.control_tx,
                &ServerMessage::TextKeyReceived {
                    channel_id,
                    from: user_id,
                    account,
                    message_type,
                    ciphertext,
                },
            );
        }
    }
}

/// Relay a sender key to the target user. Admission — both ends in the
/// channel, and the sender inside their budget for this target — is
/// `may_relay_key`, which the caller has already asked.
pub(super) async fn handle_distribute_sender_key(
    state: &Arc<ServerState>,
    from_user_id: UserId,
    channel_id: ChannelId,
    target_user_id: UserId,
    distribution_message: Vec<u8>,
    message_type: u8,
) -> Result<()> {
    if let Some(session) = state.sessions.get(&target_user_id) {
        let _ = send_msg(
            &session.control_tx,
            &ServerMessage::SenderKeyReceived {
                channel_id,
                from_user_id,
                distribution_message,
                message_type,
            },
        );
    }
    Ok(())
}

/// Relay a media key to the target user. Admission is `may_relay_key`, as for
/// the sender key above.
pub(super) async fn handle_distribute_media_key(
    state: &Arc<ServerState>,
    from_user_id: UserId,
    channel_id: ChannelId,
    target_user_id: UserId,
    encrypted_media_key: Vec<u8>,
    message_type: u8,
) -> Result<()> {
    if let Some(session) = state.sessions.get(&target_user_id) {
        let _ = send_msg(
            &session.control_tx,
            &ServerMessage::MediaKeyReceived {
                channel_id,
                from_user_id,
                encrypted_media_key,
                message_type,
            },
        );
    }
    Ok(())
}

/// `ClientMessage::KeyCheck`.
pub(super) async fn on_key_check(cx: &Cx<'_>, channel_id: ChannelId, restart: bool) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !legacy_refused(state, session_id, channel_id, tx).await {
        handle_key_check(state, user_id, session_id, channel_id, restart, tx).await;
    }
    Ok(())
}

/// `ClientMessage::OpenSessions`.
pub(super) async fn on_open_sessions(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    targets: Vec<UserId>,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !legacy_refused(state, session_id, channel_id, tx).await {
        handle_open_sessions(state, user_id, session_id, channel_id, targets, tx).await;
    }
    Ok(())
}

/// `ClientMessage::SessionHello`.
pub(super) async fn on_session_hello(
    cx: &Cx<'_>,
    to: UserId,
    message_type: u8,
    ciphertext: Vec<u8>,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if relayable(&ciphertext, tx).await {
        handle_session_hello(state, user_id, session_id, to, message_type, ciphertext);
    }
    Ok(())
}

/// `ClientMessage::DistributeSenderKeys`.
pub(super) async fn on_distribute_sender_keys(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    keys: Vec<(UserId, u8, Vec<u8>)>,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !legacy_refused(state, session_id, channel_id, tx).await {
        handle_distribute_sender_keys(state, user_id, session_id, channel_id, keys).await;
    }
    Ok(())
}

/// `ClientMessage::RenewSessionKeys`.
pub(super) fn on_renew_session_keys(
    cx: &Cx<'_>,
    signed_prekey_id: u32,
    signed_prekey: Vec<u8>,
    signed_prekey_signature: Vec<u8>,
    kyber_prekey_id: u32,
    kyber_prekey: Vec<u8>,
    kyber_prekey_signature: Vec<u8>,
) -> Result<()> {
    let Cx {
        state, session_id, ..
    } = *cx;
    // The bounds a bundle at authentication passes
    let fits = signed_prekey.len() <= MAX_KEY_BYTES
        && signed_prekey_signature.len() <= MAX_SIGNATURE_BYTES
        && kyber_prekey.len() <= MAX_KEM_KEY_BYTES
        && kyber_prekey_signature.len() <= MAX_SIGNATURE_BYTES;
    if fits && state.spend(session_id, |s| &mut s.renew_keys_rate) {
        if let Some(b) = state
            .sessions
            .get_mut(&session_id)
            .as_deref_mut()
            .and_then(|s| s.bundle.as_mut())
        {
            b.signed_prekey_id = signed_prekey_id;
            b.signed_prekey = signed_prekey;
            b.signed_prekey_signature = signed_prekey_signature;
            b.kyber_prekey_id = kyber_prekey_id;
            b.kyber_prekey = kyber_prekey;
            b.kyber_prekey_signature = kyber_prekey_signature;
        }
    }
    Ok(())
}

/// `ClientMessage::KeyWanted`.
pub(super) async fn on_key_wanted(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    from: UserId,
    reset: bool,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        ..
    } = *cx;
    let whole = state
        .channels
        .read()
        .await
        .get(&channel_id)
        .is_some_and(|c| c.follow.joined.contains_key(&from));
    if whole && may_relay_key(state, session_id, user_id, channel_id, from).await {
        if let Some(session) = state.sessions.get(&from) {
            let _ = send_msg(
                &session.control_tx,
                &ServerMessage::KeyWanted {
                    channel_id,
                    from: user_id,
                    reset,
                },
            );
        }
    }
    Ok(())
}

/// `ClientMessage::RequestPreKeyBundle`.
pub(super) async fn on_request_pre_key_bundle(cx: &Cx<'_>, target_user_id: UserId) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    // Each bundle consumes one of the target's one-time pre-keys
    // (100 stored, replenished at 0.2 uploads/s) — unthrottled, one
    // user could drain anyone's supply in seconds.
    let allowed = state.spend(session_id, |s| &mut s.prekey_bundle_rate);
    if allowed {
        handle_request_prekey_bundle(state, target_user_id, tx).await?;
    } else {
        let _ = send_msg(
            tx,
            &ServerMessage::PreKeyBundleUnavailable {
                user_id: target_user_id,
            },
        );
    }
    Ok(())
}

/// `ClientMessage::UploadPreKeys`.
pub(super) async fn on_upload_pre_keys(cx: &Cx<'_>, prekeys: Vec<OneTimePreKey>) -> Result<()> {
    let Cx {
        state, session_id, ..
    } = *cx;
    let allowed = state.spend(session_id, |s| &mut s.prekey_rate);
    if allowed {
        handle_upload_prekeys(state, session_id, prekeys).await;
    }
    Ok(())
}

/// `ClientMessage::DistributeSenderKey`.
pub(super) async fn on_distribute_sender_key(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    target_user_id: UserId,
    distribution_message: Vec<u8>,
    message_type: u8,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !room_refused(state, session_id, channel_id, tx).await
        && relayable(&distribution_message, tx).await
        && may_relay_key(state, session_id, user_id, channel_id, target_user_id).await
        && state.may_send_key_to(session_id, target_user_id, distribution_message.len())
    {
        handle_distribute_sender_key(
            state,
            user_id,
            channel_id,
            target_user_id,
            distribution_message,
            message_type,
        )
        .await?;
    }
    Ok(())
}

/// `ClientMessage::DistributeMediaKey`.
pub(super) async fn on_distribute_media_key(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    target_user_id: UserId,
    encrypted_media_key: Vec<u8>,
    message_type: u8,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !room_refused(state, session_id, channel_id, tx).await
        && relayable(&encrypted_media_key, tx).await
        && may_relay_key(state, session_id, user_id, channel_id, target_user_id).await
        && state.may_send_key_to(session_id, target_user_id, encrypted_media_key.len())
    {
        handle_distribute_media_key(
            state,
            user_id,
            channel_id,
            target_user_id,
            encrypted_media_key,
            message_type,
        )
        .await?;
    }
    Ok(())
}
