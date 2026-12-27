//! Relays that differ from us: which protocol an older one speaks, a guest's sign-in where it
//! keeps no accounts, and the refusals the page explains.

use super::*;

#[cfg(test)]
mod tests;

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

/// A guest's keys for one connect attempt, kept in `signal`: a fresh identity (ephemeral by
/// design), its pre-keys, and the bundle the relay hands to peers. Made before dialing and off
/// the async workers, as the browser does (`connecting.ts`): the relay gives the first frame
/// 5 s from the session's start, and this took half a second of them on a busy machine.
pub(super) async fn guest_keys(
    signal: &Arc<std::sync::Mutex<SignalState>>,
) -> Result<PreKeyBundleData, String> {
    let signal = signal.clone();
    tokio::task::spawn_blocking(move || {
        init_signal(&signal, &voipc_crypto::generate_identity_key_pair())
    })
    .await
    .map_err(|e| format!("failed to make the guest's keys: {e}"))?
}

/// A guest's `Authenticate`, with the bundle of its keys (`guest_keys`), and the relay's answer.
pub(super) async fn guest_sign_in<S: AsyncWrite + Unpin, R: AsyncRead + Unpin>(
    d: &super::connect::Dial<'_>,
    bundle: PreKeyBundleData,
    signal: &Arc<std::sync::Mutex<SignalState>>,
    control_send: &mut S,
    control_recv: &mut R,
    buf: &mut BytesMut,
    proto: u32,
) -> Result<(u32, u32, Option<FileLimits>, Option<EmoteAccess>, bool), Refusal> {
    let (app_handle, address) = (d.app, d.address);
    send_guest_auth(control_send, d.username, proto, bundle).await?;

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
                    // Its kind only: the message itself can name channels and people, and this
                    // log goes into problem reports
                    let said = format!("{other:?}");
                    let kind = said.split([' ', '(', '{']).next().unwrap_or_default();
                    warn!("unexpected message during auth: {kind}");
                }
            }
        }
    }
}

/// A guest's `Authenticate`, carrying the bundle it is handed: no key work here, so it goes out
/// as soon as the link is up.
async fn send_guest_auth<S: AsyncWrite + Unpin>(
    control_send: &mut S,
    username: &str,
    proto: u32,
    bundle: PreKeyBundleData,
) -> Result<(), String> {
    let auth_msg = ClientMessage::Authenticate {
        username: username.to_string(),
        protocol_version: proto,
        app_version: APP_VERSION.to_string(),
        identity_key: Some(bundle.identity_key.clone()),
        prekey_bundle: Some(bundle),
        account: None,
    };
    // Authenticate has one shape at every protocol (COMPATIBILITY.md §1)
    let data = encode_client_msg(&auth_msg).map_err(|e| format!("Failed to encode auth: {}", e))?;
    control_send
        .write_all(&data)
        .await
        .map_err(|e| format!("Failed to send auth: {}", e))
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
