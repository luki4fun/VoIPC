//! A connection's frames before it is a session: reading one, writing one, and refusing
//! an old client in words it understands.

use super::*;

/// The protocol version a client's first frame names, read the way every
/// version since v2 lays it out: for a client older than this server, whose
/// `Authenticate` no longer decodes, so it can still be told to update.
pub(super) fn legacy_protocol_version(payload: &[u8]) -> Option<u32> {
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    enum First {
        Authenticate {
            username: String,
            protocol_version: u32,
        },
    }
    postcard::take_from_bytes::<First>(payload).ok().map(
        |(
            First::Authenticate {
                protocol_version, ..
            },
            _,
        )| protocol_version,
    )
}

/// Why no frame came (`read_frame`).
pub(crate) enum NoFrame {
    Closed,
    TimedOut,
    Malformed,
}

/// The next whole frame on a connection not split into reader and writer yet
/// (the sign-in), within `wait`.
pub(crate) async fn read_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut BytesMut,
    wait: Duration,
) -> std::result::Result<Vec<u8>, NoFrame> {
    let read = async {
        loop {
            match try_decode_frame(buf) {
                Ok(Some(payload)) => return Ok(payload),
                Ok(None) => {}
                Err(_) => return Err(NoFrame::Malformed),
            }
            match stream.read_buf(buf).await {
                Ok(0) | Err(_) => return Err(NoFrame::Closed),
                Ok(_) => {}
            }
        }
    };
    tokio::time::timeout(wait, read)
        .await
        .map_err(|_| NoFrame::TimedOut)?
}

/// One message on a connection not split yet (the sign-in).
pub(crate) async fn write_msg<S: AsyncWrite + Unpin>(
    stream: &mut S,
    msg: &ServerMessage,
) -> Result<()> {
    stream.write_all(&encode_server_msg(msg)?).await?;
    Ok(())
}

pub(super) async fn refuse<S: AsyncWrite + Unpin>(stream: &mut S, reason: &str) -> Result<()> {
    write_msg(
        stream,
        &ServerMessage::AuthError {
            reason: reason.to_string(),
        },
    )
    .await
}

/// A client of another protocol, told which side has to update. Clients only
/// ever stop reconnecting on the words "version mismatch", so both forms carry
/// them; one before protocol 12 cannot decode `Refused`.
pub(super) async fn refuse_version<S: AsyncWrite + Unpin>(
    stream: &mut S,
    client_protocol: u32,
) -> Result<()> {
    let text = if client_protocol > PROTOCOL_VERSION {
        format!("version mismatch: this server runs VoIPC {APP_VERSION} (protocol {PROTOCOL_VERSION}), older than your app — the server needs an update")
    } else {
        format!("version mismatch: this server runs VoIPC {APP_VERSION} (protocol {PROTOCOL_VERSION}) — please update your app")
    };
    if client_protocol < FIRST_STRUCTURED_REFUSAL {
        return refuse(stream, &text).await;
    }
    let refused = ServerMessage::Refused {
        code: REFUSED_VERSION,
        server_protocol: PROTOCOL_VERSION,
        server_version: APP_VERSION.into(),
        text,
    };
    write_msg(stream, &refused).await
}
