//! One QUIC session from start to end: binding it to its TLS channel, starting the relay
//! session behind it, and pumping its control stream.

use super::*;
use crate::video_link::ViewerLink;

/// A viewer's camera queue (1.17), in fragments, apart from the share's and as large: a delta
/// is let in only with room left for a whole keyframe behind it (`VideoAdmission`), and nine
/// cameras' frames come interleaved.
pub(crate) const CAMERA_QUEUE: usize = 512;

/// What every client session starts from, whichever transport carries it
/// (this QUIC bridge or the TCP tunnel): the control handler on one end of an
/// in-process duplex, the relay's queue of media for this client, and the
/// session id once it authenticated.
pub(crate) struct SessionStart {
    pub handler: JoinHandle<()>,
    /// The transport's end of the control duplex.
    pub bridge: DuplexStream,
    pub media_rx: mpsc::Receiver<Bytes>,
    pub sid_rx: oneshot::Receiver<SessionId>,
    /// The session's video link as a viewer (`video_link`), for the transport's media
    /// pumps; the session holds it from its authentication on, before `sid_rx` says so.
    pub link: Arc<ViewerLink>,
}

/// Start the control handler for a new session. It starts now, so its 5 s
/// authentication deadline covers the client opening its control channel as
/// well.
pub(crate) fn start_session(
    label: &str,
    peer: IpAddr,
    state: &Arc<ServerState>,
    binding: Option<[u8; BIND_LEN]>,
) -> SessionStart {
    let (handler_end, bridge) = tokio::io::duplex(65536);
    let (media_tx, media_rx) = mpsc::channel::<Bytes>(512);
    let (sid_tx, authenticated) = oneshot::channel::<SessionId>();
    let (told, sid_rx) = oneshot::channel::<SessionId>();
    let link = Arc::new(ViewerLink::default());
    let handler = tokio::spawn(session::handle_connection(
        handler_end,
        label.to_string(),
        peer,
        media_tx,
        sid_tx,
        state.clone(),
        binding,
    ));
    // The session takes the link before the transport hears of it, so whatever its media
    // pumps ask for this viewer and what it asks itself go through one link
    tokio::spawn({
        let (state, link) = (state.clone(), link.clone());
        async move {
            let Ok(session_id) = authenticated.await else {
                return; // authentication failed: `sid_rx` ends with it
            };
            link.set_viewer(session_id);
            if let Some(mut session) = state.sessions.get_mut(&session_id) {
                session.carry_video_on(link);
            }
            let _ = told.send(session_id);
        }
    });
    SessionStart {
        handler,
        bridge,
        media_rx,
        sid_rx,
        link,
    }
}

/// Bridge one QUIC session onto the control handler and the media relay
/// until either side goes away.
pub(super) async fn run_session(connection: Connection, state: Arc<ServerState>, peer: SocketAddr) {
    let label = format!("quic:{}", peer.ip());
    // Addresses and names only at debug: the default log keeps no record of
    // who connected from where (the relay knows as little as it can)
    debug!(peer = %label, "session established");
    let limits = state.limits.clone();

    let SessionStart {
        mut handler,
        bridge: bridge_end,
        media_rx,
        sid_rx,
        link,
    } = start_session(&label, peer.ip(), &state, quic_binding(&connection));

    let (video_tx, video_rx) = mpsc::channel::<Bytes>(512);
    // Its cameras' own queue and writer (1.17), so a camera never takes the share's room
    let (camera_tx, camera_rx) = mpsc::channel::<Bytes>(CAMERA_QUEUE);
    // The control leg is kept apart from the media pumps: it is the one that
    // still has something to deliver when a session ends, and waiting for
    // "any pump" would not wait for it. On a kick the media relay ends first
    // (cleanup drops the session's sender before the handler returns), so
    // that wait used to return at once and abort the control leg mid-flush —
    // the client then saw a dead connection instead of the kick reason.
    let mut control = tokio::spawn(pump_control(connection.clone(), bridge_end));
    let mut pumps = JoinSet::new();
    pumps.spawn(pump_media_out(
        DatagramSink::Quic(connection.clone()),
        media_rx,
        video_tx,
        Some(camera_tx),
        KeyframeHook::Core(state.clone()),
        false,
        Some(link.clone()),
    ));
    pumps.spawn(pump_video_streams(
        connection.clone(),
        video_rx,
        Some(link.clone()),
    ));
    pumps.spawn(pump_camera_streams(
        connection.clone(),
        camera_rx,
        Some(link.clone()),
    ));
    pumps.spawn(pump_media_in(connection.clone(), sid_rx, state));

    // Let the control leg deliver what the handler queued last (a kick or ban
    // reason): it drains the duplex, FINs the stream and waits for the ack
    // before ending (see pump_control).
    let drain = Duration::from_secs(2);
    let ended = tokio::select! {
        _ = &mut control => {
            debug!(peer = %label, "control leg ended");
            "control stream ended"
        }
        _ = pumps.join_next() => {
            debug!(peer = %label, "media leg ended");
            let _ = tokio::time::timeout(drain, &mut control).await;
            "media leg ended"
        }
        _ = &mut handler => {
            debug!(peer = %label, "control handler ended");
            let _ = tokio::time::timeout(drain, &mut control).await;
            "handler ended"
        }
        e = connection.closed() => {
            debug!(peer = %label, "session closed: {e}");
            match e {
                ConnectionError::TimedOut => "timed out",
                ConnectionError::ApplicationClosed(_) | ConnectionError::ConnectionClosed(_) => {
                    "closed by peer"
                }
                ConnectionError::LocallyClosed => "closed here",
                _ => "QUIC error",
            }
        }
    };
    limits.count("ended", ended);

    // Aborting the pumps drops the bridge end of the duplex: the control
    // handler sees EOF and runs its normal session cleanup.
    control.abort();
    pumps.shutdown().await;
    // A lingering close, as the tunnel has. The ack above says the peer's QUIC has the last
    // message, not that anything has read it, and closing throws away what is unread: on a
    // busy machine the page lost its answer in 1 of 5 tries. Whoever got it closes this
    // themselves. Not on this task: it would hold a pre-authentication slot.
    tokio::spawn(async move {
        let _ = tokio::time::timeout(LINGER, connection.closed()).await;
        connection.close(VarInt::from_u32(0), b"");
    });
    handler_gone(handler, &label).await;
    debug!(peer = %label, "session ended");
}

/// Waits for a session's control handler, whose bridge is gone, and stops one that does not
/// end by itself. It is gone when this returns, and has moved its connection's slot back to
/// the pre pool (`session::CleanupGuard`), which the transport then takes it out of.
pub(crate) async fn handler_gone(mut handler: JoinHandle<()>, label: &str) {
    if handler.is_finished() {
        return;
    }
    if tokio::time::timeout(HANDLER_END, &mut handler)
        .await
        .is_err()
    {
        warn!(peer = %label, "control handler did not exit after EOF, aborting");
        handler.abort();
        let _ = handler.await;
    }
}

/// How long a control handler may take for its session's cleanup.
const HANDLER_END: Duration = Duration::from_secs(10);

/// How long a finished session's connection waits for its peer to close it.
pub(super) const LINGER: Duration = Duration::from_secs(5);

/// This QUIC connection's exporter (`voipc_crypto::bind`), which the client reads from its
/// end of the same TLS session. None only if TLS failed to give one: every proof that
/// needs it is then refused.
pub(crate) fn quic_binding(connection: &Connection) -> Option<[u8; BIND_LEN]> {
    let mut out = [0u8; BIND_LEN];
    connection
        .export_keying_material(&mut out, EXPORTER_LABEL, &[])
        .ok()
        .map(|()| out)
}

/// The same, for the TCP fallback's TLS session.
pub(crate) fn tls_binding(conn: &rustls::ServerConnection) -> Option<[u8; BIND_LEN]> {
    conn.export_keying_material([0u8; BIND_LEN], EXPORTER_LABEL, Some(&[]))
        .ok()
}

/// Control leg: the client's single bidirectional stream carries the native
/// control framing byte for byte.
pub(super) async fn pump_control(connection: Connection, bridge_end: DuplexStream) {
    let (mut quic_send, mut quic_recv) = match connection.accept_bi().await {
        Ok(stream) => stream,
        Err(e) => {
            debug!("no control stream: {e}");
            return;
        }
    };
    // Replies must not wait behind video frames, which go out in order.
    quic_send.set_priority(1);
    let (mut bridge_read, mut bridge_write) = tokio::io::split(bridge_end);
    tokio::select! {
        r = tokio::io::copy(&mut quic_recv, &mut bridge_write) => debug!("client → server control ended: {r:?}"),
        r = tokio::io::copy(&mut bridge_read, &mut quic_send) => {
            debug!("server → client control ended: {r:?}");
            // The handler hung up: FIN the stream and wait for the client's
            // ack, so its last message (a Disconnected reason) is not
            // discarded when the connection is closed right after.
            let _ = tokio::time::timeout(Duration::from_secs(2), quic_send.finish()).await;
        }
    }
}

/// The next frame on a stream of the pool's links (`pool::POOL_PATH`,
/// `pool::VIEW_PATH`): a big-endian u32 length, then that many bytes, at most
/// `max`. A longer one is `Malformed` before any of it is read. Reads no
/// further than the frame's end and keeps what it read in `buf`, so a read
/// dropped halfway (by a `select!` or a timeout) loses nothing: the next call
/// on the same `buf` goes on from there. The caller bounds the wait.
#[allow(
    dead_code,
    reason = "the pool (pool.rs) and the edge role (edge.rs) read with it"
)]
pub(crate) async fn read_frame<R: AsyncRead + Unpin>(
    recv: &mut R,
    buf: &mut BytesMut,
    max: usize,
) -> std::result::Result<Vec<u8>, NoFrame> {
    loop {
        let need = match buf.get(..4) {
            None => 4 - buf.len(),
            Some(head) => {
                let len = u32::from_be_bytes(head.try_into().expect("4 bytes")) as usize;
                if len > max {
                    return Err(NoFrame::Malformed);
                }
                if buf.len() >= 4 + len {
                    return Ok(buf.split_to(4 + len)[4..].to_vec());
                }
                4 + len - buf.len()
            }
        };
        buf.reserve(need);
        match recv.read_buf(&mut (&mut *buf).limit(need)).await {
            Ok(0) | Err(_) => return Err(NoFrame::Closed),
            Ok(_) => {}
        }
    }
}
