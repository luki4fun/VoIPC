//! Relays that differ from us: which protocol an older one speaks, a guest's sign-in where it
//! keeps no accounts, and the refusals the page explains.

use super::*;

/// Send a client message over the control stream.
/// Why a connect attempt ended without a session: a relay of an older
/// protocol that named the one to speak instead (1.6), or anything else.
pub(crate) enum Refusal {
    Older { protocol: u32, version: String },
    Failed(String),
}

impl From<String> for Refusal {
    fn from(e: String) -> Self {
        Refusal::Failed(e)
    }
}

impl From<&str> for Refusal {
    fn from(e: &str) -> Self {
        Refusal::Failed(e.into())
    }
}

/// A refusal on the first try (at our own protocol) by a relay whose
/// protocol this app still speaks.
pub(crate) fn older_relay(msg: &ServerMessage, proto: u32) -> Option<Refusal> {
    match msg {
        ServerMessage::Refused {
            code: REFUSED_VERSION,
            server_protocol,
            server_version,
            ..
        } if proto == PROTOCOL_VERSION
            && (OLDEST_RELAY_PROTOCOL..PROTOCOL_VERSION).contains(server_protocol) =>
        {
            Some(Refusal::Older {
                protocol: *server_protocol,
                version: server_version.clone(),
            })
        }
        _ => None,
    }
}

/// A guest's `Authenticate`, and the relay's answer.
#[allow(clippy::too_many_arguments)]
pub(super) async fn guest_sign_in<S: AsyncWrite + Unpin, R: AsyncRead + Unpin>(
    app_handle: &tauri::AppHandle,
    address: &str,
    username: &str,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    control_send: &mut S,
    control_recv: &mut R,
    buf: &mut BytesMut,
    proto: u32,
) -> Result<(u32, u32, Option<FileLimits>, Option<EmoteAccess>, bool), Refusal> {
    let (identity_key, prekey_bundle) = {
        let bundle = init_signal(signal, &voipc_crypto::generate_identity_key_pair())?;
        (Some(bundle.identity_key.clone()), Some(bundle))
    };
    let auth_msg = ClientMessage::Authenticate {
        username: username.to_string(),
        protocol_version: proto,
        app_version: APP_VERSION.to_string(),
        identity_key,
        prekey_bundle,
        account: None,
    };
    // Authenticate has one shape at every protocol (COMPATIBILITY.md §1)
    let data = encode_client_msg(&auth_msg).map_err(|e| format!("Failed to encode auth: {}", e))?;
    control_send
        .write_all(&data)
        .await
        .map_err(|e| format!("Failed to send auth: {}", e))?;

    // Read until we get the Authenticated or AuthError response
    loop {
        let n = tokio::time::timeout(CONNECT_TIMEOUT, control_recv.read_buf(buf))
            .await
            .map_err(|_| "Timed out waiting for the authentication response".to_string())?
            .map_err(|e| format!("Failed to read auth response: {}", e))?;

        if n == 0 {
            return Err("Server closed connection during authentication".into());
        }

        // Every frame that has arrived, not just the first
        while let Some(payload) =
            try_decode_frame(buf).map_err(|e| format!("Frame decode error: {}", e))?
        {
            let msg = decode_server_msg_from(&payload, proto)
                .map_err(|e| format!("Failed to decode response: {}", e))?;

            match msg {
                ServerMessage::Authenticated {
                    user_id,
                    session_id,
                    accounts,
                    files,
                    emotes,
                    ..
                } => {
                    // A guest holds no privileges, so where there are accounts their
                    // switch does not count.
                    let may_share = may_share_history(proto, accounts.is_some(), None);
                    emit_server(
                        app_handle,
                        address,
                        "share-right",
                        serde_json::json!({ "may": may_share }),
                    );
                    // A guest on a relay with accounts: the UI can offer one.
                    if let Some(accounts) = accounts {
                        emit_server(app_handle, address, "relay-accounts", accounts);
                    }
                    // What a guest keeps of the group key goes by the address it dialled: the
                    // relay id a relay names to a guest is its own word
                    signal
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .gk
                        .set_scope((address.to_string(), None));
                    return Ok((user_id, session_id, files, emotes, may_share));
                }
                ServerMessage::AuthError { reason } => {
                    return Err(format!("Authentication failed: {}", reason).into());
                }
                ServerMessage::Refused { ref text, .. } => {
                    if let Some(older) = older_relay(&msg, proto) {
                        return Err(older);
                    }
                    note_refusal(app_handle, address, &msg);
                    return Err(text.clone().into());
                }
                ServerMessage::AuthStep(AuthStep::AccountRequired { .. }) => {
                    return Err(crate::account::ACCOUNT_REQUIRED.into());
                }
                other => {
                    warn!("unexpected message during auth: {:?}", other);
                }
            }
        }
    }
}

/// A refused connection's facts, for the "update" panel: which version the
/// server runs and which one we do (`update-needed`).
pub(crate) fn note_refusal(app: &tauri::AppHandle, server: &str, msg: &ServerMessage) {
    if let ServerMessage::Refused {
        code,
        server_protocol,
        server_version,
        ..
    } = msg
    {
        emit_server(
            app,
            server,
            "update-needed",
            serde_json::json!({
                "code": code,
                "server_protocol": server_protocol,
                "server_version": server_version,
                "our_protocol": PROTOCOL_VERSION,
                "our_version": APP_VERSION,
            }),
        );
    }
}
