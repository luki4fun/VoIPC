//! The TCP fallback: a whole client session — control, voice, screen audio
//! and video — tunnelled through one WebSocket on the page's TLS port, for
//! clients that cannot reach the QUIC endpoint because something on the way
//! drops UDP. Offered only with `tcp_fallback`, at `GET /voipc` on TLS ALPN
//! `http/1.1` (which the relay always offers, for files on `/f/`: see
//! `alpn_protocols` in main.rs); browsers and the native client speak the
//! same thing.
//!
//! It is the QUIC session on another carrier (`web::run_session`): the same
//! control handler behind an in-process duplex, the same relay, the same
//! whole-frame video admission. Every binary message is one of two kinds: a
//! first byte 0x00 tags a chunk of the control byte stream (the framing of
//! the QUIC control stream, unchanged), anything else is one media packet
//! exactly as it travels as a QUIC datagram or a video stream record — no
//! media packet type is 0x00.
//!
//! What QUIC did by itself, and a TCP stream does not, is done here:
//! - **Priority.** quinn sends datagrams ahead of stream data and the control
//!   stream ahead of video; the writer takes datagrams (voice) first, then
//!   control, then the share's video, then cameras, one message at a time.
//! - **No queue behind the priority.** Every message is flushed as it is
//!   written: when the socket is full, tokio-rustls would otherwise take up
//!   to 64 KiB more into rustls's own buffer, first in, first out.
//!   TCP_NOTSENT_LOWAT keeps the kernel's unsent queue short, so voice waits
//!   behind at most that much video.
//! - **Liveness from the peer's kernel.** Keepalive (main.rs) and
//!   TCP_USER_TIMEOUT find a dead peer in about 30 s, like QUIC's idle
//!   timeout — not page timers, which a background tab runs once a minute.
//! - **A lingering close.** The writer delivers the handler's last message (a
//!   kick reason, an `AuthError`) and closes the WebSocket, and the reader
//!   keeps reading until the client answers: a socket closed with unread data
//!   makes Linux send a reset, which discards that message on its way out.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf,
};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use voipc_protocol::types::SessionId;
use voipc_protocol::ws::{self, Decoder, Message};

use crate::media;
use crate::state::ServerState;
use crate::web::{self, DatagramSink, KeyframeHook, SessionStart};

/// Where the tunnel is, the WebTransport session's twin.
const PATH: &str = "/voipc";
/// Largest upgrade request read before giving up.
const MAX_HEAD: usize = 8 * 1024;
/// A connection has this long to send a request head.
pub(crate) const HEAD_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest message accepted: a 64 KiB control chunk plus its tag. Clients
/// send smaller ones, and media packets are far smaller still
/// (`media::MAX_PACKET_SIZE`).
const MAX_MESSAGE: usize = 64 * 1024 + 1;
/// Control bytes per message sent, so a voice packet never waits long behind one.
const CONTROL_CHUNK: usize = 16 * 1024;
/// No message at all for this long ends the session. Only a backstop: the
/// server's control Ping every 60 s draws a reply from every client, and a
/// dead peer is found by keepalive and TCP_USER_TIMEOUT long before this.
/// Before sign-in there is no Ping, and a person may hold a prompt this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(310);
const _: () =
    assert!(IDLE_TIMEOUT.as_secs() > crate::accounts::db::provider::CHOICE_WAIT.as_secs());
/// Datagram lane, in packets: voice from every speaker, pongs, screen audio.
/// A full lane drops the new packet, as UDP would, and the writer drops what
/// waited too long ([`MEDIA_MAX_AGE`]).
const DATAGRAM_LANE: usize = 64;
/// Media that waited longer than this in the datagram lane is not sent: it
/// would only reach the listener as stale voice, played late or evicted. A
/// stalled socket used to end in a burst of the lane's 64 packets, the oldest
/// first, over a second of one speaker's voice (1.15.0). Pongs are the
/// exception: they time the link, the stall included.
pub(crate) const MEDIA_MAX_AGE: Duration = Duration::from_millis(200);

/// The tunnel's datagram lane: each packet is stamped as it goes in, so the
/// writer can drop what waited too long ([`MEDIA_MAX_AGE`]).
pub(crate) struct DatagramLane(mpsc::Sender<(Instant, Bytes)>);

impl DatagramLane {
    /// A lane of `room` packets and its writer's end.
    pub(crate) fn channel(room: usize) -> (Self, mpsc::Receiver<(Instant, Bytes)>) {
        let (tx, rx) = mpsc::channel(room);
        (Self(tx), rx)
    }

    /// Queue a packet, or give it back: the lane is full (drop it, as UDP
    /// would) or gone.
    pub(crate) fn try_send(&self, packet: Bytes) -> Result<(), mpsc::error::TrySendError<Bytes>> {
        use mpsc::error::TrySendError;
        self.0
            .try_send((Instant::now(), packet))
            .map_err(|e| match e {
                TrySendError::Full((_, p)) => TrySendError::Full(p),
                TrySendError::Closed((_, p)) => TrySendError::Closed(p),
            })
    }
}

/// Whether a media packet queued at `queued` is too old for the wire now.
fn media_too_old(queued: Instant, packet: &[u8]) -> bool {
    packet.first() != Some(&(voipc_protocol::voice::VoicePacketType::Pong as u8))
        && queued.elapsed() > MEDIA_MAX_AGE
}
/// Video lane, in fragments. `VideoAdmission` admits a delta only with room
/// left for a whole keyframe (255 fragments) behind it, as in the QUIC bridge.
const VIDEO_LANE: usize = 512;
/// Camera lane (1.17), in fragments, as the QUIC bridge's camera queue: the writer takes it
/// after the share's video, so a camera never goes ahead of the share.
const CAMERA_LANE: usize = crate::web::CAMERA_QUEUE;
/// How long each side of a closing session waits for the other.
const DRAIN: Duration = Duration::from_secs(2);

/// Socket options the tunnel needs and the page does not: no Nagle delay on
/// small voice packets, a short unsent queue, and a dead peer found in about
/// 30 s. Best effort: a failure costs latency or detection time, nothing else.
pub fn tune(tcp: &TcpStream, peer: SocketAddr) {
    if let Err(e) = tcp.set_nodelay(true) {
        debug!(%peer, "TCP_NODELAY: {e}");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // Voice waits behind at most this much video in the kernel
        const NOTSENT_LOWAT: u32 = 16 * 1024;
        // A peer whose kernel stops acknowledging is gone, like QUIC's idle timeout
        const USER_TIMEOUT: Duration = Duration::from_secs(30);
        let sock = socket2::SockRef::from(tcp);
        if let Err(e) = sock.set_tcp_notsent_lowat(NOTSENT_LOWAT) {
            debug!(%peer, "TCP_NOTSENT_LOWAT: {e}");
        }
        if let Err(e) = sock.set_tcp_user_timeout(Some(USER_TIMEOUT)) {
            debug!(%peer, "TCP_USER_TIMEOUT: {e}");
        }
    }
}

/// Serve one connection that negotiated `http/1.1`: files on `/f/`
/// (`files::serve_http1`, always), the tunnel on `GET /voipc` (with
/// `tcp_fallback` on), a short refusal for anything else.
pub async fn serve<S>(
    mut stream: S,
    state: Arc<ServerState>,
    peer: SocketAddr,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut buf = Vec::new();
    let head = match tokio::time::timeout(HEAD_TIMEOUT, read_head(&mut stream, &mut buf)).await {
        Ok(Head::Got(head)) => head,
        Ok(Head::TooLarge) => {
            refuse(&mut stream, "431 Request Header Fields Too Large").await;
            debug!(%peer, "request head too large");
            return;
        }
        Ok(Head::Closed) => return,
        Err(_) => {
            debug!(%peer, "request head timed out");
            return;
        }
    };
    let target = head.lines().next().and_then(|l| l.split(' ').nth(1));
    if target.is_some_and(crate::files::is_file_path) {
        crate::files::serve_http1(stream, head, buf, state, peer).await;
        return;
    }
    if let Err(e) = upgrade(&mut stream, &head, state.tcp_fallback).await {
        debug!(%peer, "tunnel refused: {e}");
        return;
    }
    run(stream, buf, state, peer, binding).await;
}

/// What `read_head` found.
pub(crate) enum Head {
    Got(String),
    /// Over `MAX_HEAD` without its end.
    TooLarge,
    /// The connection ended (or failed) before a whole head.
    Closed,
}

/// Read one request head into `buf` and take it out: what arrived after it
/// stays in `buf`, since a client may send a body or its first frame right
/// behind the request.
pub(crate) async fn read_head<S: AsyncRead + Unpin>(stream: &mut S, buf: &mut Vec<u8>) -> Head {
    let mut chunk = [0u8; 1024];
    let end = loop {
        if let Some(end) = ws::find_header_end(buf) {
            break end;
        }
        if buf.len() > MAX_HEAD {
            return Head::TooLarge;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Head::Closed,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let rest = buf.split_off(end);
    let head = String::from_utf8_lossy(buf).into_owned();
    *buf = rest;
    Head::Got(head)
}

/// Answer the request head: 101 for the tunnel, a status line for anything
/// else. With the fallback off the path is refused with 403, which the
/// native client reads as "this server has no TCP fallback" (since `http/1.1`
/// is offered for files anyway, the TLS handshake no longer says it).
async fn upgrade<S>(stream: &mut S, head: &str, enabled: bool) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let request = match ws::parse_upgrade(head) {
        Ok(request) if request.path != PATH => {
            refuse(stream, "404 Not Found").await;
            anyhow::bail!("not the tunnel's path");
        }
        Ok(_) if !enabled => {
            refuse(stream, "403 Forbidden").await;
            anyhow::bail!("the TCP fallback is off");
        }
        Ok(request) => request,
        Err(status) => {
            refuse(stream, status).await;
            anyhow::bail!("bad upgrade request: {status}");
        }
    };
    // No Sec-WebSocket-Extensions in the answer: nothing is negotiated, so a
    // browser's permessage-deflate offer is declined
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&request.key)
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// Answer a request we will not upgrade, then let the caller hang up.
async fn refuse<S: AsyncWrite + Unpin>(stream: &mut S, status: &str) {
    let _ = stream
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nSec-WebSocket-Version: 13\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
    let _ = stream.shutdown().await;
}

/// RFC 6455: base64(SHA-1(key + GUID)).
fn accept_key(key: &str) -> String {
    use base64::Engine as _;
    let digest = ring::digest::digest(
        &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
        format!("{key}{}", ws::GUID).as_bytes(),
    );
    base64::engine::general_purpose::STANDARD.encode(digest.as_ref())
}

/// Bridge one tunnelled session onto the control handler and the media relay
/// until either side goes away (the twin of `web::run_session`).
async fn run<S>(
    stream: S,
    leftover: Vec<u8>,
    state: Arc<ServerState>,
    peer: SocketAddr,
    binding: Option<[u8; voipc_crypto::bind::BIND_LEN]>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let label = format!("tcp:{}", peer.ip());
    // A client that won the race on QUIC closes this unused: "established" waits for its first word
    debug!(peer = %label, "tunnel opened");

    let SessionStart {
        mut handler,
        bridge,
        media_rx,
        sid_rx,
        link,
    } = web::start_session(&label, peer.ip(), &state, binding);
    let (bridge_read, bridge_write) = tokio::io::split(bridge);
    let (stream_read, stream_write) = tokio::io::split(stream);
    let (datagram_tx, datagram_rx) = DatagramLane::channel(DATAGRAM_LANE);
    let (video_tx, video_rx) = mpsc::channel(VIDEO_LANE);
    let (camera_tx, camera_rx) = mpsc::channel(CAMERA_LANE);

    let mut reader = tokio::spawn(read_side(
        stream_read,
        leftover,
        bridge_write,
        sid_rx,
        state.clone(),
    ));
    let mut writer = tokio::spawn(write_side(
        stream_write,
        bridge_read,
        datagram_rx,
        video_rx,
        camera_rx,
    ));
    // Ends only with the session (cleanup drops its media queue) or with the
    // writer (the lanes close), so nothing waits on it.
    let media = tokio::spawn(web::pump_media_out(
        DatagramSink::Tunnel(datagram_tx),
        media_rx,
        video_tx,
        Some(camera_tx),
        KeyframeHook::Core(state),
        false,
        // Its keyframe asks; never behind: the tunnel's writer has no per-frame acks
        Some(link),
    ));

    tokio::select! {
        // The client closed, broke the framing or went away: there is nobody
        // left to deliver anything to.
        _ = &mut reader => debug!(peer = %label, "client side ended"),
        // A write failed, or the handler is done and the goodbye went out
        _ = &mut writer => {
            debug!(peer = %label, "server side ended");
            let _ = tokio::time::timeout(DRAIN, &mut reader).await;
        }
        // Kick, ban, failed authentication, shutdown: the writer delivers
        // what the handler wrote last and closes the tunnel, then the reader
        // waits for the client's answer so the socket never closes unread.
        _ = &mut handler => {
            debug!(peer = %label, "control handler ended");
            let _ = tokio::time::timeout(DRAIN, &mut writer).await;
            let _ = tokio::time::timeout(DRAIN, &mut reader).await;
        }
    }

    // Dropping both halves of the bridge is the handler's EOF: it runs its
    // normal session cleanup.
    reader.abort();
    writer.abort();
    media.abort();
    if !handler.is_finished()
        && tokio::time::timeout(Duration::from_secs(10), &mut handler)
            .await
            .is_err()
    {
        warn!(peer = %label, "control handler did not exit after EOF, aborting");
        handler.abort();
    }
    debug!(peer = %label, "session ended");
}

/// Client → server: control chunks into the handler's duplex, media packets
/// into the relay once the session id is known (before that there is nobody
/// to relay them for). Runs until the client closes, goes away or breaks the
/// framing — and goes on reading after the handler is gone, so the socket is
/// never closed with unread data.
async fn read_side<R: AsyncRead + Unpin>(
    mut stream: R,
    leftover: Vec<u8>,
    mut bridge: WriteHalf<DuplexStream>,
    mut sid_rx: oneshot::Receiver<SessionId>,
    state: Arc<ServerState>,
) {
    let mut decoder = Decoder::new(true, MAX_MESSAGE);
    decoder.feed(&leftover);
    let mut session: Option<SessionId> = None;
    let mut bridge_open = true;
    let mut spoke = false;
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        loop {
            let message = match decoder.next() {
                Ok(Some(message)) => message,
                Ok(None) => break,
                Err(e) => {
                    debug!("tunnel framing broken: {e}");
                    return;
                }
            };
            match message {
                Message::Binary(data) => match data.split_first() {
                    Some((0x00, control)) => {
                        if !spoke {
                            spoke = true;
                            // test-web.sh counts this line: a session the client runs here,
                            // not a race loser it closed unused
                            info!("session established over the TCP fallback");
                            // On a relay that means to serve UDP, a sign that it is closed
                            state.limits.count("tcp fallback", "session");
                        }
                        // A write fails once the handler is gone: what the
                        // client still says goes nowhere, but it is read
                        if bridge_open && bridge.write_all(control).await.is_err() {
                            bridge_open = false;
                        }
                    }
                    Some(_) => {
                        if session.is_none() {
                            session = sid_rx.try_recv().ok();
                        }
                        if let Some(session_id) = session {
                            media::handle_packet(session_id, Bytes::from(data), &state).await;
                        }
                    }
                    None => {}
                },
                Message::Close => return,
                // Text is not part of the protocol
                Message::Text(_) => return,
                // Nothing we ship sends pings: neither side of the tunnel
                // uses them, and a page cannot
                Message::Ping(_) | Message::Pong(_) => {}
            }
        }
        let read = tokio::time::timeout(IDLE_TIMEOUT, stream.read(&mut chunk)).await;
        let n = match read {
            Ok(Ok(n)) if n > 0 => n,
            _ => return,
        };
        decoder.feed(&chunk[..n]);
    }
}

/// Server → client, one message at a time: datagrams (voice) first, then
/// control, then video, and every message flushed as it is written.
///
/// Ends on control EOF — the handler is done — after delivering everything
/// it wrote and closing the tunnel, or on a write error. A closed media lane
/// only disables its branch: on a kick the relay lets go of the session
/// before the handler has written the reason.
async fn write_side<W: AsyncWrite + Unpin>(
    mut stream: W,
    mut bridge: ReadHalf<DuplexStream>,
    mut datagrams: mpsc::Receiver<(Instant, Bytes)>,
    mut video: mpsc::Receiver<Bytes>,
    mut cameras: mpsc::Receiver<Bytes>,
) {
    let mut control = vec![0u8; CONTROL_CHUNK];
    let (mut datagrams_open, mut video_open, mut cameras_open) = (true, true, true);
    let mut out = Vec::with_capacity(CONTROL_CHUNK + 16);
    loop {
        out.clear();
        // Every branch only receives (recv and read are cancel-safe); the
        // write happens below, outside the select. The control branch is
        // never disabled, so the select always has something to wait on.
        tokio::select! {
            biased;
            packet = datagrams.recv(), if datagrams_open => match packet {
                Some((queued, packet)) => {
                    if media_too_old(queued, &packet) {
                        continue;
                    }
                    ws::encode_frame(&mut out, ws::OP_BINARY, &[&packet], None)
                }
                None => {
                    datagrams_open = false;
                    continue;
                }
            },
            read = bridge.read(&mut control) => match read {
                Ok(0) | Err(_) => break,
                Ok(n) => ws::encode_frame(&mut out, ws::OP_BINARY, &[&[0x00], &control[..n]], None),
            },
            packet = video.recv(), if video_open => match packet {
                Some(packet) => ws::encode_frame(&mut out, ws::OP_BINARY, &[&packet], None),
                None => {
                    video_open = false;
                    continue;
                }
            },
            // Cameras last: each fragment is a record of its own, so theirs may come between
            // a share frame's
            packet = cameras.recv(), if cameras_open => match packet {
                Some(packet) => ws::encode_frame(&mut out, ws::OP_BINARY, &[&packet], None),
                None => {
                    cameras_open = false;
                    continue;
                }
            },
        }
        if send(&mut stream, &out).await.is_err() {
            return;
        }
    }
    // Everything the handler wrote went out: close properly, so the client
    // reads the last message rather than a reset
    out.clear();
    ws::encode_frame(&mut out, ws::OP_CLOSE, &[&1000u16.to_be_bytes()], None);
    let _ = send(&mut stream, &out).await;
    let _ = stream.shutdown().await;
}

/// Write one frame and flush it through TLS into the socket.
async fn send<W: AsyncWrite + Unpin>(stream: &mut W, frame: &[u8]) -> std::io::Result<()> {
    stream.write_all(frame).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests;
