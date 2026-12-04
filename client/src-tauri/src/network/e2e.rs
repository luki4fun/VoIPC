//! Keying on this connection: prekey bundles answered or missing, and the sender and media keys
//! others hand us.

use super::*;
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
