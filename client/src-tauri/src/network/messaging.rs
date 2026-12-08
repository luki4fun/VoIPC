//! Chat on this connection, both ways: the posts, direct messages and pokes we send (the page's
//! send commands, history sharing), and what arrives: posts, direct messages, pokes and history,
//! opened with the keys e2e.rs keeps.

use super::*;
use crate::app_state::{
    conn, encrypt_group, encrypt_pairwise, with_keys, AppState, PendingMessage, PendingTarget,
};
use crate::commands::checked_file;
use crate::crypto::{self};
use crate::network;
use std::sync::PoisonError;
use tauri::State;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::UserId;
use voipc_protocol::types::LIVE_PATH_SINCE;

/// `ServerMessage::PokeReceived`.
pub(super) async fn on_poke_received(
    cx: &ConnCtx,
    from_user_id: UserId,
    from_username: String,
    ciphertext: Vec<u8>,
    message_type: u8,
    from_account: Option<[u8; 16]>,
) {
    let app_handle = &cx.app;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    // Decrypt the poke message using Signal Protocol
    let message = {
        let result = tokio::task::block_in_place(|| {
            let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
            let stores = sig
                .stores
                .as_mut()
                .ok_or_else(|| "Signal not initialized".to_string())?;
            tokio::runtime::Handle::current()
                .block_on(voipc_crypto::session::decrypt_message(
                    stores,
                    from_user_id,
                    &ciphertext,
                    message_type,
                ))
                .map_err(|e| format!("decrypt poke: {e}"))
        });
        // Its sender's identity against the pins before it is shown (S-012)
        crate::account::check_seen(app_handle, server, account, signal, tcp_tx).await;
        match result {
            Ok(plaintext) => {
                // If PreKeySignalMessage, mark session as established
                if message_type == 1 {
                    let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                    sig.session_up(from_user_id);
                }
                String::from_utf8_lossy(&plaintext).to_string()
            }
            Err(e) => {
                tracing::warn!(from_user_id, "failed to decrypt poke: {e}");
                String::new()
            }
        }
    };

    emit_server(
        app_handle,
        server,
        "poke-received",
        serde_json::json!({
            "from_user_id": from_user_id,
            "from_username": from_username,
            "from_account": from_account,
            "message": message,
        }),
    );

    // Also inject the poke as a DM so it appears in chat history
    if !message.is_empty() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        emit_server(
            app_handle,
            server,
            "direct-chat-message",
            serde_json::json!({
                "from_user_id": from_user_id,
                "from_username": from_username,
                "from_account": from_account,
                "to_user_id": own_user_id,
                "content": format!("[Poke] {}", message),
                "timestamp": timestamp,
            }),
        );
    }

    // Flash/blink the window to get user attention (desktop only)
    #[cfg(not(target_os = "android"))]
    if let Some(window) = app_handle.get_webview_window("main") {
        let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
    }
}

/// `ServerMessage::DirectMessageUndelivered`.
pub(super) fn on_direct_message_undelivered(cx: &ConnCtx, target_user_id: UserId) {
    let app_handle = &cx.app;
    let signal = &cx.signal;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    // About a hand-off: nobody wrote anything to anyone
    let sealed = signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .channels
        .live_undelivered_was_sealed(target_user_id, voipc_crypto::time::now_millis());
    if sealed {
        return;
    }
    // Between two accounts with cloud copies on, it went into the stored
    // log as well (send_direct_message): they read it when they are back.
    let kept = account.is_some_and(|l| l.session().kept_for(target_user_id));
    emit_server(
        app_handle,
        server,
        "dm-undelivered",
        serde_json::json!({"user_id": target_user_id, "kept": kept}),
    );
}

/// `ServerMessage::EncryptedDirectChatMessage`.
#[allow(clippy::too_many_arguments)] // the message's fields, as its arm bound them
pub(super) fn on_encrypted_direct_chat_message(
    cx: &ConnCtx,
    from_user_id: UserId,
    from_username: String,
    to_user_id: UserId,
    ciphertext: Vec<u8>,
    message_type: u8,
    timestamp: u64,
    from_account: Option<[u8; 16]>,
) {
    let app_handle = &cx.app;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    handle_encrypted_direct_message(
        from_user_id,
        &from_username,
        from_account,
        to_user_id,
        &ciphertext,
        message_type,
        timestamp,
        own_user_id,
        signal,
        app_handle,
        server,
        (account, tcp_tx),
    );
}

/// `ServerMessage::EncryptedChannelChatMessage`.
pub(super) fn on_encrypted_channel_chat_message(
    cx: &ConnCtx,
    channel_id: ChannelId,
    user_id: UserId,
    username: String,
    ciphertext: Vec<u8>,
    timestamp: u64,
) {
    let app_handle = &cx.app;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let own_user_id = cx.own_user_id;
    let server: &str = &cx.server;
    handle_encrypted_channel_message(
        channel_id,
        user_id,
        &username,
        &ciphertext,
        timestamp,
        own_user_id,
        channel_id_store.load(Ordering::Relaxed),
        signal,
        app_handle,
        server,
    );
}

/// `ServerMessage::ChannelHistoryReceived`.
pub(super) fn on_channel_history_received(
    cx: &ConnCtx,
    channel_id: ChannelId,
    from_user_id: UserId,
    from_username: String,
    ciphertext: Vec<u8>,
    message_type: u8,
) {
    let app_handle = &cx.app;
    let channel_id_store = &cx.channel_id;
    let signal = &cx.signal;
    let tcp_tx = &cx.tcp_tx;
    let server: &str = &cx.server;
    let account = cx.account.as_deref();
    handle_channel_history_received(
        channel_id,
        from_user_id,
        &from_username,
        &ciphertext,
        message_type,
        channel_id_store.load(Ordering::Relaxed),
        signal,
        app_handle,
        server,
        (account, tcp_tx),
    );
}

/// Decrypt a member's channel-history blob (JSON `{ v, messages }`) and hand
/// the messages to the UI, which validates and merges them.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_channel_history_received(
    channel_id: u32,
    from_user_id: u32,
    from_username: &str,
    ciphertext: &[u8],
    message_type: u8,
    own_channel_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    app_handle: &tauri::AppHandle,
    server: &str,
    seen: SeenCheck<'_>,
) {
    // A conversation arriving from somebody the roster does not put in that
    // channel with us is not history, it is an injection: we file it, show it
    // and hand it on to the next newcomer as `shared`. The two other pairwise
    // paths ask the same question.
    {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        // On the live path no roster says who is in a text channel: there it has to be
        // somebody we asked, lately.
        let welcome = if seen.1.proto() >= LIVE_PATH_SINCE && sig.channels.is_text(channel_id) {
            let now = voipc_crypto::time::now_millis();
            sig.channels
                .live_answer_wanted(channel_id, from_user_id, now)
        } else {
            sig.channels
                .shares_channel_with(own_channel_id, channel_id, from_user_id)
        };
        if !welcome {
            debug!(
                from_user_id,
                channel_id, "history from a non-member, dropped"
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
        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt history: {e}"))
    });
    check_seen_now(app_handle, server, signal, seen);
    let plaintext = match result {
        Ok(p) => p,
        Err(e) => {
            warn!(from_user_id, channel_id, "channel history rejected: {}", e);
            return;
        }
    };
    if message_type == 1 {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        sig.session_up(from_user_id);
    }
    let messages = match voipc_crypto::open_history_payload(channel_id, &plaintext) {
        Ok(list) => list,
        Err(e) => {
            warn!(from_user_id, channel_id, "channel history rejected: {}", e);
            return;
        }
    };
    emit_server(
        app_handle,
        server,
        "channel-history-received",
        serde_json::json!({
            "channel_id": channel_id,
            "from_user_id": from_user_id,
            "from_username": from_username,
            "messages": messages,
        }),
    );
}

/// Decrypt an encrypted direct message and emit it as a plaintext event to the frontend.
/// Note: Server echoes encrypted DMs back to the sender, but the sender cannot decrypt
/// their own ciphertext (ratchet has advanced). We skip those — the sender emits locally.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_encrypted_direct_message(
    from_user_id: u32,
    from_username: &str,
    from_account: Option<[u8; 16]>,
    to_user_id: u32,
    ciphertext: &[u8],
    message_type: u8,
    timestamp: u64,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    app_handle: &tauri::AppHandle,
    server: &str,
    seen: SeenCheck<'_>,
) {
    // Skip our own echoed messages — the sender emits locally in commands.rs.
    // Attempting to decrypt would corrupt the Signal ratchet state.
    if from_user_id == own_user_id {
        return;
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;

        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::session::decrypt_message(
                stores,
                from_user_id,
                ciphertext,
                message_type,
            ))
            .map_err(|e| format!("decrypt DM: {e}"))
    });
    check_seen_now(app_handle, server, signal, seen);

    match result {
        Ok(plaintext) => {
            // If this was a PreKeySignalMessage, mark session as established
            if message_type == 1 {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.session_up(from_user_id);
            }
            // A history hand-off, before anything could show it: no line, no toast, no
            // copy, and no window flashing at the person who was only asked.
            if let Some(sealed) = voipc_crypto::open_sealed(&plaintext) {
                route_sealed(
                    sealed,
                    from_user_id,
                    from_username,
                    signal,
                    app_handle,
                    server,
                );
                return;
            }

            if let Some(link) = seen.0 {
                link.session().note_direct(from_user_id);
            }

            // A DM carries the same envelope a channel message does since
            // 0.9.0; anything else reads as the text itself.
            let msg = crate::crypto::open_envelope(&plaintext);

            // Emit as a regular plaintext DM event
            emit_server(
                app_handle,
                server,
                "direct-chat-message",
                serde_json::json!({
                    "from_user_id": from_user_id,
                    "from_username": from_username,
                    "from_account": from_account,
                    "to_user_id": to_user_id,
                    "content": msg.text,
                    "timestamp": timestamp,
                    "message_id": msg.id,
                    "ttl_secs": msg.ttl_secs,
                    "reply_to": msg.extras.reply,
                    "thread": msg.extras.thread,
                    "file": msg.extras.file,
                    "fwd": msg.extras.fwd,
                    "event": msg.extras.event,
                    "encrypted": true,
                }),
            );

            // Flash/blink the window like a poke does (desktop only)
            #[cfg(not(target_os = "android"))]
            if let Some(window) = app_handle.get_webview_window("main") {
                let _ =
                    window.request_user_attention(Some(tauri::UserAttentionType::Informational));
            }
        }
        Err(e) => {
            warn!(from_user_id, "failed to decrypt direct message: {}", e);
            emit_server(
                app_handle,
                server,
                "direct-chat-message",
                serde_json::json!({
                    "from_user_id": from_user_id,
                    "from_username": from_username,
                    "from_account": from_account,
                    "to_user_id": to_user_id,
                    "content": "[encrypted message — decryption failed]",
                    "timestamp": timestamp,
                    "encrypted": true,
                    "decryption_failed": true,
                }),
            );
        }
    }
}

/// Decrypt an encrypted channel message and emit it as a plaintext event to the frontend.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_encrypted_channel_message(
    channel_id: u32,
    user_id: u32,
    username: &str,
    ciphertext: &[u8],
    timestamp: u64,
    own_user_id: u32,
    own_channel_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    // Our own message, echoed back. The local copy was shown when it was sent;
    // a second one only has our own sender chain to decrypt with and would
    // land in our archive as "decryption failed". The DM path already skips it.
    if user_id == own_user_id {
        return;
    }
    // A message for a channel we are not in has no business being shown, let
    // alone written to the archive under that channel's name. Checked before
    // the decrypt and not inside it: folding the two together is what turned
    // an ordinary leave racing an in-flight message into an
    // "[encrypted message — decryption failed]" line in the user's archive,
    // with an unread badge and a sound to go with it.
    {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if !sig.channels.in_channel(own_channel_id, channel_id) {
            debug!(channel_id, "dropped a message for a channel we are not in");
            return;
        }
    }

    let result = tokio::task::block_in_place(|| {
        let mut sig = signal.lock().map_err(|e| format!("signal lock: {e}"))?;
        let stores = sig
            .stores
            .as_mut()
            .ok_or_else(|| "Signal not initialized".to_string())?;

        tokio::runtime::Handle::current()
            .block_on(voipc_crypto::group::decrypt_group_message(
                stores, user_id, channel_id, ciphertext,
            ))
            .map_err(|e| format!("decrypt channel msg: {e}"))
    });

    match result {
        Ok(plaintext) => {
            // The id rides inside the ciphertext, so two members sharing their
            // history of the same conversation agree on what is the same message.
            let msg = crate::crypto::open_envelope(&plaintext);
            emit_server(
                app_handle,
                server,
                "channel-chat-message",
                serde_json::json!({
                    "channel_id": channel_id,
                    "user_id": user_id,
                    "username": username,
                    "content": msg.text,
                    "timestamp": timestamp,
                    "message_id": msg.id,
                    // What the sender says this message's life is. The front
                    // end takes the shorter of this and the channel's own
                    // timer — see expiryFor in chat-rules.ts.
                    "ttl_secs": msg.ttl_secs,
                    "reply_to": msg.extras.reply,
                    "thread": msg.extras.thread,
                    "file": msg.extras.file,
                    "fwd": msg.extras.fwd,
                    "event": msg.extras.event,
                    "encrypted": true,
                }),
            );
        }
        Err(e) => {
            warn!(
                user_id,
                channel_id, "failed to decrypt channel message: {}", e
            );
            emit_server(
                app_handle,
                server,
                "channel-chat-message",
                serde_json::json!({
                    "channel_id": channel_id,
                    "user_id": user_id,
                    "username": username,
                    "content": "[encrypted message — decryption failed]",
                    "timestamp": timestamp,
                    "encrypted": true,
                    "decryption_failed": true,
                }),
            );
        }
    }
}

/// The members of a roster we would ask for recent chat, picked by
/// `voipc_crypto::history_sources` — this only turns rosters into the pairs it
/// asks for. An empty answer means nobody here shares, and nothing is sent.
pub(super) fn history_sources_of(users: &[UserInfo], own_user_id: u32) -> HashSet<u32> {
    let pairs: Vec<(u32, bool)> = users
        .iter()
        .map(|u| (u.user_id, u.shares_history))
        .collect();
    voipc_crypto::history_sources(&pairs, own_user_id)
}

/// Asks a few of `targets` for `channel_id`'s recent chat (`text`: a text channel). Who was
/// asked; none: nobody there can share it yet. Sealed where it can be (`history_goes_sealed`):
/// the relay sees "R wrote to S", not for which channel, and it goes when a session both ends
/// hold is up, opened for it if need be (`live_ask_history`, then the live task). Under the
/// new-member wait a direct message is refused, so there, as on the old path, plain frames ask
/// whoever already has a session. A pairwise session is all an answer needs: history travels
/// over that, not over the channel's group key, and asking for the group key here would block
/// the one repair a member has when keying went wrong. The manual resync
/// (`request_channel_history`) and a group-key voice room's entry (`ask_room_history`) both
/// ask here.
pub(crate) async fn ask_history(
    signal: &std::sync::Mutex<SignalState>,
    tcp_tx: &ControlTx,
    channel_id: u32,
    targets: &[u32],
    text: bool,
) -> Result<Vec<u32>, String> {
    let live = tcp_tx.proto() >= LIVE_PATH_SINCE;
    let now = voipc_crypto::time::now_millis();
    let plain: Vec<u32> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if history_goes_sealed(live, text, sig.gk.on()) && !sig.direct_held {
            let asked = sig.channels.live_ask_history(channel_id, targets, now);
            if !asked.is_empty() {
                sig.live_wake.notify_one();
            }
            return Ok(asked);
        }
        let reachable: Vec<u32> = targets
            .iter()
            .copied()
            .filter(|uid| sig.established_sessions.contains(uid))
            .collect();
        let picked: Vec<u32> = voipc_crypto::pick_history_sources(&reachable)
            .into_iter()
            .collect();
        // No roster says who is in a text channel on the live path: its answer is taken only
        // from who was asked
        if live && text {
            for target in &picked {
                sig.channels.live_note_asked(channel_id, *target, now);
            }
        }
        picked
    };
    for target_user_id in &plain {
        send_tcp_message(
            tcp_tx,
            &ClientMessage::RequestChannelHistory {
                channel_id,
                target_user_id: *target_user_id,
            },
        )
        .await?;
    }
    Ok(plain)
}

/// The history ask of a voice room just entered, `sources` the sharers we mean to ask (none
/// in an anonymous room). The old path asks each one once its sender key arrives
/// (`take_history_wanted`). Under the group key none arrives, so the ask goes now, sealed
/// (`ask_history`), as the browser's does. Never in channel 0, as before.
pub(super) async fn ask_room_history(
    signal: &std::sync::Mutex<SignalState>,
    tcp_tx: &ControlTx,
    channel_id: u32,
    sources: HashSet<u32>,
) {
    let targets: Vec<u32> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        if channel_id == 0 || !sig.gk.on() {
            sig.channels.want_history_from(channel_id, sources);
            return;
        }
        sources.into_iter().collect()
    };
    match ask_history(signal, tcp_tx, channel_id, &targets, false).await {
        Ok(asked) => debug!(channel_id, ?asked, "asked for the room's recent chat"),
        Err(e) => debug!(channel_id, "could not ask for the room's recent chat: {e}"),
    }
}

/// Drain and send pending direct messages for a specific user whose session was just established.
/// Any queued direct message whose session exists now goes out. A session comes
/// up with our own bundle request, or with whatever the peer sends first: a
/// sender key or a poke opens it as well as a message does.
pub(super) async fn drain_ready_dms(
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
    ui: (&tauri::AppHandle, &str),
) {
    let ready: Vec<u32> = {
        let sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ids: Vec<u32> = sig
            .pending_messages
            .iter()
            .filter_map(|m| match m.target {
                PendingTarget::Direct { target_user_id }
                | PendingTarget::Poke { target_user_id }
                    if sig.established_sessions.contains(&target_user_id) =>
                {
                    Some(target_user_id)
                }
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    };
    for id in ready {
        drain_pending_dms(id, signal, tcp_tx, ui).await;
    }
}

pub(super) async fn drain_pending_dms(
    target_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
    (app_handle, server): (&tauri::AppHandle, &str),
) {
    // Extract pending DMs for this target, each with the id it was shown under
    // and the destruction timer it was written under
    let mut pokes = Vec::new();
    let pending: Vec<(String, String, Option<u32>, crate::crypto::Extras)> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let mut remaining = Vec::new();
        let mut to_send = Vec::new();
        let mut expired = 0u32;
        for msg in sig.pending_messages.drain(..) {
            match &msg.target {
                PendingTarget::Direct {
                    target_user_id: tid,
                } if *tid == target_user_id => {
                    // Only send if queued less than 60 seconds ago
                    if msg.queued_at.elapsed().as_secs() < 60 {
                        to_send.push((msg.id, msg.content, msg.ttl_secs, msg.extras));
                    } else {
                        expired += 1;
                    }
                }
                PendingTarget::Poke {
                    target_user_id: tid,
                } if *tid == target_user_id => {
                    if msg.queued_at.elapsed().as_secs() < 60 {
                        pokes.push(msg.content);
                    } else {
                        expired += 1;
                    }
                }
                _ => remaining.push(msg),
            }
        }
        if expired > 0 {
            warn!(target_user_id, expired, "dropped expired pending DMs");
            // Shown as sent when it was typed; say that it was not (H4-10)
            emit_server(
                app_handle,
                server,
                "dm-undelivered",
                serde_json::json!({"user_id": target_user_id, "expired": expired}),
            );
        }
        sig.pending_messages = remaining;
        to_send
    };

    for message in pokes {
        match encrypt_pairwise(signal, target_user_id, message.as_bytes()) {
            Ok((ciphertext, message_type)) => {
                let _ = send_tcp_message(
                    tcp_tx,
                    &ClientMessage::SendPoke {
                        target_user_id,
                        ciphertext,
                        message_type,
                    },
                )
                .await;
            }
            Err(e) => warn!(target_user_id, "failed to encrypt a queued poke: {}", e),
        }
    }

    for (id, content, ttl_secs, extras) in pending {
        let payload = crate::crypto::envelope_with(&id, &content, ttl_secs, &extras);
        let result =
            encrypt_pairwise(signal, target_user_id, &payload).map_err(|e| format!("encrypt: {e}"));

        match result {
            Ok((ciphertext, message_type)) => {
                let msg = ClientMessage::SendEncryptedDirectMessage {
                    target_user_id,
                    ciphertext,
                    message_type,
                };
                if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
                    warn!(target_user_id, "failed to send queued DM: {}", e);
                } else {
                    info!(target_user_id, "sent queued DM");
                }
            }
            Err(e) => {
                warn!(target_user_id, "failed to encrypt queued DM: {}", e);
            }
        }
    }
}

/// Drain and send pending channel messages for a channel whose sender keys are now ready.
pub(super) async fn drain_pending_channel_messages(
    channel_id: u32,
    own_user_id: u32,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    tcp_tx: &ControlTx,
    (app_handle, server): (&tauri::AppHandle, &str),
) {
    // Extract pending channel messages, each with the id it was shown under and
    // the destruction timer it was written under
    let pending: Vec<(String, String, Option<u32>, crate::crypto::Extras)> = {
        let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
        let mut remaining = Vec::new();
        let mut to_send = Vec::new();
        let mut expired = 0u32;
        for msg in sig.pending_messages.drain(..) {
            match &msg.target {
                PendingTarget::Channel { channel_id: cid } if *cid == channel_id => {
                    if msg.queued_at.elapsed().as_secs() < 60 {
                        to_send.push((msg.id, msg.content, msg.ttl_secs, msg.extras));
                    } else {
                        expired += 1;
                    }
                }
                _ => remaining.push(msg),
            }
        }
        if expired > 0 {
            warn!(
                channel_id,
                expired, "dropped expired pending channel messages"
            );
            emit_server(
                app_handle,
                server,
                "channel-undelivered",
                serde_json::json!({"channel_id": channel_id, "expired": expired}),
            );
        }
        sig.pending_messages = remaining;
        to_send
    };

    if pending.is_empty() {
        return;
    }
    // These were written before we had anybody to send them to, and somebody
    // may have left the channel in between — in which case our chain is stale
    // and the leaver can still read along it. Sending is the moment that costs
    // a rotation, and this is a send; `send_channel_message` does the same
    // thing for a message typed now.
    rotate_sender_key_if_stale(channel_id, own_user_id, signal, tcp_tx).await;

    for (id, content, ttl_secs, extras) in pending {
        let payload = crate::crypto::envelope_with(&id, &content, ttl_secs, &extras);
        let result = encrypt_group(signal, own_user_id, channel_id, &payload)
            .map_err(|e| format!("group encrypt: {e}"));

        match result {
            // Past what the relay takes: it would refuse it naming no message, so its row,
            // shown as pending, is marked not sent here (the browser's `sendChannelCiphertext`)
            Ok(ciphertext)
                if ciphertext.len() > voipc_crypto::group_state::EarlyPost::MAX_SEALED =>
            {
                warn!(channel_id, "queued channel msg too large, not sent");
                let said = crate::gk_net::not_sent_said(channel_id, Some(id));
                emit_server(app_handle, server, "channel-not-sent", said);
            }
            Ok(ciphertext) => {
                let msg = ClientMessage::SendEncryptedChannelMessage {
                    channel_id,
                    ciphertext,
                };
                if let Err(e) = send_tcp_message(tcp_tx, &msg).await {
                    warn!(channel_id, "failed to send queued channel msg: {}", e);
                } else {
                    info!(channel_id, "sent queued channel message");
                }
            }
            Err(e) => {
                warn!(channel_id, "failed to encrypt queued channel msg: {}", e);
            }
        }
    }
}

/// A hand-off that came as a direct message, into what the relay-checked frames come to. An
/// ask goes to the front end, whose one rule decides (`answersHandOff`); an answer is taken
/// only from someone we asked.
pub(super) fn route_sealed(
    sealed: voipc_crypto::Sealed,
    from_user_id: u32,
    from_username: &str,
    signal: &std::sync::Mutex<SignalState>,
    app_handle: &tauri::AppHandle,
    server: &str,
) {
    match sealed {
        voipc_crypto::Sealed::Ask { channel_id } => emit_server(
            app_handle,
            server,
            "channel-history-requested",
            serde_json::json!({"channel_id": channel_id, "from_user_id": from_user_id, "sealed": true}),
        ),
        voipc_crypto::Sealed::Answer {
            channel_id,
            messages,
        } => {
            let now = voipc_crypto::time::now_millis();
            let welcome = signal
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .channels
                .live_answer_wanted(channel_id, from_user_id, now);
            if !welcome {
                debug!(from_user_id, channel_id, "a sealed answer nobody asked for");
                return;
            }
            emit_server(
                app_handle,
                server,
                "channel-history-received",
                serde_json::json!({
                    "channel_id": channel_id,
                    "from_user_id": from_user_id,
                    "from_username": from_username,
                    "messages": messages,
                }),
            );
        }
        voipc_crypto::Sealed::Unreadable => {
            debug!(from_user_id, "a sealed message this build cannot read");
        }
    }
}

/// Ask named members for a channel's recent chat.
///
/// The automatic ask happens once per channel entry; this is the user asking
/// again — after clearing a channel by accident, or because somebody who was
/// offline then is here now. In a text channel on the live path, and in a
/// voice room under the group key, the ask goes sealed and opens the session
/// it needs; elsewhere, and under the new-member wait, only members we hold a
/// live session with are asked, because only they can answer
/// (`network::ask_history`).
#[tauri::command]
pub async fn request_channel_history(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    target_user_ids: Vec<u32>,
) -> Result<Vec<u32>, String> {
    let (tcp_tx, signal, text, anonymous) = {
        let conns = state.connections.read().await;
        let connection = conn(&conns, &server)?;
        let (text, anonymous) = connection
            .channels
            .lock()
            .ok()
            .and_then(|list| {
                list.iter()
                    .find(|c| c.channel_id == channel_id)
                    .map(|c| (c.text, c.anonymous))
            })
            .unwrap_or((false, false));
        (
            connection.tcp_tx.clone(),
            connection.signal.clone(),
            text,
            anonymous,
        )
    };
    if anonymous {
        return Err("an anonymous channel shares no history".into());
    }
    let asked = network::ask_history(&signal, &tcp_tx, channel_id, &target_user_ids, text).await?;
    if asked.is_empty() {
        return Err("nobody here can share that history yet".into());
    }
    Ok(asked)
}

/// Poke another user. They see a popup + sound + window flash.
/// The poke message is E2E encrypted with the pairwise Signal session.
#[tauri::command]
pub async fn send_poke(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    server: String,
    target_user_id: u32,
    message: String,
) -> Result<(), String> {
    let (tcp_tx, own_user_id, own_username, signal) = {
        let conns = state.connections.read().await;
        let connection = conn(&conns, &server)?;
        (
            connection.tcp_tx.clone(),
            connection.user_id,
            connection.username.clone(),
            connection.signal.clone(),
        )
    };

    // On the live path nothing opened a session with them yet, and one kept from before is
    // a key's alone: it waits, as a direct message does, for one both ends hold.
    let waits = tcp_tx.proto() >= LIVE_PATH_SINCE
        && !signal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .established_sessions
            .contains(&target_user_id);
    if waits {
        let ask_session = {
            let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
            sig.pending_messages.push(PendingMessage {
                target: PendingTarget::Poke { target_user_id },
                id: String::new(),
                content: message.clone(),
                ttl_secs: None,
                extras: crypto::Extras::default(),
                queued_at: std::time::Instant::now(),
            });
            sig.pending_sessions.insert(target_user_id)
        };
        if ask_session {
            network::send_tcp_message(
                &tcp_tx,
                &ClientMessage::RequestPreKeyBundle { target_user_id },
            )
            .await?;
        }
    } else {
        // Encrypt the poke message with Signal Protocol pairwise session
        let (ciphertext, message_type) =
            encrypt_pairwise(&signal, target_user_id, message.as_bytes())
                .map_err(|e| format!("poke encryption failed: {e}"))?;

        network::send_tcp_message(
            &tcp_tx,
            &ClientMessage::SendPoke {
                target_user_id,
                ciphertext,
                message_type,
            },
        )
        .await?;
    }

    // Emit the poke as a local DM for the sender's chat history
    if !message.is_empty() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        network::emit_server(
            &app_handle,
            &server,
            "direct-chat-message",
            serde_json::json!({
                "from_user_id": own_user_id,
                "from_username": own_username,
                "to_user_id": target_user_id,
                "content": format!("[Poke] {}", message),
                "timestamp": timestamp,
            }),
        );
    }

    Ok(())
}

/// Send a chat message to the current channel.
/// Tries Sender Key encryption if available, falls back to plaintext.
// A command's arguments are the fields of its call from the front end
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn send_channel_message(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    server: String,
    content: String,
    // The text channel to write in. Omitted means the voice channel we stand
    // in, which is what the classic layout has always sent to.
    channel_id: Option<u32>,
    // Seconds this message is meant to live, from the channel's destruction
    // timer. The front end passes what the channel advertises; it travels
    // inside the ciphertext, so the relay can neither read it nor change it.
    ttl_secs: Option<u32>,
    // The message this answers and the thread it belongs to, by id, and the
    // file it carries (`send_file`'s blob, its name and card): inside the
    // ciphertext too.
    reply_to: Option<String>,
    thread: Option<String>,
    file: Option<serde_json::Value>,
    // Where a forwarded message came from (`{name, at}`), or what this does
    // to an earlier message (`{kind, target, emoji?, on?}`): an edit, a
    // delete, a reaction or a pin, which then carries nothing else.
    fwd: Option<serde_json::Value>,
    event: Option<serde_json::Value>,
) -> Result<(), String> {
    let (user_id, username, current_channel_id, tcp_tx, signal, account, channels, gk) = {
        let conns = state.connections.read().await;
        let connection = conn(&conns, &server)?;
        (
            connection.user_id,
            connection.username.clone(),
            connection
                .current_channel_id
                .load(std::sync::atomic::Ordering::Relaxed),
            connection.tcp_tx.clone(),
            connection.signal.clone(),
            connection.account.clone(),
            connection.channels.clone(),
            crate::gk_net::GkLink::of(&app_handle, &server, connection),
        )
    };
    let channel_id = channel_id.unwrap_or(current_channel_id);

    if channel_id == 0 {
        return Err("Chat is not available in the lobby".into());
    }

    let text = channels
        .lock()
        .ok()
        .is_some_and(|c| c.iter().any(|ch| ch.channel_id == channel_id && ch.text));
    // On the live path a text channel's keys follow the post (`ChannelKeying::live_post`).
    let live = tcp_tx.proto() >= LIVE_PATH_SINCE && text;
    // Under the group key every channel's chat is a post under its epoch (`GroupKeying::post`)
    let group_key = signal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .gk
        .on();

    // Somebody left this channel since we last wrote in it: mint a new sender
    // key and hand it to the members still here, so the leaver's copy of the
    // chain cannot read what follows.
    if !live && !group_key {
        network::rotate_sender_key_if_stale(channel_id, user_id, &signal, &tcp_tx).await;
    }

    // The id travels inside the ciphertext, so our own echo below and every
    // receiver's copy file the message under the same one.
    let message_id = crypto::new_message_id();
    let extras = checked_extras(reply_to, thread, file, fwd, event)?;
    let payload = crypto::envelope_with(&message_id, &content, ttl_secs, &extras);
    // One the relay would refuse as too large, sealed as it goes (a forward of a long message,
    // say: the composer counts only what is typed), goes nowhere, kept copy and all, and its
    // row says so: the relay's refusal would name no message (`EarlyPost::fits`)
    if !voipc_crypto::group_state::EarlyPost::fits(payload.len(), group_key) {
        let too_large = voipc_crypto::group_state::EarlyPost::TOO_LARGE;
        // An edit, a reaction: no row of its own to mark, and none done
        if extras.event.is_some() {
            return Err(too_large.into());
        }
        network::emit_server(
            &app_handle,
            &server,
            "channel-chat-message",
            serde_json::json!({
                "channel_id": channel_id,
                "user_id": user_id,
                "username": username,
                "content": content,
                "timestamp": crypto::now_ms(),
                "message_id": message_id,
                "ttl_secs": ttl_secs,
                "reply_to": extras.reply,
                "thread": extras.thread,
                "file": extras.file,
                "fwd": extras.fwd,
                "event": extras.event,
                "encrypted": true,
                "not_sent": too_large,
            }),
        );
        return Ok(());
    }

    // A channel with a log keeps it for its members too (cloud copies on),
    // whether or not anybody is here to read it now. Under the group key a text
    // channel's copy waits for the post to go out, under the epoch it goes under
    // (`GkOut::released`); a voice room's log stays on its old chains (open choice 26).
    let log = channels
        .lock()
        .ok()
        .and_then(|c| {
            c.iter()
                .find(|ch| ch.channel_id == channel_id)
                .map(|ch| ch.log.clone())
        })
        .unwrap_or_default();
    let now = crypto::now_ms();
    let kept_later = group_key && text && account.is_some() && !log.is_empty();
    if let Some(link) = account.as_ref().filter(|_| !kept_later) {
        let a = link
            .session()
            .outgoing_channel(&log, payload.clone(), now, ttl_secs);
        crate::account::run(&app_handle, &server, &tcp_tx, a).await;
    }

    if group_key {
        let kept = kept_later.then_some((log, now, ttl_secs));
        crate::gk_net::post(&gk, channel_id, &payload, kept).await?;
        // Their own row shows it as sent; `gk-post-dropped` says so if it could not go.
        network::emit_server(
            &app_handle,
            &server,
            "channel-chat-message",
            serde_json::json!({
                "channel_id": channel_id,
                "user_id": user_id,
                "username": username,
                "content": content,
                "timestamp": now,
                "message_id": message_id,
                "ttl_secs": ttl_secs,
                "reply_to": extras.reply,
                "thread": extras.thread,
                "file": extras.file,
                "fwd": extras.fwd,
                "event": extras.event,
                "encrypted": true,
            }),
        );
        return Ok(());
    }

    if live {
        let out = with_keys(&signal, |stores, keying| {
            keying.live_post(stores, channel_id, payload, now)
        })
        .ok_or("E2E encryption not initialized")??;
        network::run_live(
            &app_handle,
            &server,
            &tcp_tx,
            &signal,
            account.as_deref(),
            out,
        )
        .await;
        // Their own row shows it as sent: the check and the keys are the app's to do, and
        // `channel-undelivered` says so if they cannot be.
        network::emit_server(
            &app_handle,
            &server,
            "channel-chat-message",
            serde_json::json!({
                "channel_id": channel_id,
                "user_id": user_id,
                "username": username,
                "content": content,
                "timestamp": now,
                "message_id": message_id,
                "ttl_secs": ttl_secs,
                "reply_to": extras.reply,
                "thread": extras.thread,
                "file": extras.file,
                "fwd": extras.fwd,
                "event": extras.event,
                "encrypted": true,
            }),
        );
        return Ok(());
    }

    // Try encrypted channel message via Sender Keys
    // Only once we have handed our sender key to somebody in this channel. The
    // guard drops at the end of this statement, before the encrypt locks again.
    let ready = match signal.lock() {
        Ok(sig) if !sig.initialized => Err("not initialized"),
        Ok(sig) if !sig.channels.anyone_holds_our_key(channel_id) => {
            Err("no sender keys distributed")
        }
        Ok(_) => Ok(()),
        Err(_) => Err("signal lock poisoned"),
    };
    let encrypted_result = ready.map_err(String::from).and_then(|()| {
        encrypt_group(&signal, user_id, channel_id, &payload)
            .map_err(|e| format!("group encryption: {e}"))
    });

    match encrypted_result {
        Ok(ciphertext) => {
            tracing::info!(channel_id, "sending encrypted channel message");
            network::send_tcp_message(
                &tcp_tx,
                &ClientMessage::SendEncryptedChannelMessage {
                    channel_id,
                    ciphertext,
                },
            )
            .await?;

            // Emit locally for the sender — the server excludes us from the
            // encrypted channel broadcast (we can't decrypt our own sender key ciphertext).
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            network::emit_server(
                &app_handle,
                &server,
                "channel-chat-message",
                serde_json::json!({
                    "channel_id": channel_id,
                    "user_id": user_id,
                    "username": username,
                    "content": content,
                    "timestamp": timestamp,
                    "message_id": message_id,
                    "ttl_secs": ttl_secs,
                    "reply_to": extras.reply,
                    "thread": extras.thread,
                    "file": extras.file,
                    "fwd": extras.fwd,
                    "event": extras.event,
                    "encrypted": true,
                }),
            );
            Ok(())
        }
        Err(reason) => {
            tracing::info!(
                channel_id,
                "encryption not ready ({}), queueing message",
                reason
            );
            // Queue the message — it will be sent when sender key distribution completes
            {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.pending_messages.push(PendingMessage {
                    target: PendingTarget::Channel { channel_id },
                    id: message_id.clone(),
                    content: content.clone(),
                    ttl_secs,
                    extras: extras.clone(),
                    queued_at: std::time::Instant::now(),
                });
            }

            // Show the message locally immediately (optimistic display)
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            network::emit_server(
                &app_handle,
                &server,
                "channel-chat-message",
                serde_json::json!({
                    "channel_id": channel_id,
                    "user_id": user_id,
                    "username": username,
                    "content": content,
                    "timestamp": timestamp,
                    "message_id": message_id,
                    "ttl_secs": ttl_secs,
                    "reply_to": extras.reply,
                    "thread": extras.thread,
                    "file": extras.file,
                    "fwd": extras.fwd,
                    "event": extras.event,
                    "pending": true,
                }),
            );
            Ok(())
        }
    }
}

/// Everything a message carries beside its text, checked as a receiver
/// will check it (`checked_file`): a forwarded message's label, or an
/// event, which would otherwise arrive as no label, or as a placeholder.
pub(crate) fn checked_extras(
    reply: Option<String>,
    thread: Option<String>,
    file: Option<serde_json::Value>,
    fwd: Option<serde_json::Value>,
    event: Option<serde_json::Value>,
) -> Result<crypto::Extras, String> {
    let fwd = fwd
        .map(|f| voipc_crypto::Forwarded::checked(&f).ok_or("invalid fwd"))
        .transpose()?;
    let event = event
        .map(|e| {
            e.as_object()
                .and_then(voipc_crypto::ChatEvent::checked)
                .ok_or("invalid event")
        })
        .transpose()?;
    Ok(crypto::Extras {
        reply,
        thread,
        file: checked_file(file.as_ref())?,
        fwd,
        event,
    })
}

/// Send a direct message to another user.
/// Tries pairwise Signal encryption if session exists, queues if not ready.
// A command's arguments are the fields of its call from the front end
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn send_direct_message(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    server: String,
    target_user_id: u32,
    content: String,
    // Seconds this message is meant to live. A direct message has no channel to
    // take a policy from, so this is the sender's own timer for that
    // conversation; it rides inside the envelope like a channel message's does.
    ttl_secs: Option<u32>,
    reply_to: Option<String>,
    thread: Option<String>,
    file: Option<serde_json::Value>,
    fwd: Option<serde_json::Value>,
    event: Option<serde_json::Value>,
) -> Result<(), String> {
    let (tcp_tx, own_user_id, own_username, signal, account) = {
        let conns = state.connections.read().await;
        let connection = conn(&conns, &server)?;
        (
            connection.tcp_tx.clone(),
            connection.user_id,
            connection.username.clone(),
            connection.signal.clone(),
            connection.account.clone(),
        )
    };

    // A direct message used to be raw UTF-8 inside the pairwise ciphertext,
    // which left nowhere to put a destruction timer. It is the same envelope a
    // channel message uses now — which also gives a DM the id it never had, and
    // costs nothing on the far side: `open_envelope` reads plain text as text.
    let message_id = crypto::new_message_id();
    let extras = checked_extras(reply_to, thread, file, fwd, event)?;
    let payload = crypto::envelope_with(&message_id, &content, ttl_secs, &extras);

    // Between two accounts, and with cloud copies on, it is kept for them too:
    // whether or not they are here to get it now.
    if let Some(link) = &account {
        let a =
            link.session()
                .outgoing_dm(target_user_id, payload.clone(), crypto::now_ms(), ttl_secs);
        crate::account::run(&app_handle, &server, &tcp_tx, a).await;
    }

    // Try encrypted direct message via pairwise Signal session
    // The guard drops at the end of this statement, before the encrypt locks again
    let ready = match signal.lock() {
        Ok(sig) if sig.initialized && sig.established_sessions.contains(&target_user_id) => Ok(()),
        Ok(_) => Err("no session"),
        Err(_) => Err("signal lock poisoned"),
    };
    let encrypted_result = ready.map_err(String::from).and_then(|()| {
        encrypt_pairwise(&signal, target_user_id, &payload)
            .map_err(|e| format!("pairwise encryption: {e}"))
    });

    match encrypted_result {
        Ok((ciphertext, message_type)) => {
            tracing::info!(target_user_id, "sending encrypted direct message");
            network::send_tcp_message(
                &tcp_tx,
                &ClientMessage::SendEncryptedDirectMessage {
                    target_user_id,
                    ciphertext,
                    message_type,
                },
            )
            .await?;

            // Emit locally for the sender — the server echo of encrypted DMs
            // cannot be decrypted by the sender (ratchet has advanced).
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            network::emit_server(
                &app_handle,
                &server,
                "direct-chat-message",
                serde_json::json!({
                    "from_user_id": own_user_id,
                    "from_username": own_username,
                    "to_user_id": target_user_id,
                    "content": content,
                    "timestamp": timestamp,
                    "message_id": message_id,
                    "ttl_secs": ttl_secs,
                    "reply_to": extras.reply,
                    "thread": extras.thread,
                    "file": extras.file,
                    "fwd": extras.fwd,
                    "event": extras.event,
                    "encrypted": true,
                }),
            );
            Ok(())
        }
        Err(reason) => {
            tracing::info!(
                target_user_id,
                "encryption not ready ({}), queueing DM",
                reason
            );
            // Queue the message — it will be sent when pairwise session is established
            let ask_session = {
                let mut sig = signal.lock().unwrap_or_else(PoisonError::into_inner);
                sig.pending_messages.push(PendingMessage {
                    target: PendingTarget::Direct { target_user_id },
                    id: message_id.clone(),
                    content: content.clone(),
                    ttl_secs,
                    extras: extras.clone(),
                    queued_at: std::time::Instant::now(),
                });
                !sig.established_sessions.contains(&target_user_id)
                    && sig.pending_sessions.insert(target_user_id)
            };
            // Rosters only start one with people our rooms told us of
            if ask_session {
                network::send_tcp_message(
                    &tcp_tx,
                    &ClientMessage::RequestPreKeyBundle { target_user_id },
                )
                .await?;
            }

            // Show the message locally immediately (optimistic display)
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            network::emit_server(
                &app_handle,
                &server,
                "direct-chat-message",
                serde_json::json!({
                    "from_user_id": own_user_id,
                    "from_username": own_username,
                    "to_user_id": target_user_id,
                    "content": content,
                    "timestamp": timestamp,
                    "message_id": message_id,
                    "ttl_secs": ttl_secs,
                    "reply_to": extras.reply,
                    "thread": extras.thread,
                    "file": extras.file,
                    "fwd": extras.fwd,
                    "event": extras.event,
                    "pending": true,
                }),
            );
            Ok(())
        }
    }
}

/// Hand recent channel chat to a newcomer: JSON `{ v, messages }` encrypted
/// with the pairwise Signal session (the frontend picked and trimmed the
/// messages; the server relays the ciphertext blind).
#[tauri::command]
pub async fn send_channel_history(
    state: State<'_, AppState>,
    server: String,
    channel_id: u32,
    target_user_id: u32,
    messages: serde_json::Value,
    // The ask came sealed, so the answer goes the same way: as a direct message.
    sealed: Option<bool>,
) -> Result<(), String> {
    // The channel travels inside the ciphertext, not only on the envelope the
    // server writes — see voipc_crypto::envelope::history_payload.
    let payload = voipc_crypto::history_payload(channel_id, &messages);
    if payload.len() > voipc_protocol::codec::MAX_RELAY_CIPHERTEXT {
        return Err("history payload too large".into());
    }
    let (tcp_tx, signal) = {
        let conns = state.connections.read().await;
        let connection = conn(&conns, &server)?;
        (connection.tcp_tx.clone(), connection.signal.clone())
    };
    if signal
        .lock()
        .map_err(|e| e.to_string())?
        .channels
        .live_pins_out()
    {
        return Err("the pins are not in yet".into());
    }
    if sealed.unwrap_or(false) {
        let now = crypto::now_ms();
        let frame = with_keys(&signal, |stores, keying| {
            keying.live_seal_answer(stores, channel_id, target_user_id, &messages, now)
        })
        .ok_or("E2E encryption not initialized")?
        .map_err(|e| format!("encryption failed: {e}"))?;
        return network::send_tcp_message(&tcp_tx, &frame).await;
    }
    let (ciphertext, message_type) = encrypt_pairwise(&signal, target_user_id, &payload)
        .map_err(|e| format!("encryption failed: {e}"))?;

    network::send_tcp_message(
        &tcp_tx,
        &ClientMessage::SendChannelHistory {
            channel_id,
            target_user_id,
            ciphertext,
            message_type,
        },
    )
    .await
}

/// Tell the server whether we answer requests for recent channel chat, so a
/// member list can show who asking would reach. The one thing about chat the
/// server is told — and it has always seen the requests themselves go past.
#[tauri::command]
pub async fn set_history_sharing(state: State<'_, AppState>, enabled: bool) -> Result<(), String> {
    // Every server we are on. None, or a dead link, is not a failure: the flag
    // is sent again on the next connect, from the config the settings toggle
    // has already written.
    for connection in state.connections.read().await.values() {
        // A switch that does not count here is no news to this relay
        if !enabled || connection.may_share() {
            let _ = network::send_tcp_message(
                &connection.tcp_tx,
                &ClientMessage::SetHistorySharing { enabled },
            )
            .await;
        }
        // The same consent hands our older keys to who joins a channel's log.
        if let Some(link) = &connection.account {
            link.session().set_share(enabled);
        }
    }
    Ok(())
}

/// Whether a history ask for a channel goes sealed, as a direct message (plan 2k: the
/// history hand-off, DM path), where the new-member wait lets it: on the live path, in a text
/// channel, and in a voice room under the group key (`gk_on`), where no sender key comes for
/// the old ask to wait on and no bundle was asked at the join. Elsewhere plain frames ask.
/// The browser's `historyAskSealed`.
pub(super) fn history_goes_sealed(live: bool, text: bool, gk_on: bool) -> bool {
    live && (text || gk_on)
}
