//! Link to the server — the Rust twin of `client/src/web/backend/transport.ts`.
//!
//! QUIC first. One bidirectional stream carries the control channel in the
//! native framing (u32 big-endian length + postcard payload), QUIC datagrams
//! carry voice and screen-audio packets, and each video frame travels on its
//! own unidirectional stream as `[u16 big-endian len][packet]` records — in
//! both directions. Everything rides one UDP flow, so NAT rebinds and address
//! changes are handled by QUIC's connection migration.
//!
//! When something on the way drops UDP, the same session runs through a
//! WebSocket on the server's TLS port instead — the TCP fallback, if the
//! server has `tcp_fallback` on (`crates/voipc-server/src/tunnel.rs` has the
//! wire format). [`connect`] gives QUIC a head start and then races the tunnel
//! against it; whichever connects first carries the session. Either way the
//! rest of the client gets a [`Link`]: control as a byte stream, media through
//! the senders and inputs below.
//!
//! Certificate trust is what it was on TCP: either TOFU pinning of the
//! operator certificate keyed by `host:port` (`accept_invalid_certs`) or the
//! WebPKI roots. Over QUIC the server presents that certificate when the TLS
//! server name is [`NATIVE_SNI`] (browsers get a rotating hash-pinned one
//! instead), so the URL host is `NATIVE_SNI` and a fixed resolver dials the
//! real address. The TLS port presents it to everyone.
//!
//! A relay with an edge pool (1.15) may send a viewer to a media edge for the share
//! it watches: [`connect_edge`] opens that second QUIC connection, which only ever
//! brings that share's sealed frames in (`edge_view.rs` runs it).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use voipc_crypto::bind::{BIND_LEN, EXPORTER_LABEL};
use wtransport::config::{DnsLookupFuture, DnsResolver, QuicTransportConfig};
use wtransport::endpoint::endpoint_side::Client;
use wtransport::tls::client::ServerHashVerification;
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Connection, Endpoint, VarInt};

use voipc_protocol::pool::VIEW_PATH;
use voipc_protocol::video::RecordReader;
use voipc_protocol::ws::{self, Decoder, Message};

/// TLS server name that makes the server present its operator certificate
/// (`crates/voipc-server/src/web.rs::NATIVE_SNI`).
pub const NATIVE_SNI: &str = "voipc-native";

/// Bound for each connect phase (resolve, handshake, control stream, auth).
/// Without a deadline a black-holed host keeps the reconnect loop (and its
/// Cancel button) stuck for minutes.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long QUIC has the connect to itself before the TCP fallback joins the
/// race. A QUIC handshake, the server's address-validation Retry included, is
/// three round trips — far less than this on any link people talk over. With
/// UDP blocked it never finishes, and this is what that costs every connect.
const TCP_HEAD_START: Duration = Duration::from_secs(2);

/// Largest per-frame video stream we accept (a 1080p keyframe is well under 1 MiB).
const MAX_FRAME_STREAM_BYTES: u64 = 8 * 1024 * 1024;

/// What a server without the fallback says to the tunnel, in words: 403 to
/// `GET /voipc` since 1.3, which offers `http/1.1` for files anyway, and no
/// `http/1.1` in the TLS handshake before that.
const NO_FALLBACK: &str = "this server has no TCP fallback (if UDP to it is blocked, \
     its operator can turn on tcp_fallback)";

/// The QUIC handles that outlive the per-stream tasks.
pub struct Quic {
    pub endpoint: Endpoint<Client>,
    pub connection: Connection,
}

impl Quic {
    /// Close the connection and give the endpoint a moment to put
    /// CONNECTION_CLOSE on the wire, so the server frees the username right
    /// away instead of after its 30 s idle timeout.
    pub async fn close(&self) {
        self.connection.close(VarInt::from_u32(0), b"");
        let _ = tokio::time::timeout(Duration::from_millis(500), self.endpoint.wait_idle()).await;
    }
}

/// What carries a session.
pub enum Conn {
    Quic(Quic),
    Tunnel(Tunnel),
}

impl Conn {
    /// Whether the session runs over the TCP fallback.
    pub fn is_tunnel(&self) -> bool {
        matches!(self, Conn::Tunnel(_))
    }

    /// Close so the server frees the username right away rather than after
    /// its idle timeout and a quick reconnect gets "already taken".
    pub async fn close(&mut self) {
        match self {
            Conn::Quic(quic) => quic.close().await,
            Conn::Tunnel(tunnel) => tunnel.close().await,
        }
    }
}

/// An established session: the transport plus its control channel.
pub struct Link {
    pub conn: Conn,
    pub control_send: Box<dyn AsyncWrite + Send + Unpin>,
    pub control_recv: Box<dyn AsyncRead + Send + Unpin>,
    /// This end's TLS exporter (`voipc_crypto::bind`), which a sign-in's proofs are bound
    /// to. The relay reads the same from its end; through a server in between it differs.
    pub binding: Option<[u8; BIND_LEN]>,
}

/// The exporter of a QUIC connection.
fn quic_binding(connection: &Connection) -> Option<[u8; BIND_LEN]> {
    let mut out = [0u8; BIND_LEN];
    connection
        .export_keying_material(&mut out, EXPORTER_LABEL, &[])
        .ok()
        .map(|()| out)
}

/// The exporter of the TCP fallback's TLS session: the same label and (empty) context.
fn tls_binding(conn: &rustls::ClientConnection) -> Option<[u8; BIND_LEN]> {
    conn.export_keying_material([0u8; BIND_LEN], EXPORTER_LABEL, Some(&[]))
        .ok()
}

/// Resolve `host` and connect: QUIC first, the TCP fallback once QUIC has
/// had [`TCP_HEAD_START`] to itself or has failed. The first to connect
/// carries the session; when neither does, the error names both.
///
/// `VOIPC_TRANSPORT=tcp` skips QUIC, to test the fallback without blocking UDP.
/// With the link, the fingerprint pinned on this connect when it was the
/// first sight of the server's certificate, for the person to compare with
/// what the server's operator gives them (`voipc-server cert fingerprint`).
pub async fn connect(
    host: &str,
    port: u16,
    accept_invalid_certs: bool,
) -> Result<(Link, Option<String>), String> {
    let key = tofu_key(host, port);
    let (link, first_sight) = connect_any(host, port, accept_invalid_certs)
        .await
        .map_err(|e| {
            if !accept_invalid_certs
                && e.contains("invalid peer certificate")
                && tofu_was_public(&key)
            {
                format!("{e}. {WAS_PUBLIC}")
            } else {
                e
            }
        })?;
    let pinned = if accept_invalid_certs {
        tofu_pin(&key, &first_sight)
    } else {
        tofu_note_public(&key);
        None
    };
    Ok((link, pinned))
}

/// SHA-256 as the server prints it: colon-separated upper-case hex.
fn fingerprint_text(fp: &[u8]) -> String {
    fp.iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// What one attempt's verifier saw of a certificate never pinned before. Its
/// own, per attempt: the QUIC and TCP attempts race, and only the one that
/// carries the session may be pinned (a loser verified last must not be).
type FirstSight = Arc<std::sync::Mutex<Option<Vec<u8>>>>;

async fn connect_any(
    host: &str,
    port: u16,
    accept_invalid_certs: bool,
) -> Result<(Link, FirstSight), String> {
    let addrs: Vec<SocketAddr> =
        tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
            .await
            .map_err(|_| format!("Timed out resolving {host}"))?
            .map_err(|e| format!("Could not resolve {host}: {e}"))?
            .collect();
    if addrs.is_empty() {
        return Err(format!("No addresses found for {host}"));
    }

    // One budget for every attempt on either transport, so a black-holed
    // address cannot stretch the connect past what the reconnect loop (and
    // its Cancel button) expects.
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    if std::env::var("VOIPC_TRANSPORT").is_ok_and(|t| t == "tcp") {
        info!("VOIPC_TRANSPORT=tcp: skipping QUIC");
        return connect_tunnel(host, port, &addrs, accept_invalid_certs, deadline).await;
    }

    let quic = connect_quic(host, port, &addrs, accept_invalid_certs, deadline);
    tokio::pin!(quic);
    let quic_failed = tokio::select! {
        result = &mut quic => match result {
            Ok(link) => return Ok(link),
            Err(e) => Some(e),
        },
        _ = tokio::time::sleep(TCP_HEAD_START) => None,
    };
    let tcp = connect_tunnel(host, port, &addrs, accept_invalid_certs, deadline);
    tokio::pin!(tcp);
    let both = |quic: String, tcp: String| format!("{quic} (QUIC over UDP). TCP fallback: {tcp}");
    match quic_failed {
        Some(quic) => tcp.await.map_err(|tcp| both(quic, tcp)),
        None => tokio::select! {
            result = &mut quic => match result {
                Ok(link) => Ok(link),
                Err(quic) => tcp.await.map_err(|tcp| both(quic, tcp)),
            },
            result = &mut tcp => match result {
                Ok(link) => {
                    info!("QUIC did not get through within {TCP_HEAD_START:?}, using the TCP fallback");
                    Ok(link)
                }
                Err(tcp) => quic.await.map_err(|quic| both(quic, tcp)),
            },
        },
    }
}

/// The most an address may take while another one is left: one that never answers (an IPv6 path
/// a router drops silently) took the whole deadline, and the next was never tried.
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(3);

/// How long an address may take of what is left until `deadline`; the last one gets all of it.
fn time_for(deadline: Instant, last: bool, most: Duration) -> Duration {
    let left = deadline.saturating_duration_since(Instant::now());
    if last {
        left
    } else {
        left.min(most)
    }
}

/// Open the QUIC connection and the control stream.
///
/// Every resolved address is tried in order, not just the first: a name with
/// both an A and an AAAA record may well have a server listening on only one
/// of the two, and the resolver's order decides which one we see first.
async fn connect_quic(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    accept_invalid_certs: bool,
    deadline: Instant,
) -> Result<(Link, FirstSight), String> {
    let mut last_err = format!("Could not connect to {host}:{port}");
    let mut established = None;
    for (i, &server_addr) in addrs.iter().enumerate() {
        let (tls, sight) = tls_config(host, port, accept_invalid_certs, b"h3")?;
        let config = ClientConfig::builder()
            .with_bind_address(bind_for(server_addr))
            .with_custom_tls_and_transport(tls, media_transport())
            // Keeps NAT mappings alive through silent channels; a vanished
            // server trips the 30 s idle timeout and surfaces as a read error.
            .keep_alive_interval(Some(Duration::from_secs(10)))
            .dns_resolver(Fixed(server_addr))
            .build();
        let endpoint = match Endpoint::client(config) {
            Ok(endpoint) => endpoint,
            Err(e) => {
                last_err = format!("Could not create QUIC endpoint for {server_addr}: {e}");
                warn!("{last_err}");
                continue;
            }
        };

        info!("connecting to {server_addr} over QUIC");
        match tokio::time::timeout(
            time_for(deadline, i + 1 == addrs.len(), ADDRESS_TIMEOUT),
            endpoint.connect(format!("https://{NATIVE_SNI}:{port}/voipc")),
        )
        .await
        {
            Ok(Ok(connection)) => {
                established = Some((endpoint, connection, sight));
                break;
            }
            Ok(Err(e)) => {
                last_err = format!("Could not connect to {host}:{port} ({server_addr}): {e}");
                warn!("{last_err}");
            }
            Err(_) => {
                last_err = format!("Timed out connecting to {host}:{port}");
                warn!("no answer from {server_addr} over QUIC");
            }
        }
    }
    let (endpoint, connection, sight) = established.ok_or(last_err)?;
    info!("QUIC handshake complete (rtt {:?})", connection.rtt());

    let (control_send, control_recv) = tokio::time::timeout(CONNECT_TIMEOUT, async {
        let opening = connection.open_bi().await.map_err(|e| e.to_string())?;
        opening.await.map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "Timed out opening the control stream".to_string())?
    .map_err(|e| format!("Could not open the control stream: {e}"))?;
    // Control messages must not wait behind video frames, which go out in order.
    control_send.set_priority(1);

    let binding = quic_binding(&connection);
    Ok((
        Link {
            conn: Conn::Quic(Quic {
                endpoint,
                connection,
            }),
            control_send: Box::new(control_send),
            control_recv: Box::new(control_recv),
            binding,
        },
        sight,
    ))
}

/// Bind in the server's address family: a v6 wildcard socket is not available
/// everywhere and a v4 one cannot reach a v6 server.
fn bind_for(server_addr: SocketAddr) -> SocketAddr {
    if server_addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    }
    .parse()
    .expect("literal bind address")
}

/// The QUIC settings of a link that carries media in, the relay's and an edge's alike.
/// Each frame we watch comes on a stream of its own, and a stream's credit goes back only once
/// it was read, a round trip later for the sender: 96 is a 60 fps share and nine cameras at
/// 30 fps over about 250 ms (24 held a share and four cameras to what 100 ms let through).
/// What the other end may make us hold is capped by the connection's window, not by the number
/// of streams (by default nothing caps the sum, so a hostile server could park ~155 MB here per
/// open server): see `server_config` in crates/voipc-server/src/web/quic.rs.
fn media_transport() -> QuicTransportConfig {
    let mut transport = QuicTransportConfig::default();
    transport
        .max_concurrent_uni_streams(96u32.into())
        .receive_window((2u32 * 1024 * 1024).into())
        .send_fairness(false)
        .datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);
    transport
}

/// What quinn holds of our media datagrams before it drops the oldest: our
/// voice, our share's audio, position beacons and pings (video goes on
/// streams, never here). quinn sends datagrams ahead of stream data, so they
/// wait only while the link is stalled or the congestion window is spent.
/// 64 KiB held about 8.7 s of voice: after an uplink stall (a Wi-Fi roam, a
/// mobile handover) all of it burst out, the relay's voice budget (55
/// packets a second) let the oldest second through and dropped the newest,
/// and listeners heard speech over a second old. 4 KiB holds about 200 ms of
/// voice with the share's audio beside it (each datagram counts its bytes
/// plus 32), or about 440 ms of voice alone (1.15.0).
const DATAGRAM_SEND_BUFFER: usize = 4 * 1024;

// ── Media edges ──────────────────────────────────────────────────────────

/// Bound for an edge connect: resolving, the handshake and the WebTransport session
/// together. An edge that does not answer within it is reported to the relay at once
/// (`edge_view`), which has other places to send us.
pub const EDGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const EDGE_ADDRESS_TIMEOUT: Duration = Duration::from_secs(2);

/// Connect to a media edge (`ServerMessage::WatchAt`, 1.15): QUIC to `host:port` and the
/// WebTransport session at `pool::VIEW_PATH`, every resolved address in turn as in
/// [`connect_quic`] and with its QUIC settings, within [`EDGE_CONNECT_TIMEOUT`] in all.
///
/// An edge shows everyone the short-lived self-signed certificate a browser pins by
/// hash (`serverCertificateHashes`), and only one of `hashes`, which the relay sent, is
/// trusted here. wtransport's verifier holds it to what a browser does: ECDSA P-256 and
/// at most 14 days of validity. No TOFU pin and no public CA: an edge is the relay's
/// word, and it names the certificate itself.
pub async fn connect_edge(host: &str, port: u16, hashes: &[[u8; 32]]) -> Result<Quic, String> {
    let deadline = Instant::now() + EDGE_CONNECT_TIMEOUT;
    let addrs: Vec<SocketAddr> =
        tokio::time::timeout(EDGE_CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
            .await
            .map_err(|_| format!("Timed out resolving the edge {host}"))?
            .map_err(|e| format!("Could not resolve the edge {host}: {e}"))?
            .collect();
    // The relay sends an IPv6 literal bare; the URL needs its brackets
    let url = if host.contains(':') {
        format!("https://[{host}]:{port}{VIEW_PATH}")
    } else {
        format!("https://{host}:{port}{VIEW_PATH}")
    };
    let mut last_err = format!("No addresses found for the edge {host}");
    for (i, &addr) in addrs.iter().enumerate() {
        let config = ClientConfig::builder()
            .with_bind_address(bind_for(addr))
            .with_custom_tls_and_transport(edge_tls(hashes)?, media_transport())
            .keep_alive_interval(Some(Duration::from_secs(10)))
            .dns_resolver(Fixed(addr))
            .build();
        let endpoint = match Endpoint::client(config) {
            Ok(endpoint) => endpoint,
            Err(e) => {
                last_err = format!("Could not create QUIC endpoint for {addr}: {e}");
                warn!("{last_err}");
                continue;
            }
        };
        let time = time_for(deadline, i + 1 == addrs.len(), EDGE_ADDRESS_TIMEOUT);
        match tokio::time::timeout(time, endpoint.connect(&url)).await {
            Ok(Ok(connection)) => {
                return Ok(Quic {
                    endpoint,
                    connection,
                })
            }
            Ok(Err(e)) => {
                last_err = format!("Could not connect to the edge {host}:{port} ({addr}): {e}");
                warn!("{last_err}");
            }
            Err(_) => last_err = format!("Timed out connecting to the edge {host}:{port}"),
        }
    }
    Err(last_err)
}

/// TLS for an edge: 1.3 and `h3` as for the relay, and a certificate trusted only by
/// its hash.
fn edge_tls(hashes: &[[u8; 32]]) -> Result<rustls::ClientConfig, String> {
    let verifier = ServerHashVerification::new(hashes.iter().map(|hash| Sha256Digest::new(*hash)));
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .map_err(|e| format!("TLS configuration error: {e}"))?
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(verifier))
    .with_no_client_auth();
    config.alpn_protocols = vec![b"h3".to_vec()];
    Ok(config)
}

// ── Media inputs ─────────────────────────────────────────────────────────

/// Server → client media datagrams: QUIC's, or the tunnel's.
pub enum DatagramIn {
    Quic(Connection),
    Tunnel(mpsc::Receiver<Bytes>),
}

impl DatagramIn {
    /// The next datagram; `None` once the link is gone.
    pub async fn recv(&mut self) -> Option<Bytes> {
        match self {
            DatagramIn::Quic(connection) => match connection.receive_datagram().await {
                Ok(datagram) => Some(datagram.payload()),
                Err(e) => {
                    info!("datagram receive ended: {e}");
                    None
                }
            },
            DatagramIn::Tunnel(rx) => rx.recv().await,
        }
    }
}

/// Server → client video records (`[u16 len]`-framed packets), in arrival order: QUIC's
/// per-frame streams read side by side by a task of their own ([`read_side_by_side`]), or the
/// tunnel's messages, one record each.
pub enum VideoIn {
    Quic {
        /// Each read's whole records, one stream's at a time.
        records: mpsc::Receiver<Vec<Vec<u8>>>,
        /// The task that accepts and reads the streams; it ends with this input.
        _reader: AbortOnDrop,
    },
    Tunnel(mpsc::Receiver<Vec<u8>>),
}

/// Batches of records waiting for the video receiver.
const VIDEO_BATCHES_QUEUED: usize = 64;

impl VideoIn {
    pub fn quic(connection: Connection) -> Self {
        let (tx, records) = mpsc::channel(VIDEO_BATCHES_QUEUED);
        let accept = move || {
            let connection = connection.clone();
            async move {
                connection
                    .accept_uni()
                    .await
                    .map_err(|e| info!("video stream accept ended: {e}"))
                    .ok()
            }
        };
        VideoIn::Quic {
            records,
            _reader: AbortOnDrop(tokio::spawn(read_side_by_side(accept, tx))),
        }
    }

    /// The records that arrived next, or `None` once the link is gone. Records are handed on
    /// as they arrive: waiting for a frame's FIN would add its whole transmission time to the
    /// latency. Cancel-safe: what was read waits in the queue.
    pub async fn next(&mut self) -> Option<Vec<Vec<u8>>> {
        match self {
            VideoIn::Tunnel(rx) => rx.recv().await.map(|record| vec![record]),
            VideoIn::Quic { records, .. } => records.recv().await,
        }
    }
}

/// A task that ends when this is dropped.
pub struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Takes each frame stream `accept` gives and reads it on a task of its own, its records to
/// `out` as they come; ends when `accept` gives none (the link is gone), its readers with it.
/// The relay sends a frame's stream per frame, a camera's under the share's priority: read
/// one after another, a share frame whose bytes had come waited behind a camera frame whose
/// stream was accepted first, until that one's last byte (cam-b review F4). How many are read
/// at once is QUIC's bound: `max_concurrent_uni_streams` in [`media_transport`].
async fn read_side_by_side<S, A, F>(mut accept: A, out: mpsc::Sender<Vec<Vec<u8>>>)
where
    A: FnMut() -> F,
    F: std::future::Future<Output = Option<S>>,
    S: AsyncRead + Unpin + Send + 'static,
{
    let mut readers = tokio::task::JoinSet::new();
    while let Some(stream) = accept().await {
        while readers.try_join_next().is_some() {}
        readers.spawn(read_frame_stream(stream, out.clone()));
    }
}

/// One frame stream's records to `out`, until its end. A reset (the relay gave the frame up)
/// ends it: the assembler sees the gap. A stream past [`MAX_FRAME_STREAM_BYTES`] or not made of
/// records is dropped.
async fn read_frame_stream<S: AsyncRead + Unpin>(mut stream: S, out: mpsc::Sender<Vec<Vec<u8>>>) {
    let mut reader = RecordReader::default();
    let mut chunk = vec![0; 16 * 1024];
    let mut total = 0u64;
    loop {
        let n = match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        total += n as u64;
        if total > MAX_FRAME_STREAM_BYTES {
            return;
        }
        let records = reader.push(&chunk[..n]);
        if !records.is_empty() && out.send(records).await.is_err() {
            return;
        }
        if reader.is_broken() {
            return;
        }
    }
}

// ── TCP fallback ─────────────────────────────────────────────────────────

/// Largest tunnel message: a 64 KiB control chunk plus its tag (the server's
/// limit too).
const TUNNEL_MAX_MESSAGE: usize = 64 * 1024 + 1;
/// Control bytes per message we send.
const TUNNEL_CONTROL_CHUNK: usize = 16 * 1024;
/// Control bytes the tunnel can hold for the session's control reader. Large,
/// because that reader does Signal work: a join burst must not stall the
/// tunnel's reader — which reads the voice too — behind it. Over QUIC the two
/// are separate streams with flow control of their own.
const TUNNEL_CONTROL_BUFFER: usize = 1024 * 1024;
/// Nothing at all from the server for this long ends the tunnel. Its pongs
/// answer our keepalive ping every 10 s (network.rs `latency_task`).
const TUNNEL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// The same before the first pong. No ping runs during a sign-in, and the relay says
/// nothing while a person decides (five minutes at most): the sign-in's reads have
/// their own bound.
const TUNNEL_SIGN_IN_IDLE: Duration = Duration::from_secs(310);

/// The client end of the TCP fallback: one TLS stream carrying the
/// WebSocket, read and written by two tasks of its own, so the control
/// channel works from the first byte on (authentication runs over it).
pub struct Tunnel {
    /// Voice, screen audio and pings, sent ahead of everything else. A full
    /// lane drops the packet, as UDP would, and the writer drops what waited
    /// too long ([`TUNNEL_MEDIA_MAX_AGE`]).
    pub datagrams: DatagramLane,
    /// Video fragments, sent after control. Small: the backpressure belongs
    /// in the sharer's own queue (network.rs `video_tx`), where it is measured.
    pub video: mpsc::Sender<Vec<u8>>,
    /// What the server sent, each taken once by its receiver task.
    pub datagrams_in: Option<mpsc::Receiver<Bytes>>,
    pub video_in: Option<mpsc::Receiver<Vec<u8>>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl Tunnel {
    /// Let the writer deliver what is still queued — the `Disconnect`
    /// teardown sent — and close the WebSocket, which it does once the
    /// control channel's sender is gone (teardown aborted its task); then
    /// stop reading. Bounded like [`Quic::close`].
    async fn close(&mut self) {
        let _ = tokio::time::timeout(Duration::from_millis(500), &mut self.writer).await;
        self.reader.abort();
    }
}

impl Drop for Tunnel {
    /// A link dropped without `close` — a refused login — must not leave
    /// tasks behind that hold the socket.
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
    }
}

/// Connect over the TCP fallback: every resolved address in turn, within
/// the connect's deadline.
async fn connect_tunnel(
    host: &str,
    port: u16,
    addrs: &[SocketAddr],
    accept_invalid_certs: bool,
    deadline: Instant,
) -> Result<(Link, FirstSight), String> {
    // One attempt at a time below, so the slot holds the last one tried: the
    // one that connected.
    let (tls, sight) = tls_config(host, port, accept_invalid_certs, b"http/1.1")?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    // The real name, unlike QUIC's NATIVE_SNI: the TLS port shows everyone
    // the operator certificate, and a proxy routing by SNI needs the name.
    // An IP literal sends none.
    let name = server_name(host)?;
    let host_header = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut last_err = format!("Could not connect to {host}:{port} over TCP");
    for (i, &addr) in addrs.iter().enumerate() {
        info!("connecting to {addr} over the TCP fallback");
        match tokio::time::timeout(
            time_for(deadline, i + 1 == addrs.len(), ADDRESS_TIMEOUT),
            open_tunnel(&connector, name.clone(), addr, &host_header),
        )
        .await
        {
            Ok(Ok(link)) => return Ok((link, sight)),
            Ok(Err(e)) => {
                warn!("{e}");
                last_err = e;
            }
            Err(_) => {
                last_err = format!("Timed out connecting to {host}:{port} over TCP");
            }
        }
    }
    Err(last_err)
}

/// TCP, TLS, then the WebSocket upgrade at `/voipc`.
async fn open_tunnel(
    connector: &tokio_rustls::TlsConnector,
    name: ServerName<'static>,
    addr: SocketAddr,
    host_header: &str,
) -> Result<Link, String> {
    let tcp = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("Could not connect to {addr} over TCP: {e}"))?;
    tune(&tcp);
    let mut tls = connector.connect(name, tcp).await.map_err(|e| {
        let e = e.to_string();
        // A relay before 1.3 offered http/1.1 only with the fallback on
        if e.contains("NoApplicationProtocol") {
            NO_FALLBACK.to_string()
        } else {
            format!("TLS handshake with {addr} failed: {e}")
        }
    })?;

    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD.encode(rand::random::<[u8; 16]>());
    let request = format!(
        "GET /voipc HTTP/1.1\r\nHost: {host_header}\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    let upgrade_failed =
        |e: std::io::Error| format!("TCP fallback upgrade with {addr} failed: {e}");
    tls.write_all(request.as_bytes())
        .await
        .map_err(upgrade_failed)?;
    tls.flush().await.map_err(upgrade_failed)?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let end = loop {
        let n = tls.read(&mut chunk).await.map_err(upgrade_failed)?;
        if n == 0 {
            return Err(format!(
                "{addr} closed the connection during the TCP fallback upgrade"
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = ws::find_header_end(&buf) {
            break end;
        }
        if buf.len() > 8 * 1024 {
            return Err(format!(
                "{addr} answered the TCP fallback upgrade with junk"
            ));
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    // Since 1.3 the relay always offers http/1.1 (for files), and says
    // "fallback off" with 403
    if head.starts_with("HTTP/1.1 403") {
        return Err(NO_FALLBACK.to_string());
    }
    if !head.starts_with("HTTP/1.1 101") {
        let status = head.lines().next().unwrap_or_default();
        return Err(format!("the server refused the TCP fallback ({status})"));
    }
    if ws::header(&head, "sec-websocket-accept") != Some(accept_key(&key).as_str()) {
        return Err(format!("{addr} answered the TCP fallback upgrade wrongly"));
    }
    info!("connected to {addr} over the TCP fallback");
    let binding = tls_binding(tls.get_ref().1);
    Ok(start_tunnel(tls, buf.split_off(end), binding))
}

/// A connection for file bytes (`files.rs`): TLS with `http/1.1` on the
/// session's own port, checked as the session was. The session pinned a
/// self-signed certificate when it connected, so a file connection only ever
/// matches that pin, never makes one: a certificate first met here is
/// refused.
pub(crate) async fn connect_files(
    host: &str,
    port: u16,
    accept_invalid_certs: bool,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    if accept_invalid_certs
        && !TOFU_STORE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&tofu_key(host, port))
    {
        return Err(format!("no certificate is pinned for {host}:{port}"));
    }
    let (tls, _) = tls_config(host, port, accept_invalid_certs, b"http/1.1")?;
    let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
    let name = server_name(host)?;
    let attempt = async {
        let addrs = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| format!("Could not resolve {host}: {e}"))?;
        let mut last_err = format!("No addresses found for {host}");
        for addr in addrs {
            match TcpStream::connect(addr).await {
                Ok(tcp) => {
                    return connector
                        .connect(name.clone(), tcp)
                        .await
                        .map_err(|e| format!("TLS handshake with {addr} failed: {e}"))
                }
                Err(e) => last_err = format!("Could not connect to {addr}: {e}"),
            }
        }
        Err(last_err)
    };
    tokio::time::timeout(CONNECT_TIMEOUT, attempt)
        .await
        .map_err(|_| format!("Timed out connecting to {host}:{port} for a file"))?
}

/// No Nagle delay on small voice packets; on Linux and Android, also a short
/// unsent queue, so voice waits behind at most that much video in the kernel
/// (the server's tunnel.rs explains). Best effort.
fn tune(tcp: &TcpStream) {
    if let Err(e) = tcp.set_nodelay(true) {
        warn!("TCP_NODELAY: {e}");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Err(e) = socket2::SockRef::from(tcp).set_tcp_notsent_lowat(16 * 1024) {
        warn!("TCP_NOTSENT_LOWAT: {e}");
    }
}

/// Start the tunnel's reader and writer over `stream` (TLS, or a pipe in the
/// tests) and hand out the session's ends. Control travels through two
/// one-way pipes rather than one duplex split in two: the reader ending (the
/// server closed, or went quiet) must read as the end of the control channel
/// at once, whatever the writer is doing.
fn start_tunnel<S>(stream: S, leftover: Vec<u8>, binding: Option<[u8; BIND_LEN]>) -> Link
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (tls_read, tls_write) = tokio::io::split(stream);
    let (control_down, control_recv) = tokio::io::duplex(TUNNEL_CONTROL_BUFFER);
    let (control_send, control_up) = tokio::io::duplex(TUNNEL_CONTROL_CHUNK * 4);
    let (datagrams, datagrams_rx) = mpsc::channel(64);
    let datagrams = DatagramLane(datagrams);
    let (video, video_rx) = mpsc::channel(16);
    let (datagrams_in_tx, datagrams_in) = mpsc::channel(256);
    let (video_in_tx, video_in) = mpsc::channel(512);
    let reader = tokio::spawn(tunnel_reader(
        tls_read,
        leftover,
        control_down,
        datagrams_in_tx,
        video_in_tx,
    ));
    let writer = tokio::spawn(tunnel_writer(tls_write, control_up, datagrams_rx, video_rx));
    Link {
        conn: Conn::Tunnel(Tunnel {
            datagrams,
            video,
            datagrams_in: Some(datagrams_in),
            video_in: Some(video_in),
            reader,
            writer,
        }),
        control_send: Box::new(control_send),
        control_recv: Box::new(control_recv),
        binding,
    }
}

/// Server → client: control into the session's control channel, media to the
/// receiver tasks. Media that finds its queue full is dropped, as on the
/// wire: a slow video decoder must not stop the voice being read. Ending —
/// the server closed or went quiet — closes the control channel, which the
/// session reports as a lost connection.
async fn tunnel_reader<R: AsyncRead + Unpin>(
    mut tls: R,
    leftover: Vec<u8>,
    mut control: DuplexStream,
    datagrams: mpsc::Sender<Bytes>,
    video: mpsc::Sender<Vec<u8>>,
) {
    let mut decoder = Decoder::new(false, TUNNEL_MAX_MESSAGE);
    decoder.feed(&leftover);
    let mut chunk = vec![0u8; 16 * 1024];
    let mut idle = TUNNEL_SIGN_IN_IDLE;
    loop {
        loop {
            match decoder.next() {
                Ok(Some(Message::Binary(data))) => match data.first() {
                    Some(0x00) => {
                        if control.write_all(&data[1..]).await.is_err() {
                            return;
                        }
                    }
                    // The share's video and the cameras' (0x16/0x17, 1.17): one frame stream
                    // each, read by the video receiver, which routes them by type
                    Some(0x13 | 0x14 | 0x16 | 0x17) => {
                        idle = TUNNEL_IDLE_TIMEOUT;
                        let _ = video.try_send(data);
                    }
                    Some(_) => {
                        idle = TUNNEL_IDLE_TIMEOUT;
                        let _ = datagrams.try_send(Bytes::from(data));
                    }
                    None => {}
                },
                Ok(Some(Message::Close)) => {
                    info!("the server closed the TCP fallback tunnel");
                    return;
                }
                // Text, pings, pongs: none of it is part of the tunnel
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => {
                    warn!("TCP fallback framing broken: {e}");
                    return;
                }
            }
        }
        match tokio::time::timeout(idle, tls.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => decoder.feed(&chunk[..n]),
            Ok(Ok(_)) => {
                info!("the server closed the TCP connection");
                return;
            }
            Ok(Err(e)) => {
                info!("TCP fallback read failed: {e}");
                return;
            }
            Err(_) => {
                info!("nothing from the server for {idle:?}, giving the tunnel up");
                return;
            }
        }
    }
}

/// Client → server, one message at a time: datagrams first, then control,
/// then video, each masked (RFC 6455 asks it of a client) and flushed as it
/// is written — crates/voipc-server/src/tunnel.rs says why. Ends once the
/// session's control sender is gone, after a Close.
async fn tunnel_writer<W: AsyncWrite + Unpin>(
    mut tls: W,
    mut control: DuplexStream,
    mut datagrams: mpsc::Receiver<(Instant, Vec<u8>)>,
    mut video: mpsc::Receiver<Vec<u8>>,
) {
    let mut buf = vec![0u8; TUNNEL_CONTROL_CHUNK];
    let (mut datagrams_open, mut video_open) = (true, true);
    let mut out = Vec::with_capacity(TUNNEL_CONTROL_CHUNK + 16);
    loop {
        out.clear();
        // Only receiving happens in the select (recv and read are
        // cancel-safe), and the control branch is never disabled.
        tokio::select! {
            biased;
            packet = datagrams.recv(), if datagrams_open => match packet {
                Some((queued, packet)) => {
                    if media_too_old(queued, &packet) {
                        continue;
                    }
                    ws::encode_frame(&mut out, ws::OP_BINARY, &[&packet], Some(rand::random()))
                }
                None => {
                    datagrams_open = false;
                    continue;
                }
            },
            read = control.read(&mut buf) => match read {
                Ok(0) | Err(_) => break,
                Ok(n) => ws::encode_frame(
                    &mut out,
                    ws::OP_BINARY,
                    &[&[0x00], &buf[..n]],
                    Some(rand::random()),
                ),
            },
            packet = video.recv(), if video_open => match packet {
                Some(packet) => ws::encode_frame(&mut out, ws::OP_BINARY, &[&packet], Some(rand::random())),
                None => {
                    video_open = false;
                    continue;
                }
            },
        }
        if send_frame(&mut tls, &out).await.is_err() {
            return;
        }
    }
    out.clear();
    ws::encode_frame(
        &mut out,
        ws::OP_CLOSE,
        &[&1000u16.to_be_bytes()],
        Some(rand::random()),
    );
    let _ = send_frame(&mut tls, &out).await;
    let _ = tls.shutdown().await;
}

/// Media that waited longer than this in the tunnel's lane is not sent: it
/// would only arrive as stale voice, played over a second late or evicted by
/// every listener. The lane holds 64 packets, which after a stalled socket
/// was 1.3 s of voice released in a burst (1.15.0). Pings are the exception:
/// they time the link, the stall included.
pub const TUNNEL_MEDIA_MAX_AGE: Duration = Duration::from_millis(200);

/// Whether a media packet queued at `queued` is too old for the wire now.
fn media_too_old(queued: Instant, packet: &[u8]) -> bool {
    packet.first() != Some(&(voipc_protocol::voice::VoicePacketType::Ping as u8))
        && queued.elapsed() > TUNNEL_MEDIA_MAX_AGE
}

/// The tunnel's datagram lane: each packet is stamped as it goes in, so the
/// writer can drop what waited too long ([`TUNNEL_MEDIA_MAX_AGE`]).
#[derive(Clone)]
pub struct DatagramLane(mpsc::Sender<(Instant, Vec<u8>)>);

impl DatagramLane {
    /// Queue a packet, or give it back: the lane is full (drop it, as UDP
    /// would) or gone.
    pub fn try_send(&self, packet: Vec<u8>) -> Result<(), mpsc::error::TrySendError<Vec<u8>>> {
        use mpsc::error::TrySendError;
        self.0
            .try_send((Instant::now(), packet))
            .map_err(|e| match e {
                TrySendError::Full((_, p)) => TrySendError::Full(p),
                TrySendError::Closed((_, p)) => TrySendError::Closed(p),
            })
    }
}

async fn send_frame<W: AsyncWrite + Unpin>(tls: &mut W, frame: &[u8]) -> std::io::Result<()> {
    tls.write_all(frame).await?;
    tls.flush().await
}

/// RFC 6455: `Sec-WebSocket-Accept` is base64(SHA-1(key + GUID)). Shared
/// with the game SDK's socket.
pub(crate) fn accept_key(key: &str) -> String {
    use base64::Engine as _;
    let digest = ring::digest::digest(
        &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}{}", ws::GUID).as_bytes(),
    );
    base64::engine::general_purpose::STANDARD.encode(digest.as_ref())
}

fn server_name(host: &str) -> Result<ServerName<'static>, String> {
    // A link-local address names its interface (`fe80::1%eth0`), which no name and no
    // certificate holds: the address without it (W2-36). An IP literal sends no SNI.
    let address = host.split_once('%').map_or(host, |(ip, _)| ip);
    if let Ok(ip) = address.parse::<std::net::Ipv6Addr>() {
        Ok(ServerName::IpAddress(IpAddr::V6(ip).into()))
    } else if let Ok(ip) = host.parse::<IpAddr>() {
        Ok(ServerName::IpAddress(ip.into()))
    } else {
        ServerName::try_from(host.to_string())
            .map_err(|e| format!("Invalid server name '{host}': {e}"))
    }
}

/// Checks a certificate against the public CAs, for `host`.
fn public_verifier(
    host: &str,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> Result<VerifyAs, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
        .build()
        .map_err(|e| format!("TLS configuration error: {e}"))?;
    Ok(VerifyAs {
        inner,
        name: server_name(host)?,
    })
}

fn tls_config(
    host: &str,
    port: u16,
    accept_invalid_certs: bool,
    alpn: &[u8],
) -> Result<(rustls::ClientConfig, FirstSight), String> {
    let sight = FirstSight::default();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS configuration error: {e}"))?;

    let mut config = if accept_invalid_certs {
        warn!("Using TOFU certificate pinning (self-signed mode)");
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(TofuCertVerifier {
                key: tofu_key(host, port),
                seen: sight.clone(),
                public: public_verifier(host, provider)?,
            }))
            .with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(public_verifier(host, provider)?))
            .with_no_client_auth()
    };
    config.alpn_protocols = vec![alpn.to_vec()];
    Ok((config, sight))
}

/// Resolves any host name to the server address, so the URL can carry
/// [`NATIVE_SNI`] as the server name while dialing what the user typed.
#[derive(Debug)]
struct Fixed(SocketAddr);

impl DnsResolver for Fixed {
    fn resolve(&self, _host: &str) -> Pin<Box<dyn DnsLookupFuture>> {
        let addr = self.0;
        Box::pin(async move { Ok(Some(addr)) })
    }
}

/// WebPKI verification against the real host name: the server name on the
/// wire is [`NATIVE_SNI`], which no public certificate carries.
#[derive(Debug)]
struct VerifyAs {
    inner: Arc<WebPkiServerVerifier>,
    name: ServerName<'static>,
}

impl ServerCertVerifier for VerifyAs {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner
            .verify_server_cert(end_entity, intermediates, &self.name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

// ── TOFU certificate pinning ────────────────────────────────────────────

/// TOFU (Trust On First Use) certificate pinning store.
/// Maps `host:port` to the SHA-256 fingerprint of the server's certificate.
/// On first connect, the cert is trusted and stored. On subsequent connects,
/// the cert must match the stored fingerprint or the connection is rejected.
/// Persisted to `tofu_pins.json` in the VoIPC data directory.
/// A server reached with a certificate the public CAs accept stands there with no fingerprint
/// ([`PUBLIC`]): one of its own in place of that is what somebody in between would show, so it
/// is refused as a changed one until a person forgets the entry.
static TOFU_STORE: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Vec<u8>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(tofu_load_from_disk()));

/// The pin file could not be read. It is left as it is, nothing is pinned or
/// saved, and self-signed servers are refused until "Forget pinned
/// certificate" starts the list over: with no pins, every server would be a
/// first sight, and a man in the middle would be pinned unseen.
static TOFU_BROKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const PUBLIC: &[u8] = &[];

/// Said after a refused certificate of its own (the page's failure-rules.ts looks for it).
const WAS_PUBLIC: &str = "This device knows the server by a public certificate";

fn tofu_was_public(key: &str) -> bool {
    let store = TOFU_STORE.lock().unwrap_or_else(PoisonError::into_inner);
    store.get(key).is_some_and(|pin| pin == PUBLIC)
}

/// The public CAs vouched for this server. A pin it has from before stays.
fn tofu_note_public(key: &str) {
    let mut store = TOFU_STORE.lock().unwrap_or_else(PoisonError::into_inner);
    if !store.contains_key(key) {
        store.insert(key.to_string(), PUBLIC.to_vec());
        tofu_save_soon(&store);
    }
}

/// Pin what the verifier of the connection that carries the session saw, on
/// first sight. The verifier runs before the handshake proves the server holds
/// the key, so pinning there let anybody on the path who could show *a*
/// certificate — with no key behind it — pin theirs, and lock the real server
/// out as "fingerprint changed".
fn tofu_pin(key: &str, seen: &FirstSight) -> Option<String> {
    let fingerprint = seen.lock().unwrap_or_else(PoisonError::into_inner).take()?;
    let mut store = TOFU_STORE.lock().unwrap_or_else(PoisonError::into_inner);
    if store.contains_key(key) {
        return None;
    }
    info!("TOFU: pinning certificate for {} (first connection)", key);
    let text = fingerprint_text(&fingerprint);
    store.insert(key.to_string(), fingerprint);
    // Not here: this is the sign-in path, and the relay's clock for the first frame runs
    tofu_save_soon(&store);
    Some(text)
}

/// The pin file's one writer. Only the newest pin set waits here (`next`), and one thread at a
/// time writes (`busy`), so the set written last is the newest, whatever order pins and
/// "Forget pinned certificate" came in. Fed under the `TOFU_STORE` lock: its order is the store's.
struct PinFile {
    next: Option<HashMap<String, Vec<u8>>>,
    busy: bool,
}

static PIN_FILE: std::sync::Mutex<PinFile> = std::sync::Mutex::new(PinFile {
    next: None,
    busy: false,
});

/// Holds the pin file's writer back while a test looks at what is written before it runs.
#[cfg(test)]
static PIN_FILE_HELD: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Save `store` to the pin file on a thread of its own. A first connect pins on the sign-in
/// path, after the handshake, where the relay gives the first frame 5 s, and the write (a
/// copy, a sync, a rename) sat in the 2.5 s a busy Windows machine lost there. The pin in
/// memory is there already. An app ended before the write lands meets the server for the
/// first time again next time, as when the write fails.
fn tofu_save_soon(store: &HashMap<String, Vec<u8>>) {
    let mut file = PIN_FILE.lock().unwrap_or_else(PoisonError::into_inner);
    file.next = Some(store.clone());
    if std::mem::replace(&mut file.busy, true) {
        return;
    }
    drop(file);
    if let Err(e) = std::thread::Builder::new()
        .name("voipc-pins".into())
        .spawn(tofu_write_pending)
    {
        warn!("TOFU: no thread for the pin file ({e}), writing it here");
        tofu_write_pending();
    }
}

/// Write the pin set that waits, then the one that came meanwhile, until none waits.
fn tofu_write_pending() {
    loop {
        let next = {
            let mut file = PIN_FILE.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(next) = file.next.take() else {
                file.busy = false;
                return;
            };
            next
        };
        #[cfg(test)]
        let _held = PIN_FILE_HELD.lock().unwrap_or_else(PoisonError::into_inner);
        tofu_save_to_disk(&next);
    }
}

fn tofu_path() -> std::path::PathBuf {
    crate::config::data_dir().join("tofu_pins.json")
}

/// Load TOFU pins from disk: none for a missing file; for one that does not
/// read, none and `TOFU_BROKEN`.
/// The pin file: `{ "host:port": "base64 fingerprint", ... }`, the shape
/// since 0.x (an older build fails open on any other); `None` if any of it
/// does not read.
pub(crate) fn tofu_parse(data: &str) -> Option<HashMap<String, Vec<u8>>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    serde_json::from_str::<HashMap<String, String>>(data)
        .ok()
        .and_then(|map| {
            map.into_iter()
                .map(|(k, v)| STANDARD.decode(&v).ok().map(|bytes| (k, bytes)))
                .collect()
        })
}

fn tofu_load_from_disk() -> HashMap<String, Vec<u8>> {
    let path = tofu_path();
    let data = match std::fs::read_to_string(&path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(e) => {
            warn!("TOFU: cannot read {}: {e}", path.display());
            TOFU_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
            return HashMap::new();
        }
    };
    tofu_parse(&data).unwrap_or_else(|| {
        warn!("TOFU: {} does not read; it is kept, and self-signed servers are refused until the pins are reset", path.display());
        TOFU_BROKEN.store(true, std::sync::atomic::Ordering::Relaxed);
        HashMap::new()
    })
}

/// Save TOFU pins to disk, keeping the previous file as `.bak`. Errors are
/// logged but non-fatal; nothing is written over a file that did not read.
fn tofu_save_to_disk(store: &HashMap<String, Vec<u8>>) {
    use base64::{engine::general_purpose::STANDARD, Engine};
    if TOFU_BROKEN.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let path = tofu_path();
    if path.exists() {
        let _ = std::fs::copy(&path, path.with_file_name("tofu_pins.json.bak"));
    }
    let b64_map: HashMap<&str, String> = store
        .iter()
        .map(|(k, v)| (k.as_str(), STANDARD.encode(v)))
        .collect();
    match serde_json::to_string_pretty(&b64_map) {
        Ok(json) => {
            if let Err(e) = crate::config::write_atomic(&path, json.as_bytes()) {
                warn!("Failed to save TOFU pins: {}", e);
            }
        }
        Err(e) => warn!("Failed to serialize TOFU pins: {}", e),
    }
}

/// Pin store key: `host:port`, lowercase. Per port, so two self-signed
/// servers on one box do not read as a MITM of each other.
fn tofu_key(host: &str, port: u16) -> String {
    format!("{}:{}", host.to_lowercase(), port)
}

/// Forget the pinned certificate for a server (after a legitimate cert
/// rotation). The next connect pins the new certificate.
pub fn tofu_forget(host: &str, port: u16) -> bool {
    let mut store = TOFU_STORE.lock().unwrap_or_else(PoisonError::into_inner);
    // A pin list that did not read starts over here, by the person's choice:
    // the old file is kept beside it.
    if TOFU_BROKEN.load(std::sync::atomic::Ordering::Relaxed) {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = tofu_path();
        if std::fs::rename(
            &path,
            path.with_file_name(format!("tofu_pins.json.unreadable-{secs}")),
        )
        .is_ok()
        {
            TOFU_BROKEN.store(false, std::sync::atomic::Ordering::Relaxed);
            store.clear();
            return true;
        }
        return false;
    }
    let removed = store.remove(&tofu_key(host, port)).is_some();
    if removed {
        // Through the one writer: a pin's write still waiting must not land after this
        tofu_save_soon(&store);
    }
    removed
}

/// Certificate verifier that accepts self-signed certs with TOFU pinning.
/// First connection to a host:port: accept and pin the certificate fingerprint.
/// Subsequent connections: reject if the certificate fingerprint changes.
#[derive(Debug)]
struct TofuCertVerifier {
    key: String,
    seen: FirstSight,
    public: VerifyAs,
}

impl ServerCertVerifier for TofuCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // Compute SHA-256 fingerprint of the server's certificate
        use ring::digest;
        let fingerprint = digest::digest(&digest::SHA256, end_entity.as_ref());
        let fp_bytes = fingerprint.as_ref().to_vec();
        let host_key = &self.key;

        let store = TOFU_STORE.lock().unwrap_or_else(PoisonError::into_inner);
        // The UI matches on "fingerprint changed" to offer forgetting the
        // pin, which is also what starts an unreadable pin list over.
        if TOFU_BROKEN.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(rustls::Error::General(
                "The saved certificate fingerprint changed state: the pin file (tofu_pins.json) could not be read. \
                 It is kept as it is, and self-signed servers are refused until you use \"Forget pinned certificate\", \
                 which starts the pin list over."
                    .into(),
            ));
        }

        if let Some(pinned) = store.get(host_key) {
            // We've connected to this host before — verify the fingerprint matches
            if *pinned != fp_bytes {
                // A relay that moved to a public certificate, which is what a
                // provider's sign-in needs, and which changes at each renewal.
                // The pin stays: it is dropped by nothing short of a person,
                // since a certificate is public and this handshake not done yet.
                if self
                    .public
                    .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
                    .is_ok()
                {
                    info!("TOFU: {} now has a public certificate", host_key);
                    return Ok(ServerCertVerified::assertion());
                }
                warn!(
                    "TOFU: certificate fingerprint changed for {}! Possible MITM attack.",
                    host_key
                );
                // The UI matches on "fingerprint changed" to offer forgetting the
                // pin, and reads the two fingerprints out of the message to show
                // them side by side before anyone trusts the new one.
                return Err(rustls::Error::General(format!(
                    "Server certificate fingerprint changed for {}. \
                     This could indicate a man-in-the-middle attack. \
                     Only if you know the server's certificate was replaced, \
                     use \"Forget pinned certificate\" and connect again. \
                     (remembered {}; offered SHA-256 {})",
                    host_key,
                    if pinned == PUBLIC {
                        "a public certificate".into()
                    } else {
                        format!("SHA-256 {}", fingerprint_text(pinned))
                    },
                    fingerprint_text(&fp_bytes)
                )));
            }
            info!("TOFU: certificate fingerprint matches for {}", host_key);
        } else {
            // First connection: pinned by `connect` once the handshake has
            // proved the key, and only for the attempt that won (`tofu_pin`)
            *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(fp_bytes);
        }

        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ED25519,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring() -> Arc<rustls::crypto::CryptoProvider> {
        Arc::new(rustls::crypto::ring::default_provider())
    }

    /// W2-36: a link-local address with its interface, as a LAN link gives one. No name and
    /// no certificate holds the interface, and the self-signed path still connects.
    #[test]
    fn a_link_local_address_with_its_interface_is_a_server_name() {
        let ip: IpAddr = "fe80::1".parse().unwrap();
        assert_eq!(
            server_name("fe80::1%eth0").unwrap(),
            ServerName::IpAddress(ip.into())
        );
        assert!(tls_config("fe80::1%eth0", 9987, true, b"h3").is_ok());
        // Only an address: a name holding a `%` stays refused
        assert!(server_name("evil%example").is_err());
    }

    /// An address that takes the connection and never says a word, as a silently dropped IPv6
    /// path does, leaves time for the next one, over QUIC and over TCP.
    #[tokio::test]
    async fn an_address_that_never_answers_leaves_time_for_the_next() {
        let local = |port| SocketAddr::from(([127, 0, 0, 1], port));
        let deadline = || Instant::now() + CONNECT_TIMEOUT;
        let tcp = async {
            let silent = tokio::net::TcpListener::bind(local(0)).await.unwrap();
            let next = tokio::net::TcpListener::bind(local(0)).await.unwrap();
            let addrs = [silent.local_addr().unwrap(), next.local_addr().unwrap()];
            let tried = connect_tunnel("silent.invalid", 1, &addrs, true, deadline());
            tokio::select! {
                _ = tried => panic!("given up before the second address"),
                came = next.accept() => assert!(came.is_ok()),
            }
        };
        let quic = async {
            let silent = tokio::net::UdpSocket::bind(local(0)).await.unwrap();
            let next = tokio::net::UdpSocket::bind(local(0)).await.unwrap();
            let addrs = [silent.local_addr().unwrap(), next.local_addr().unwrap()];
            let tried = connect_quic("silent.invalid", 1, &addrs, true, deadline());
            let mut hello = [0u8; 1500];
            tokio::select! {
                _ = tried => panic!("given up before the second address"),
                came = next.recv_from(&mut hello) => assert!(came.is_ok()),
            }
        };
        tokio::join!(tcp, quic);
    }

    /// The real roots: nothing a test makes passes them.
    fn no_public_ca() -> VerifyAs {
        public_verifier("tofu-test.invalid", ring()).unwrap()
    }

    /// A relay that moved to a public certificate renews it every few months,
    /// so a pin must not stop it. Anything the public CAs do not accept still
    /// meets the pin, and the pin itself is never touched here: this runs before
    /// the handshake has proved the key, and a certificate is public.
    #[test]
    fn a_changed_certificate_passes_only_if_the_public_cas_accept_it() {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let host = "moved.invalid";
        let name = ServerName::try_from(host).unwrap();
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = ca_params.clone().self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let leaf_key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec![host.to_string()])
            .unwrap()
            .signed_by(&leaf_key, &issuer)
            .unwrap();
        let stranger_key = KeyPair::generate().unwrap();
        let stranger = CertificateParams::new(vec![host.to_string()])
            .unwrap()
            .self_signed(&stranger_key)
            .unwrap();

        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), ring())
            .build()
            .unwrap();
        let key = tofu_key(host, 3);
        TOFU_STORE.lock().unwrap().insert(key.clone(), vec![9; 32]);
        let verifier = TofuCertVerifier {
            key: key.clone(),
            seen: FirstSight::default(),
            public: VerifyAs {
                inner,
                name: name.clone(),
            },
        };

        verifier
            .verify_server_cert(leaf.der(), &[], &name, &[], UnixTime::now())
            .expect("what the CAs accept passes the old pin");
        let refused = verifier
            .verify_server_cert(stranger.der(), &[], &name, &[], UnixTime::now())
            .unwrap_err();
        assert!(
            refused.to_string().contains("fingerprint changed"),
            "{refused}"
        );
        assert_eq!(
            TOFU_STORE.lock().unwrap().get(&key),
            Some(&vec![9; 32]),
            "the pin is left alone"
        );
    }

    /// The page tells these apart by the TLS library's own words (failure-rules.ts), which an
    /// update of it may change: a certificate that ran out, one not valid yet, one for another
    /// name, and one nobody signed.
    #[test]
    fn a_bad_certificate_is_refused_in_the_words_the_page_looks_for() {
        use rcgen::{date_time_ymd, BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        // Not the name every test certificate has: that would read as signed by it, badly
        ca_params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "a public CA");
        let ca = ca_params.clone().self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.der().clone()).unwrap();
        let inner = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), ring())
            .build()
            .unwrap();
        let name = ServerName::try_from("relay.invalid").unwrap();
        let ours = VerifyAs {
            inner,
            name: name.clone(),
        };
        let refusal = |host: &str, from: i32, to: i32, signed: bool| {
            let key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::new(vec![host.to_string()]).unwrap();
            params.not_before = date_time_ymd(from, 1, 1);
            params.not_after = date_time_ymd(to, 1, 1);
            let cert = if signed {
                params.signed_by(&key, &issuer)
            } else {
                params.self_signed(&key)
            }
            .unwrap();
            ours.verify_server_cert(cert.der(), &[], &name, &[], UnixTime::now())
                .unwrap_err()
                .to_string()
        };
        for (said, words) in [
            (
                refusal("relay.invalid", 2020, 2021, true),
                "certificate expired",
            ),
            (
                refusal("relay.invalid", 2090, 2091, true),
                "certificate not valid yet",
            ),
            (
                refusal("other.invalid", 2020, 2090, true),
                "certificate not valid for name",
            ),
            (refusal("relay.invalid", 2020, 2090, false), "UnknownIssuer"),
        ] {
            assert!(said.starts_with("invalid peer certificate"), "{said}");
            assert!(said.contains(words), "{said}");
        }
    }

    /// R2 (rc.5 review): "accept self-signed" for a server known by a public certificate lets no
    /// other in before a person forgets what is known of it. A pin from before is kept.
    #[test]
    fn a_server_known_by_a_public_certificate_takes_none_of_its_own() {
        let (host, port) = ("was-public.invalid", 6);
        let key = tofu_key(host, port);
        assert!(!tofu_was_public(&key));
        tofu_note_public(&key);
        assert!(tofu_was_public(&key));
        let verifier = TofuCertVerifier {
            key: key.clone(),
            seen: FirstSight::default(),
            public: no_public_ca(),
        };
        let name = ServerName::try_from(host).unwrap();
        let theirs = CertificateDer::from(vec![1u8, 2, 3]);
        let check = || verifier.verify_server_cert(&theirs, &[], &name, &[], UnixTime::now());
        let refused = check().unwrap_err().to_string();
        assert!(refused.contains("fingerprint changed"), "{refused}");
        assert!(
            refused.contains("remembered a public certificate"),
            "{refused}"
        );
        pins_written();
        assert_eq!(pins_on_disk().get(&key), Some(&PUBLIC.to_vec()));

        assert!(tofu_forget(host, port));
        check().expect("a first sight again");
        assert!(tofu_pin(&key, &verifier.seen).is_some());
        tofu_note_public(&key);
        assert!(!tofu_was_public(&key), "the pin stays");
        tofu_forget(host, port);
    }

    /// W1-24: the app and the relay read the same exporter from one TLS session (the relay
    /// with the same label and empty context, `web::tls_binding`), and another value from
    /// any other session, which is what a server in between holds.
    #[tokio::test]
    async fn both_ends_of_a_tls_session_read_the_same_binding_and_another_session_another() {
        use rcgen::{CertificateParams, KeyPair};
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["bind.invalid".to_string()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let server_config = Arc::new(
            rustls::ServerConfig::builder_with_provider(ring())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert.der().clone()],
                    rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
                )
                .unwrap(),
        );
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let client_config = Arc::new(
            rustls::ClientConfig::builder_with_provider(ring())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let session = || async {
            let (a, b) = tokio::io::duplex(1 << 16);
            let acceptor = tokio_rustls::TlsAcceptor::from(server_config.clone());
            let connector = tokio_rustls::TlsConnector::from(client_config.clone());
            let name = ServerName::try_from("bind.invalid").unwrap();
            let (server, client) = tokio::join!(acceptor.accept(b), connector.connect(name, a));
            let (server, client) = (server.unwrap(), client.unwrap());
            let theirs = server
                .get_ref()
                .1
                .export_keying_material([0u8; BIND_LEN], EXPORTER_LABEL, Some(&[]))
                .unwrap();
            (tls_binding(client.get_ref().1).unwrap(), theirs)
        };
        let (ours, theirs) = session().await;
        assert_eq!(ours, theirs);
        let (again, _) = session().await;
        assert_ne!(ours, again);
    }

    /// The verifier sees the certificate before the handshake proves the
    /// server holds its key, so it must not pin by itself: only a connect
    /// that went through does (`tofu_settle`).
    #[test]
    fn first_sight_pins_nothing_until_the_connection_is_up() {
        let key = tofu_key("tofu-test.invalid", 1);
        let verifier = TofuCertVerifier {
            key: key.clone(),
            seen: FirstSight::default(),
            public: no_public_ca(),
        };
        let cert = CertificateDer::from(vec![1u8, 2, 3]);
        let name = ServerName::try_from("tofu-test.invalid").unwrap();
        verifier
            .verify_server_cert(&cert, &[], &name, &[], UnixTime::now())
            .unwrap();
        assert!(!TOFU_STORE.lock().unwrap().contains_key(&key));
        assert!(
            verifier.seen.lock().unwrap().is_some(),
            "seen, for the connect to pin if it wins"
        );
    }

    /// H4-04: the QUIC and TCP attempts race. A loser that verifies last (an
    /// injected certificate with no key behind it) must not be what is
    /// pinned; the winner's own slot is.
    #[test]
    fn only_the_attempt_that_carries_the_session_is_pinned() {
        // Pinning saves: never into the real data directory (config::data_dir)
        assert!(crate::config::data_dir().starts_with(std::env::temp_dir()));
        let key = tofu_key("tofu-race.invalid", 2);
        let name = ServerName::try_from("tofu-race.invalid").unwrap();
        let winner = TofuCertVerifier {
            key: key.clone(),
            seen: FirstSight::default(),
            public: no_public_ca(),
        };
        let loser = TofuCertVerifier {
            key: key.clone(),
            seen: FirstSight::default(),
            public: no_public_ca(),
        };
        winner
            .verify_server_cert(
                &CertificateDer::from(vec![1u8]),
                &[],
                &name,
                &[],
                UnixTime::now(),
            )
            .unwrap();
        loser
            .verify_server_cert(
                &CertificateDer::from(vec![6u8, 6, 6]),
                &[],
                &name,
                &[],
                UnixTime::now(),
            )
            .unwrap();
        tofu_pin(&key, &winner.seen);
        let pinned = TOFU_STORE.lock().unwrap().get(&key).cloned();
        assert_eq!(
            pinned.as_deref(),
            Some(ring::digest::digest(&ring::digest::SHA256, &[1u8]).as_ref())
        );
        TOFU_STORE.lock().unwrap().remove(&key);
    }

    /// What a verifier saw of a certificate, by its fingerprint.
    fn sight(fingerprint: &[u8]) -> FirstSight {
        Arc::new(std::sync::Mutex::new(Some(fingerprint.to_vec())))
    }

    /// Wait until the pin file's writer has written the newest pin set.
    fn pins_written() {
        let until = Instant::now() + Duration::from_secs(10);
        while PIN_FILE.lock().unwrap_or_else(PoisonError::into_inner).busy {
            assert!(
                Instant::now() < until,
                "the pin file's writer never finished"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// What the pin file holds now.
    fn pins_on_disk() -> HashMap<String, Vec<u8>> {
        // Never the real data directory (config::data_dir)
        assert!(tofu_path().starts_with(std::env::temp_dir()));
        match std::fs::read_to_string(tofu_path()) {
            Ok(data) => tofu_parse(&data).expect("the pin file reads"),
            Err(_) => HashMap::new(),
        }
    }

    /// The slow first connect (1.17): a first connect's pin is saved off the sign-in path, so
    /// `tofu_pin` returns before the file is written; pins made in quick succession, by
    /// several connects at once, all reach the file.
    #[test]
    fn pins_made_in_quick_succession_all_reach_the_file() {
        let keys: Vec<String> = (0..8u16)
            .map(|i| tofu_key("pins-burst.invalid", 100 + i))
            .collect();
        let held = PIN_FILE_HELD.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(tofu_pin(&keys[0], &sight(&[0])).is_some());
        assert!(
            !pins_on_disk().contains_key(&keys[0]),
            "the pin was written on the sign-in path"
        );
        drop(held);
        std::thread::scope(|s| {
            for (i, key) in keys.iter().enumerate().skip(1) {
                s.spawn(move || assert!(tofu_pin(key, &sight(&[i as u8])).is_some()));
            }
        });
        pins_written();
        let on_disk = pins_on_disk();
        for (i, key) in keys.iter().enumerate() {
            assert_eq!(on_disk.get(key), Some(&vec![i as u8]), "{key}");
        }
        let mut store = TOFU_STORE.lock().unwrap();
        for key in &keys {
            store.remove(key);
        }
    }

    /// "Forget pinned certificate" goes through the same writer: a pin's write still waiting
    /// never lands after a later forget, nor a forget's after a later pin.
    #[test]
    fn forget_then_pin_leaves_only_the_new_pin_and_pin_then_forget_none() {
        let (host, port) = ("pins-forget.invalid", 5);
        let key = tofu_key(host, port);
        // The old certificate's pin is being written when it is forgotten and the new one pinned
        let held = PIN_FILE_HELD.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(tofu_pin(&key, &sight(&[1])).is_some());
        assert!(tofu_forget(host, port));
        assert!(tofu_pin(&key, &sight(&[2])).is_some());
        drop(held);
        pins_written();
        assert_eq!(pins_on_disk().get(&key), Some(&vec![2]));

        // Forgotten while nothing else waits: not written on the caller's thread either, and
        // what lands last is the set without it
        let held = PIN_FILE_HELD.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(tofu_forget(host, port));
        assert_eq!(
            pins_on_disk().get(&key),
            Some(&vec![2]),
            "the forget was written on the caller's thread"
        );
        drop(held);
        pins_written();
        assert!(!pins_on_disk().contains_key(&key));
    }

    #[test]
    fn accept_key_matches_the_rfc_example() {
        // RFC 6455 §1.3
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    /// The tunnel's two tasks against an in-memory server: routing by tag and
    /// packet type, masking by direction, voice ahead of control ahead of
    /// video, and either side closing showing on the other.
    /// One `[u16 len]`-framed record.
    fn record(payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u16).to_be_bytes().to_vec();
        out.extend_from_slice(payload);
        out
    }

    #[tokio::test]
    async fn a_frame_stream_is_read_beside_one_accepted_before_it() {
        // cam-b review F4: the camera frame's stream comes first and its last byte late; the
        // share frame's stream after it is whole, and its record comes out first
        let (mut camera, camera_in) = tokio::io::duplex(64 * 1024);
        let (mut share, share_in) = tokio::io::duplex(64 * 1024);
        let mut streams = vec![share_in, camera_in];
        let accept = move || {
            let next = streams.pop();
            async move {
                match next {
                    Some(s) => Some(s),
                    // No more streams: the link stays up
                    None => std::future::pending().await,
                }
            }
        };
        let (tx, mut rx) = mpsc::channel(8);
        let reader = tokio::spawn(read_side_by_side(accept, tx));
        // Records as long as a video packet's header at least
        let (camera_packet, share_packet) = ([0x17u8; 40], [0x13u8; 40]);
        let camera_frame = record(&camera_packet);
        camera
            .write_all(&camera_frame[..camera_frame.len() - 1])
            .await
            .unwrap();
        share.write_all(&record(&share_packet)).await.unwrap();
        drop(share);
        let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("the share's record waits for nothing")
            .unwrap();
        assert_eq!(first, vec![share_packet.to_vec()]);
        camera
            .write_all(&camera_frame[camera_frame.len() - 1..])
            .await
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second, vec![camera_packet.to_vec()]);
        reader.abort();
    }

    #[tokio::test]
    async fn a_frame_stream_past_its_cap_or_not_made_of_records_is_dropped() {
        let (mut bad, bad_in) = tokio::io::duplex(1024);
        let (tx, mut rx) = mpsc::channel(8);
        let reading = tokio::spawn(read_frame_stream(bad_in, tx));
        // A record longer than any packet: broken, the stream is let go
        bad.write_all(&[0xff, 0xff, 1, 2, 3]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), reading)
            .await
            .expect("a broken stream ends its reader")
            .unwrap();
        assert!(rx.recv().await.is_none(), "nothing handed on");
    }

    #[tokio::test]
    async fn the_tunnel_routes_masks_orders_and_closes() {
        let (ours, mut server) = tokio::io::duplex(1 << 20);
        let Link {
            conn,
            mut control_send,
            mut control_recv,
            ..
        } = start_tunnel(ours, Vec::new(), None);
        let Conn::Tunnel(mut tunnel) = conn else {
            unreachable!("start_tunnel builds a tunnel")
        };
        let mut datagrams_in = tunnel.datagrams_in.take().unwrap();
        let mut video_in = tunnel.video_in.take().unwrap();

        // Server → client, unmasked as a server's frames are
        let mut wire = Vec::new();
        ws::encode_frame(&mut wire, ws::OP_BINARY, &[&[0x00], b"hello"], None);
        ws::encode_frame(&mut wire, ws::OP_BINARY, &[&[0x05, 1, 2]], None);
        ws::encode_frame(&mut wire, ws::OP_BINARY, &[&[0x13, 3]], None);
        // A camera's fragment is video too (1.17), never a datagram
        ws::encode_frame(&mut wire, ws::OP_BINARY, &[&[0x17, 4]], None);
        server.write_all(&wire).await.unwrap();
        let mut hello = [0u8; 5];
        control_recv.read_exact(&mut hello).await.unwrap();
        assert_eq!(&hello, b"hello");
        assert_eq!(&datagrams_in.recv().await.unwrap()[..], [0x05, 1, 2]);
        assert_eq!(video_in.recv().await.unwrap(), [0x13, 3]);
        assert_eq!(video_in.recv().await.unwrap(), [0x17, 4]);

        // Client → server: all three queued before the writer runs, so the
        // order on the wire is its choice. Masked, or this decoder refuses.
        tunnel.video.try_send(vec![0x13, 9]).unwrap();
        control_send.write_all(b"ctl").await.unwrap();
        tunnel.datagrams.try_send(vec![0x05, 7]).unwrap();
        let mut decoder = Decoder::new(true, TUNNEL_MAX_MESSAGE);
        let mut got = Vec::new();
        let mut chunk = [0u8; 1024];
        while got.len() < 3 {
            let n = server.read(&mut chunk).await.unwrap();
            decoder.feed(&chunk[..n]);
            while let Some(message) = decoder.next().unwrap() {
                got.push(message);
            }
        }
        assert_eq!(
            got,
            [
                Message::Binary(vec![0x05, 7]),
                Message::Binary(b"\0ctl".to_vec()),
                Message::Binary(vec![0x13, 9])
            ]
        );

        // Our side closing — the session dropped its control sender — sends
        // a Close
        drop(control_send);
        loop {
            let n = server.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed without a Close frame");
            decoder.feed(&chunk[..n]);
            if let Some(message) = decoder.next().unwrap() {
                assert_eq!(message, Message::Close);
                break;
            }
        }

        // The server's Close ends the control channel: the session sees EOF
        let mut close = Vec::new();
        ws::encode_frame(&mut close, ws::OP_CLOSE, &[&1000u16.to_be_bytes()], None);
        server.write_all(&close).await.unwrap();
        let mut rest = Vec::new();
        control_recv.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
    }

    /// Voice that waited in the tunnel's lane past TUNNEL_MEDIA_MAX_AGE (a
    /// stalled socket) is not sent, so a stall does not end in a burst of
    /// stale voice; a ping is sent however long it waited, it times the link.
    #[tokio::test]
    async fn the_tunnel_drops_voice_that_waited_too_long() {
        let (ours, mut server) = tokio::io::duplex(1 << 20);
        // The control sender held: dropping it would close the tunnel
        let Link {
            conn,
            control_send: _control,
            ..
        } = start_tunnel(ours, Vec::new(), None);
        let Conn::Tunnel(tunnel) = conn else {
            unreachable!("start_tunnel builds a tunnel")
        };
        let stale = Instant::now() - TUNNEL_MEDIA_MAX_AGE - Duration::from_millis(1);
        let lane = &tunnel.datagrams.0;
        lane.try_send((stale, vec![0x05, 1])).unwrap(); // voice, too old
        lane.try_send((stale, vec![0x03, 2])).unwrap(); // a ping, as old
        lane.try_send((stale, vec![0x02, 3])).unwrap(); // an end of transmission, too old
        tunnel.datagrams.try_send(vec![0x05, 4]).unwrap(); // voice, fresh
        let mut decoder = Decoder::new(true, TUNNEL_MAX_MESSAGE);
        let mut got = Vec::new();
        let mut chunk = [0u8; 1024];
        while got.len() < 2 {
            let n = server.read(&mut chunk).await.unwrap();
            decoder.feed(&chunk[..n]);
            while let Some(message) = decoder.next().unwrap() {
                got.push(message);
            }
        }
        assert_eq!(
            got,
            [
                Message::Binary(vec![0x03, 2]),
                Message::Binary(vec![0x05, 4])
            ]
        );
    }

    /// One server message on the tunnel, as a server writes it.
    async fn server_says<W: AsyncWrite + Unpin>(server: &mut W, parts: &[&[u8]]) {
        let mut wire = Vec::new();
        ws::encode_frame(&mut wire, ws::OP_BINARY, parts, None);
        server.write_all(&wire).await.unwrap();
    }

    /// The relay says nothing while a person walks to their other device or holds a
    /// prompt, and nothing keeps a tunnel talking before the sign-in is through. It
    /// gave up after 30 s of that, and the sign-in read a closed connection.
    #[tokio::test(start_paused = true)]
    async fn a_silent_tunnel_lives_through_a_persons_wait() {
        let (ours, mut server) = tokio::io::duplex(1 << 20);
        let mut link = start_tunnel(ours, Vec::new(), None);
        // The relay's longest wait (`CHOICE_WAIT`), after a first word from it
        server_says(&mut server, &[&[0x00], b"first"]).await;
        let mut word = [0u8; 5];
        link.control_recv.read_exact(&mut word).await.unwrap();
        tokio::time::sleep(Duration::from_secs(299)).await;
        server_says(&mut server, &[&[0x00], b"later"]).await;
        link.control_recv
            .read_exact(&mut word)
            .await
            .expect("the tunnel gave up on a person");
        assert_eq!(&word, b"later");
    }

    /// The control: past the sign-in the pongs flow, and a silent server is a dead one.
    #[tokio::test(start_paused = true)]
    async fn once_the_pongs_flow_a_silent_server_ends_the_tunnel() {
        let (ours, mut server) = tokio::io::duplex(1 << 20);
        let Link {
            conn,
            control_send: _control_send,
            mut control_recv,
            ..
        } = start_tunnel(ours, Vec::new(), None);
        let Conn::Tunnel(mut tunnel) = conn else {
            unreachable!("start_tunnel builds a tunnel")
        };
        let mut datagrams_in = tunnel.datagrams_in.take().unwrap();
        server_says(&mut server, &[&[0x05, 1]]).await;
        datagrams_in.recv().await.unwrap();
        let started = tokio::time::Instant::now();
        let mut rest = Vec::new();
        control_recv.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty());
        assert!(started.elapsed() <= TUNNEL_IDLE_TIMEOUT + Duration::from_secs(1));
    }
}
