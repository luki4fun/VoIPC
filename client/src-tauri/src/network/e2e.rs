//! Keying on this connection: prekey bundles answered or missing, the sender and media keys we
//! hand out and those handed to us, and the answer to a key job the page asked about.

use super::*;
use crate::app_state::{conn, with_keys, AppState};
use crate::crypto;
use crate::network;
use tauri::State;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::PreKeyBundleData;
use voipc_protocol::types::UserId;

/// `ServerMessage::PreKeyBundle`.
pub(super) async fn on_pre_key_bundle(cx: &ConnCtx, user_id: UserId, bundle: PreKeyBundleData) {
    let app_handle = &cx.app;
    let media_key = &cx.media_key;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    let live = cx.tcp_tx.proto() >= LIVE_PATH_SINCE;
    // Their identity against the one first seen for their account.
    if let Some(link) = account {
        let a = link.session().check_identity(user_id, &bundle.identity_key);
        crate::account::run(app_handle, server, tcp_tx, a).await;
    }
    // Verify's, or what it was for has run out. Nothing to send means no session
    // (`live_bundle_wanted`)
    let wanted = !live || {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let now = voipc_crypto::time::now_millis();
        sig.pending_messages.iter().any(|m| m.fresh_for(user_id))
            || sig.channels.live_bundle_wanted(
                user_id,
                channel_id_store.load(Ordering::Relaxed),
                now,
            )
    };
    if !wanted {
        signal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_sessions
            .remove(&user_id);
        drain_pending_dms(user_id, signal, tcp_tx, (app_handle, server)).await;
        return;
    }
    handle_prekey_bundle(
        user_id,
        &bundle,
        own_user_id,
        signal,
        media_key,
        tcp_tx,
        channel_id_store,
        (app_handle, server),
    )
    .await;
}

/// `ServerMessage::PreKeyBundleUnavailable`.
pub(super) fn on_pre_key_bundle_unavailable(cx: &ConnCtx, user_id: UserId) {
    let app_handle = &cx.app;
    let signal = &cx.signal;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    info!(
        user_id,
        "prekey bundle unavailable — cannot establish E2E session"
    );
    // Remove from pending so we don't loop
    let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
    sig.pending_sessions.remove(&user_id);
    sig.channels.live_no_bundle(user_id);
    // What waited for that session is going nowhere, and looks sent.
    // It need not mean they left: the request may be what was refused.
    let before = sig.pending_messages.len();
    sig.pending_messages.retain(|m| {
        !matches!(
            m.target,
            PendingTarget::Direct { target_user_id } | PendingTarget::Poke { target_user_id }
                if target_user_id == user_id
        )
    });
    let expired = before - sig.pending_messages.len();
    drop(sig);
    if expired > 0 {
        let kept = account.is_some_and(|l| l.session().kept_for(user_id));
        emit_server(
            app_handle,
            server,
            "dm-undelivered",
            serde_json::json!({"user_id": user_id, "expired": expired, "kept": kept}),
        );
    }
}

/// `ServerMessage::SenderKeyReceived`.
pub(super) async fn on_sender_key_received(
    cx: &ConnCtx,
    channel_id: ChannelId,
    from_user_id: UserId,
    distribution_message: Vec<u8>,
    message_type: u8,
) {
    let app_handle = &cx.app;
    let media_key = &cx.media_key;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    handle_sender_key_received(
        channel_id,
        from_user_id,
        &distribution_message,
        message_type,
        own_user_id,
        channel_id_store.load(Ordering::Relaxed),
        signal,
        media_key,
        tcp_tx,
        (app_handle, server),
    )
    .await;
}

/// `ServerMessage::MediaKeyReceived`.
pub(super) async fn on_media_key_received(
    cx: &ConnCtx,
    channel_id: ChannelId,
    from_user_id: UserId,
    encrypted_media_key: Vec<u8>,
    message_type: u8,
) {
    let app_handle = &cx.app;
    let media_key = &cx.media_key;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let server: &str = &cx.server;
    handle_media_key_received(
        channel_id,
        from_user_id,
        &encrypted_media_key,
        message_type,
        signal,
        media_key,
        channel_id_store,
        app_handle,
        server,
    )
    .await;
}

/// Handle a PreKeyBundle response: establish pairwise session, then distribute
/// our sender key for the current channel.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_prekey_bundle(
    remote_user_id: u32,
    bundle: &PreKeyBundleData,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
    channel_id_store: &Arc<AtomicU32>,
    ui: (&tauri::AppHandle, &str),
) {
    // Establish the pairwise session using block_in_place for !Send futures
    let session_result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;

        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::establish_session(
                stores,
                remote_user_id,
                bundle,
            ))
            .map_err(|e| format!("establish_session failed: {e}"))
    });

    match session_result {
        Ok(()) => {
            info!(remote_user_id, "E2E session established");
            {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.session_up(remote_user_id);
            }

            // Drain any pending direct messages for this user
            drain_pending_dms(remote_user_id, signal, tcp_tx, ui).await;

            // Distribute our sender key (and the channel media key) for the
            // channel we stand in and for every text channel we are in — the
            // server drops a distribution for a channel either of us is not in.
            // On the live path, the room alone: a text channel's key goes to who a check
            // named, and a session opening names nobody.
            let channels = {
                let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.channels.keyed_by_a_bundle(
                    channel_id_store.load(Ordering::Relaxed),
                    tcp_tx.proto() >= LIVE_PATH_SINCE,
                )
            };
            for channel in channels {
                if channel == 0 {
                    continue;
                }
                distribute_sender_key_to_user(
                    channel,
                    remote_user_id,
                    own_user_id,
                    signal,
                    media_key,
                    tcp_tx,
                )
                .await;
            }
        }
        Err(e) => {
            warn!(remote_user_id, "failed to establish E2E session: {}", e);
            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            sig.pending_sessions.remove(&remote_user_id);
        }
    }
}

/// Mint the channel's next media key and hand it to whoever is left, if we are
/// the one elected to.
///
/// A member who walks out keeps the AES-256-GCM key of the room they were in,
/// and the relay could go on forwarding them packets — or somebody could have
/// been recording the traffic and be handed the key later. So the key does not
/// outlive the membership it was given for.
///
/// Nobody is asked who should do it: every member elects the lowest remaining
/// user id from the roster they hold. Two members whose rosters disagree for a
/// moment both mint, and `MediaKeyRing::install` settles it the same way on
/// every client. The generation before this one stays usable for a moment so a
/// packet already in flight is not a gap in the audio.
pub(super) async fn rotate_media_key_if_minter(
    channel_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    let remaining: Vec<u32> = {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        // Under the group key the leave's opening commit re-keys the room
        if sig.channels.media_key_minter(channel_id) != Some(own_user_id) || sig.gk.on() {
            return;
        }
        sig.channels.others_in(channel_id, own_user_id)
    };

    // The one after ours, or the channel's first where we hold none — the
    // member who held it has left and nobody else is going to send one. The
    // rule lives in `MediaKeyRing` because the browser needs the same answer.
    let next_id = {
        let guard = media_key.lock().unwrap_or_else(PoisonError::into_inner);
        guard.next_generation(channel_id)
    };

    match MediaKey::generate(channel_id, next_id, own_user_id) {
        Ok(key) => install_media_key(media_key, channel_id, key, app_handle, server),
        Err(e) => {
            error!(channel_id, "media key rotation failed: {}", e);
            return;
        }
    }
    info!(
        channel_id,
        key_id = next_id,
        members = remaining.len(),
        "rotated media key after a member left"
    );
    for target in remaining {
        distribute_media_key_to_user(channel_id, target, signal, media_key, tcp_tx).await;
    }
}

/// Decrypt a media key sent by a channel member and install it if it is for
/// our current channel and not older than what we already hold.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_media_key_received(
    channel_id: u32,
    from_user_id: u32,
    ciphertext: &[u8],
    message_type: u8,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id_store: &Arc<AtomicU32>,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    let current = channel_id_store.load(Ordering::Relaxed);
    // The same check the sender key makes, and for a bigger prize: this is the
    // key our microphone encrypts under. The server relays a media key only
    // between two members of the channel it names — but the server is the
    // adversary here, so without this anybody who can get a pairwise session
    // with us (which is anybody on the server) hands us the key we then speak
    // under, and the relay forwards our packets to them.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig
            .channels
            .shares_channel_with(current, channel_id, from_user_id)
        {
            debug!(
                from_user_id,
                channel_id, "media key from a non-member, dropped"
            );
            return;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;
        let plaintext = tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt media key: {e}"))?;
        MediaKey::from_bytes(&plaintext).map_err(|e| format!("parse media key: {e}"))
    });

    let key = match result {
        Ok(k) => k,
        Err(e) => {
            warn!(from_user_id, channel_id, "media key rejected: {}", e);
            return;
        }
    };

    // A PreKeySignalMessage establishes the session on our side as well
    if message_type == 1 {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        sig.session_up(from_user_id);
    }

    if key.channel_id != channel_id || channel_id != current {
        info!(
            from_user_id,
            channel_id, current, "ignoring media key for another channel"
        );
        return;
    }
    // `install` decides: a later generation wins, and within one generation
    // the lower minter does, so two members who disagreed about the roster for
    // a moment converge on the same key instead of going deaf to each other.
    let key_id = key.key_id;
    install_media_key(media_key, current, key, app_handle, server);
    info!(from_user_id, channel_id, key_id, "media key offered");
}

/// Handle a received sender key: decrypt pairwise, process distribution message,
/// and reciprocate by sending our own sender key if needed.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_sender_key_received(
    channel_id: u32,
    from_user_id: u32,
    ciphertext: &[u8],
    message_type: u8,
    own_user_id: u32,
    own_channel_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
    ui: (&tauri::AppHandle, &str),
) {
    // The mirror of the check `send_sender_key` makes outbound. The server
    // relays a distribution only between two members — but the server is the
    // adversary here, and without this a stranger with a colluding relay
    // installs a key for a channel they were never in and then writes to it.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig
            .channels
            .shares_channel_with(own_channel_id, channel_id, from_user_id)
        {
            debug!(
                from_user_id,
                channel_id, "sender key from a non-member, dropped"
            );
            return;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;
        let handle = tokio::runtime::Handle::current();

        // Decrypt the pairwise-encrypted sender key blob
        let plaintext = handle
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt sender key: {e}"))?;

        // Process the sender key distribution message
        handle
            .block_on(voipc_crypto::group::process_distribution_message(
                stores,
                from_user_id,
                channel_id,
                &plaintext,
            ))
            .map_err(|e| format!("process distribution message: {e}"))?;

        Ok::<_, String>(())
    });

    match result {
        Ok(()) => {
            info!(
                from_user_id,
                channel_id, "sender key received and processed"
            );

            // If PreKeySignalMessage, session was auto-established on our side
            if message_type == 1 {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.session_up(from_user_id);
            }

            // Track the received sender key
            {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.channels.record_received(channel_id, from_user_id);
            }

            // Reciprocate: send our sender key if we haven't already
            let need_reciprocate = {
                let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                !sig.channels.has_distributed(channel_id, from_user_id)
            };

            if need_reciprocate {
                distribute_sender_key_to_user(
                    channel_id,
                    from_user_id,
                    own_user_id,
                    signal,
                    media_key,
                    tcp_tx,
                )
                .await;
            }

            // Drain any pending channel messages now that we have sender keys
            drain_pending_channel_messages(channel_id, own_user_id, signal, tcp_tx, ui).await;

            // A member whose sender key arrives holds a pairwise session with
            // us (they just used it), so this is the moment to ask them for
            // recent chat — once each, for as many sharers as we lined up.
            let ask = {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                let asked = sig.channels.take_history_wanted(channel_id, from_user_id);
                channel_id != 0 && asked
            };
            if ask {
                let _ = send_tcp_message(
                    tcp_tx,
                    &ClientMessage::RequestChannelHistory {
                        channel_id,
                        target_user_id: from_user_id,
                    },
                )
                .await;
            }
        }
        Err(e) => {
            warn!(
                from_user_id,
                channel_id, "failed to process sender key: {}", e
            );
        }
    }
}

/// The identity a decrypt just took in (a session the peer opened, which no
/// bundle check sees) against the pins now, before what it decrypted is
/// shown: a changed key is warned of no later than its first message (S-012).
/// The message loop checks again after every message, for the rest.
pub(super) fn check_seen_now(
    app_handle: &tauri::AppHandle,
    server: &str,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    (account, tcp_tx): SeenCheck<'_>,
) {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(crate::account::check_seen(
            app_handle, server, account, signal, tcp_tx,
        ))
    });
}

/// Asks the bundles of `users`, listed in `channel` (`text`: a text channel), that
/// `asks_bundles` says, except in a voice room under the group key: its keys come from its
/// epoch key, one welcome in all (spec §5.9), and no key goes over a session there
/// (`group_key_on`). The N asks and N session set-ups a join cost on the old path would only
/// queue ahead of the keyholder's frames, which have deadlines. DMs and pokes open their
/// sessions when there is something to say, and the room's history hand-off opens its few
/// with the ask (`ask_history`). The browser's `roomAsksBundles`.
pub(super) async fn ask_listed_bundles(
    channel: u32,
    text: bool,
    own_room: u32,
    users: &[UserInfo],
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) {
    let live = tcp_tx.proto() >= LIVE_PATH_SINCE;
    if asks_bundles(live, channel, own_room) && (text || !group_key_on(signal)) {
        request_prekey_bundles_for_users(users, own_user_id, signal, tcp_tx).await;
    }
}

/// Request prekey bundles for users we don't yet have sessions with.
pub(super) async fn request_prekey_bundles_for_users(
    users: &[UserInfo],
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) {
    let mut to_request = Vec::new();

    {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig.initialized {
            return;
        }
        for user in users {
            // Nobody: a join or leave the server would not name, because the
            // channel hides who is in it. It is a count, not a person.
            if user.user_id == 0 || user.user_id == own_user_id {
                continue;
            }
            if sig.established_sessions.contains(&user.user_id) {
                continue;
            }
            if sig.pending_sessions.contains(&user.user_id) {
                continue;
            }
            sig.pending_sessions.insert(user.user_id);
            to_request.push(user.user_id);
        }
    }

    for uid in to_request {
        info!(
            target_user_id = uid,
            "requesting prekey bundle for E2E session"
        );
        let msg = ClientMessage::RequestPreKeyBundle {
            target_user_id: uid,
        };
        if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
            warn!(uid, "failed to request prekey bundle: {}", e);
        }
    }
}

/// Create our sender key distribution message for a channel, encrypt it pairwise,
/// and send it to a specific user. On success also hands them the channel's
/// media key (if we hold one) over the same pairwise session. Never under the
/// group key (`group_key_on`).
pub(super) async fn distribute_sender_key_to_user(
    channel_id: u32,
    target_user_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
) {
    if group_key_on(signal) {
        return;
    }
    if send_sender_key(channel_id, target_user_id, own_user_id, signal, tcp_tx).await {
        distribute_media_key_to_user(channel_id, target_user_id, signal, media_key, tcp_tx).await;
    }
}

/// Rotate our own sender key for a channel somebody has left, and hand the new
/// one to the members still there.
///
/// Called before sending, so an idle member never pays for it: the cost is one
/// key per remaining member, and only for whoever actually writes next.
pub async fn rotate_sender_key_if_stale(
    channel_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) {
    let targets: Vec<u32> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let SignalState {
            stores, channels, ..
        } = &mut *sig;
        channels.take_rotation_targets(stores.as_mut(), own_user_id, channel_id)
    };
    if targets.is_empty() {
        return;
    }
    info!(
        channel_id,
        members = targets.len(),
        "rotating sender key after a member left"
    );
    for target_user_id in targets {
        send_sender_key(channel_id, target_user_id, own_user_id, signal, tcp_tx).await;
    }
}

/// Hand our sender key for `channel_id` to one member. Returns whether it went.
pub(super) async fn send_sender_key(
    channel_id: u32,
    target_user_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
) -> bool {
    // The server relays a distribution only between two members of the channel
    // it names, and drops the rest without a word. Recording one of those as
    // distributed is what makes reciprocation skip a member who never received
    // anything — so membership is checked here, once, for every caller.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig.channels.is_member(channel_id, target_user_id) {
            debug!(
                target_user_id,
                channel_id, "not a member, sender key not sent"
            );
            return false;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;
        let handle = tokio::runtime::Handle::current();

        // Create the sender key distribution message
        let dist_msg = handle
            .block_on(voipc_crypto::group::create_distribution_message(
                stores,
                own_user_id,
                channel_id,
            ))
            .map_err(|e| format!("create_distribution_message: {e}"))?;

        // Encrypt it pairwise for the target user
        let (ciphertext, msg_type) = handle
            .block_on(voipc_crypto::session::encrypt_message(
                stores,
                target_user_id,
                &dist_msg,
            ))
            .map_err(|e| format!("encrypt sender key: {e}"))?;

        Ok::<_, String>((ciphertext, msg_type))
    });

    match result {
        Ok((ciphertext, msg_type)) => {
            let msg = ClientMessage::DistributeSenderKey {
                channel_id,
                target_user_id,
                distribution_message: ciphertext,
                message_type: msg_type,
            };
            if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
                warn!(target_user_id, "failed to send sender key: {}", e);
                false
            } else {
                info!(target_user_id, channel_id, "sender key distributed");
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.channels.record_distributed(channel_id, target_user_id);
                true
            }
        }
        Err(e) => {
            warn!(
                target_user_id,
                channel_id, "failed to distribute sender key: {}", e
            );
            false
        }
    }
}

/// Store a media key for voice/video and tell the UI (clears any
/// "waiting for media key" warning).
///
/// `own_channel` is the room we are standing in: the ring refuses a key for
/// anywhere else, because the channel named inside a key is its sender's claim
/// and `has_channel` gates every media path there is.
pub(super) fn install_media_key(
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    own_channel: u32,
    key: MediaKey,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    let (channel_id, key_id) = (key.channel_id, key.key_id);
    let installed = {
        let mut guard = media_key.lock().unwrap_or_else(PoisonError::into_inner);
        guard.install(key, own_channel)
    };
    if !installed {
        return;
    }
    emit_server(
        app_handle,
        server,
        "media-key-installed",
        serde_json::json!({"channel_id": channel_id, "key_id": key_id}),
    );
}

/// Encrypt our current media key for `channel_id` with the pairwise session
/// to `target_user_id` and send it. Silently does nothing if we hold no key
/// for that channel (then we are waiting for one ourselves).
pub(super) async fn distribute_media_key_to_user(
    channel_id: u32,
    target_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    tcp_tx: &ControlTx,
) {
    let key_bytes = {
        let guard = media_key.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.current() {
            Some(k) if k.channel_id == channel_id => k.to_bytes(),
            _ => return,
        }
    };

    let result = encrypt_pairwise(signal, target_user_id, &key_bytes)
        .map_err(|e| format!("encrypt media key: {e}"));

    match result {
        Ok((encrypted_media_key, message_type)) => {
            let msg = ClientMessage::DistributeMediaKey {
                channel_id,
                target_user_id,
                encrypted_media_key,
                message_type,
            };
            match send_tcp_message(tcp_tx, &msg).await {
                Ok(()) => info!(target_user_id, channel_id, "media key distributed"),
                Err(e) => warn!(target_user_id, "failed to send media key: {}", e),
            }
        }
        Err(e) => warn!(
            target_user_id,
            channel_id, "failed to distribute media key: {}", e
        ),
    }
}

/// A person's answer to `key-job-ask`: go on with it, or drop what waits behind it.
#[tauri::command]
pub async fn key_job_answer(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    server: String,
    channel_id: u32,
    go: bool,
) -> Result<(), String> {
    let (tcp_tx, signal, account) = {
        let conns = state.connections.read().await;
        let connection = conn(&conns, &server)?;
        (
            connection.tcp_tx.clone(),
            connection.signal.clone(),
            connection.account.clone(),
        )
    };
    let now = crypto::now_ms();
    if let Some(out) = with_keys(&signal, |stores, keying| {
        keying.live_answer_job(stores, channel_id, go, now)
    }) {
        network::run_live(
            &app_handle,
            &server,
            &tcp_tx,
            &signal,
            account.as_deref(),
            out,
        )
        .await;
    }
    Ok(())
}

/// Whether someone listed in `channel` is asked for a bundle now. On the live path sessions
/// open when there is something to say, and a list of General costs nothing: only a room
/// we stand in has a key dance to do.
pub(super) fn asks_bundles(live: bool, channel: u32, own_room: u32) -> bool {
    !live || (channel == own_room && own_room != 0)
}

/// `ServerMessage::PreKeysLow`.
pub(super) fn on_pre_keys_low(cx: &ConnCtx) {
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    // The relay has handed out most of our one-time pre-keys
    let more = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        sig.stores.as_mut().map(|s| {
            voipc_crypto::prekey::more_prekeys(s, voipc_crypto::prekey::PREKEY_REFILL_COUNT)
        })
    };
    match more {
        Some(Ok(prekeys)) => {
            let _ = tcp_tx.send(&ClientMessage::UploadPreKeys { prekeys });
        }
        Some(Err(e)) => warn!("could not make more pre-keys: {e}"),
        None => {}
    }
}
