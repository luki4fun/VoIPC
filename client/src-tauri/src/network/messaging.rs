//! Chat arriving on this connection: channel posts, direct messages, pokes and history, opened
//! with the keys e2e.rs keeps, and a direct message that found nobody.

use super::*;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::UserId;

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
