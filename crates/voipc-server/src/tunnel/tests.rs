/// What a wait for something that must come allows: past it the relay hung, a slow
/// machine is not (the lanes' rule 1).
const HANG: Duration = Duration::from_secs(60);
use super::*;

use std::net::IpAddr;

use bytes::BytesMut;

use voipc_protocol::codec::{
    decode_server_msg, encode_client_msg, encode_server_msg, try_decode_frame, PROTOCOL_VERSION,
};
use voipc_protocol::messages::{ClientMessage, ServerMessage};
use voipc_protocol::video::VideoPacket;
use voipc_protocol::voice::{VoicePacket, VoicePacketType};

use crate::config::ServerConfig;
use crate::settings::ServerSettings;

const KEY: [u8; 4] = [0x11, 0x22, 0x33, 0x44];
const UPGRADE: &str = "GET /voipc HTTP/1.1\r\nHost: test\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n";

fn test_state() -> Arc<ServerState> {
    let config = ServerConfig {
        tcp_fallback: true,
        ..ServerConfig::default()
    };
    Arc::new(ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ))
}

/// Serve one in-memory connection; returns the client's end.
fn open(state: &Arc<ServerState>) -> DuplexStream {
    let (client, server) = tokio::io::duplex(1 << 20);
    tokio::spawn(serve(
        server,
        state.clone(),
        "127.0.0.1:1".parse().unwrap(),
        None,
    ));
    client
}

async fn read_head(io: &mut DuplexStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = io.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before the answer ended");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = ws::find_header_end(&buf) {
            let rest = buf.split_off(end);
            return (String::from_utf8(buf).unwrap(), rest);
        }
    }
}

/// A tunnel client over an in-memory pipe.
struct Client {
    io: DuplexStream,
    decoder: Decoder,
    control: BytesMut,
}

impl Client {
    async fn connect(state: &Arc<ServerState>) -> Self {
        Self::upgrade(open(state)).await
    }

    async fn upgrade(mut io: DuplexStream) -> Self {
        io.write_all(UPGRADE.as_bytes()).await.unwrap();
        let (head, rest) = read_head(&mut io).await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        // RFC 6455 §1.3's example key and answer
        assert_eq!(
            ws::header(&head, "sec-websocket-accept"),
            Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
        );
        let mut decoder = Decoder::new(false, MAX_MESSAGE);
        decoder.feed(&rest);
        Self {
            io,
            decoder,
            control: BytesMut::new(),
        }
    }

    async fn send(&mut self, parts: &[&[u8]]) {
        let mut out = Vec::new();
        ws::encode_frame(&mut out, ws::OP_BINARY, parts, Some(KEY));
        self.io.write_all(&out).await.unwrap();
    }

    async fn send_control(&mut self, msg: &ClientMessage) {
        self.send(&[&[0x00], &encode_client_msg(msg).unwrap()])
            .await;
    }

    async fn authenticate(&mut self, protocol_version: u32) {
        self.send_control(&ClientMessage::Authenticate {
            username: "tunnel".into(),
            protocol_version,
            app_version: "1.0.0".into(),
            identity_key: None,
            prekey_bundle: None,
            account: None,
        })
        .await;
    }

    /// The next message, `None` once the tunnel is closed.
    async fn next(&mut self) -> Option<Message> {
        tokio::time::timeout(HANG, async {
            loop {
                if let Some(message) = self.decoder.next().unwrap() {
                    return Some(message);
                }
                let mut chunk = [0u8; 4096];
                let n = self.io.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    return None;
                }
                self.decoder.feed(&chunk[..n]);
            }
        })
        .await
        .expect("the tunnel answered within 5 s")
    }

    /// The next control message from the server; media is skipped.
    async fn next_control(&mut self) -> ServerMessage {
        loop {
            if let Some(payload) = try_decode_frame(&mut self.control).unwrap() {
                return decode_server_msg(&payload).unwrap();
            }
            match self.next().await {
                Some(Message::Binary(data)) if data[0] == 0x00 => {
                    self.control.extend_from_slice(&data[1..])
                }
                Some(Message::Binary(_)) => {}
                other => panic!("expected a control message, got {other:?}"),
            }
        }
    }

    /// The next media packet within `wait`; control is skipped.
    async fn next_media(&mut self, wait: Duration) -> Option<Vec<u8>> {
        tokio::time::timeout(wait, async {
            loop {
                match self.next().await {
                    Some(Message::Binary(data)) if data[0] != 0x00 => return data,
                    Some(Message::Binary(data)) => self.control.extend_from_slice(&data[1..]),
                    other => panic!("expected media, got {other:?}"),
                }
            }
        })
        .await
        .ok()
    }
}

#[tokio::test]
async fn a_tunnelled_session_authenticates_and_relays_media() {
    let state = test_state();
    let mut client = Client::connect(&state).await;

    client.authenticate(PROTOCOL_VERSION).await;
    let session_id = match client.next_control().await {
        ServerMessage::Authenticated { session_id, .. } => session_id,
        other => panic!("unexpected reply: {other:?}"),
    };
    assert_eq!(state.sessions.len(), 1);

    // Media: a ping comes back as a pong
    client
        .send(&[&VoicePacket::ping(session_id, 77).to_bytes()])
        .await;
    let pong = client.next_media(HANG).await.expect("pong");
    let pong = VoicePacket::from_bytes(&pong).unwrap();
    assert_eq!(pong.packet_type, VoicePacketType::Pong);
    assert_eq!(pong.sequence, 77);

    // A foreign session id in the header is dropped, not answered
    client
        .send(&[&VoicePacket::ping(session_id + 1, 78).to_bytes()])
        .await;
    assert!(client
        .next_media(Duration::from_millis(300))
        .await
        .is_none());

    // Video: fragments, one message each, are accepted (no viewers, so
    // they go nowhere) and the session stays healthy
    for index in 0..2u8 {
        let packet = VideoPacket::encrypted_fragment(
            true,
            session_id,
            1,
            index,
            2,
            0,
            1,
            0x5EED,
            vec![7; 100],
        )
        .to_bytes();
        client.send(&[&packet]).await;
    }
    client
        .send(&[&VoicePacket::ping(session_id, 79).to_bytes()])
        .await;
    let pong = client.next_media(HANG).await.expect("pong after video");
    assert_eq!(VoicePacket::from_bytes(&pong).unwrap().sequence, 79);

    // Closing the tunnel cleans the session up
    let mut close = Vec::new();
    ws::encode_frame(
        &mut close,
        ws::OP_CLOSE,
        &[&1000u16.to_be_bytes()],
        Some(KEY),
    );
    client.io.write_all(&close).await.unwrap();
    tokio::time::timeout(HANG, async {
        while !state.sessions.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("session removed");
    // Once, however much it said: the minute line and the Load tab show it
    assert_eq!(
        state.limits.take_counts().get(&("tcp fallback", "session")),
        Some(&1)
    );
}

/// The handler's last word must not be lost to a reset: the client reads
/// it, then the server's Close, then the end of the stream.
#[tokio::test]
async fn a_refused_login_hears_why_before_the_tunnel_closes() {
    let state = test_state();
    let mut client = Client::connect(&state).await;
    client.authenticate(PROTOCOL_VERSION - 1).await;
    match client.next_control().await {
        ServerMessage::Refused { text, .. } => {
            assert!(text.contains("version mismatch"), "{text}")
        }
        other => panic!("unexpected reply: {other:?}"),
    }
    assert_eq!(client.next().await, Some(Message::Close));
    assert_eq!(client.next().await, None);
    // Nobody signed in, so no session fell back to TCP: a stranger's word is not logged
    assert_eq!(
        state.limits.take_counts().get(&("tcp fallback", "session")),
        None
    );
}

/// A control handler that does not end by itself is stopped, and is gone before its connection
/// hands its slot back: the other way round, the pre pool would keep a slot nobody holds.
#[tokio::test(start_paused = true)]
async fn a_handler_that_is_stopped_gives_its_slot_back_first() {
    use std::sync::atomic::Ordering;
    let state = test_state();
    let peer = "127.0.0.1:1".parse().unwrap();
    let (io, server) = tokio::io::duplex(1 << 20);
    let slot = state
        .limits
        .acquire_slot(IpAddr::from([127, 0, 0, 1]))
        .unwrap();
    let served = tokio::spawn({
        let state = state.clone();
        async move {
            let _slot = slot;
            serve(server, state, peer, None).await;
        }
    });
    let mut client = Client::upgrade(io).await;
    client.authenticate(PROTOCOL_VERSION).await;
    while !matches!(
        client.next_control().await,
        ServerMessage::Authenticated { .. }
    ) {}

    // Stuck in the middle of a message: a join waits for the channels, as its cleanup does
    let held = state.channels.write().await;
    client
        .send_control(&ClientMessage::JoinChannel {
            channel_id: 0,
            password: None,
        })
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(client);
    tokio::time::timeout(HANG, served)
        .await
        .expect("the connection ends without its handler")
        .unwrap();
    let limits = &state.limits;
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 0);
    assert_eq!(limits.total.load(Ordering::Relaxed), 0);
    drop(held);
    tokio::time::timeout(HANG, async {
        while !state.sessions.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("session removed");
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_kick_reason_arrives_before_the_tunnel_closes() {
    let state = test_state();
    let mut client = Client::connect(&state).await;
    client.authenticate(PROTOCOL_VERSION).await;
    let session_id = match client.next_control().await {
        ServerMessage::Authenticated { session_id, .. } => session_id,
        other => panic!("unexpected reply: {other:?}"),
    };

    // What an admin kick does (session::force_disconnect)
    let close = {
        let session = state.sessions.get(&session_id).unwrap();
        let reason = ServerMessage::Disconnected {
            reason: "bye".into(),
        };
        session
            .control_tx
            .try_send(encode_server_msg(&reason).unwrap().into())
            .unwrap();
        session.close.clone()
    };
    close.notify_one();

    loop {
        if let ServerMessage::Disconnected { reason } = client.next_control().await {
            assert_eq!(reason, "bye");
            break;
        }
    }
    assert_eq!(client.next().await, Some(Message::Close));
}

#[tokio::test]
async fn anything_but_the_tunnel_upgrade_is_refused() {
    let state = test_state();
    for (request, status) in [
        (UPGRADE.replacen("/voipc", "/other", 1), "404"),
        (UPGRADE.replacen("GET", "POST", 1), "405"),
        (
            UPGRADE.replacen("Sec-WebSocket-Version: 13", "Sec-WebSocket-Version: 8", 1),
            "426",
        ),
        (
            "GET /voipc HTTP/1.1\r\nHost: test\r\n\r\n".to_string(),
            "400",
        ),
    ] {
        let mut io = open(&state);
        io.write_all(request.as_bytes()).await.unwrap();
        let (head, _) = read_head(&mut io).await;
        assert!(
            head.starts_with(&format!("HTTP/1.1 {status}")),
            "{request:?} got {head}"
        );
    }
    assert!(state.sessions.is_empty());
}

#[tokio::test]
async fn an_unmasked_frame_ends_the_tunnel() {
    // RFC 6455 §5.1: the server must close on an unmasked client frame
    let state = test_state();
    let mut client = Client::connect(&state).await;
    let mut frame = Vec::new();
    ws::encode_frame(&mut frame, ws::OP_BINARY, &[&[0x05; 20]], None);
    client.io.write_all(&frame).await.unwrap();
    assert_eq!(client.next().await, None);
}

/// quinn sends datagrams ahead of stream data, and the control stream
/// ahead of video: so must the writer, or voice queues behind a share.
#[tokio::test]
async fn the_writer_sends_voice_then_control_then_video() {
    let (handler_end, bridge) = tokio::io::duplex(1024);
    let (bridge_read, _bridge_write) = tokio::io::split(bridge);
    let (handler_read, mut handler_write) = tokio::io::split(handler_end);
    let (datagram_tx, datagram_rx) = DatagramLane::channel(8);
    let (video_tx, video_rx) = mpsc::channel(8);
    for i in 0..3u8 {
        video_tx.send(Bytes::from(vec![0x13, i])).await.unwrap();
    }
    handler_write.write_all(b"ctl").await.unwrap();
    datagram_tx
        .try_send(Bytes::from_static(&[0x05, 9]))
        .unwrap();

    let (mut client, server) = tokio::io::duplex(1 << 16);
    let (_cameras_tx, cameras_rx) = mpsc::channel(1);
    let writer = tokio::spawn(write_side(
        server,
        bridge_read,
        datagram_rx,
        video_rx,
        cameras_rx,
    ));
    let mut decoder = Decoder::new(false, MAX_MESSAGE);
    let mut got = Vec::new();
    let mut chunk = [0u8; 1024];
    while got.len() < 5 {
        let n = client.read(&mut chunk).await.unwrap();
        decoder.feed(&chunk[..n]);
        while let Some(message) = decoder.next().unwrap() {
            got.push(message);
        }
    }
    let binary = |b: &[u8]| Message::Binary(b.to_vec());
    assert_eq!(
        got,
        [
            binary(&[0x05, 9]),
            binary(b"\0ctl"),
            binary(&[0x13, 0]),
            binary(&[0x13, 1]),
            binary(&[0x13, 2])
        ]
    );

    // Closed media lanes do not end it; the handler hanging up does, and
    // a Close goes out first
    drop((datagram_tx, video_tx));
    tokio::task::yield_now().await;
    assert!(!writer.is_finished());
    drop((handler_read, handler_write));
    loop {
        let n = client.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed without a Close frame");
        decoder.feed(&chunk[..n]);
        if let Some(message) = decoder.next().unwrap() {
            assert_eq!(message, Message::Close);
            break;
        }
    }
    writer.await.unwrap();
}

/// Voice that waited in the datagram lane past MEDIA_MAX_AGE (a stalled
/// socket) is not sent: a stall no longer ends in a burst of stale voice.
/// A pong is sent however long it waited, it times the link.
#[tokio::test]
async fn the_writer_drops_voice_that_waited_too_long() {
    let (_handler_end, bridge) = tokio::io::duplex(1024);
    let (bridge_read, _bridge_write) = tokio::io::split(bridge);
    let (datagram_tx, datagram_rx) = DatagramLane::channel(8);
    let (_video_tx, video_rx) = mpsc::channel(8);
    let stale = Instant::now() - MEDIA_MAX_AGE - Duration::from_millis(1);
    for packet in [[0x05, 1], [0x04, 2], [0x15, 3]] {
        datagram_tx
            .0
            .try_send((stale, Bytes::copy_from_slice(&packet)))
            .unwrap();
    }
    datagram_tx
        .try_send(Bytes::from_static(&[0x05, 4]))
        .unwrap();

    let (mut client, server) = tokio::io::duplex(1 << 16);
    let (_cameras_tx, cameras_rx) = mpsc::channel(1);
    let _writer = tokio::spawn(write_side(
        server,
        bridge_read,
        datagram_rx,
        video_rx,
        cameras_rx,
    ));
    let mut decoder = Decoder::new(false, MAX_MESSAGE);
    let mut got = Vec::new();
    let mut chunk = [0u8; 1024];
    while got.len() < 2 {
        let n = client.read(&mut chunk).await.unwrap();
        decoder.feed(&chunk[..n]);
        while let Some(message) = decoder.next().unwrap() {
            got.push(message);
        }
    }
    let binary = |b: &[u8]| Message::Binary(b.to_vec());
    assert_eq!(got, [binary(&[0x04, 2]), binary(&[0x05, 4])]);
}

// ── Files on http/1.1 ────────────────────────────────────────────────

use crate::files::test_support::{blob, path_of, read_ticket, state_with_files, upload_ticket};

/// One answer: the head, and a body of its Content-Length.
async fn answer(io: &mut DuplexStream, rest: &mut Vec<u8>) -> (String, Vec<u8>) {
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(end) = ws::find_header_end(rest) {
            break end;
        }
        let n = io.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before the answer");
        rest.extend_from_slice(&chunk[..n]);
    };
    let after = rest.split_off(end);
    let head = String::from_utf8(std::mem::replace(rest, after)).unwrap();
    let len: usize = ws::header(&head, "content-length").map_or(0, |v| v.parse().unwrap());
    while rest.len() < len {
        let n = io.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed inside the body");
        rest.extend_from_slice(&chunk[..n]);
    }
    let after = rest.split_off(len);
    (head, std::mem::replace(rest, after))
}

/// A native client's file transfer: one connection, several requests,
/// whether or not the TCP fallback is on.
#[tokio::test]
async fn files_go_over_http1_with_the_fallback_off() {
    let (state, _dir) = state_with_files(|_| {});
    assert!(!state.tcp_fallback);
    let (bytes, hash) = blob(1024 * 1024 + 500, 1);
    let up = upload_ticket(&state, hash, bytes.len() as u64);
    let mut io = open(&state);
    let mut rest = Vec::new();
    for (i, chunk) in bytes.chunks(1024 * 1024).enumerate() {
        let head = format!(
            "PUT {}?offset={} HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer {up}\r\n\
                 Content-Length: {}\r\n\r\n",
            path_of(&hash),
            i * 1024 * 1024,
            chunk.len()
        );
        io.write_all(head.as_bytes()).await.unwrap();
        io.write_all(chunk).await.unwrap();
        let (head, _) = answer(&mut io, &mut rest).await;
        let want = if i == 0 {
            "HTTP/1.1 204"
        } else {
            "HTTP/1.1 201"
        };
        assert!(head.starts_with(want), "{head}");
        assert!(head.contains("connection: keep-alive"), "{head}");
    }

    let down = read_ticket(&state, hash);
    let mut got = Vec::new();
    while got.len() < bytes.len() {
        let head = format!(
            "GET {} HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer {down}\r\n\
                 Range: bytes={}-\r\n\r\n",
            path_of(&hash),
            got.len()
        );
        io.write_all(head.as_bytes()).await.unwrap();
        let (head, body) = answer(&mut io, &mut rest).await;
        assert!(head.starts_with("HTTP/1.1 206"), "{head}");
        got.extend_from_slice(&body);
    }
    assert_eq!(got, bytes);
    // Asked to close: answered, then closed
    let head = format!(
        "GET {} HTTP/1.1\r\nAuthorization: Bearer wrong\r\nConnection: close\r\n\r\n",
        path_of(&hash)
    );
    io.write_all(head.as_bytes()).await.unwrap();
    let (head, _) = answer(&mut io, &mut rest).await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    let mut end = [0u8; 1];
    assert_eq!(io.read(&mut end).await.unwrap(), 0);
}

/// A file connection leaves the pre-authentication pool, which voice joins
/// from its address need, once it has shown a good ticket, and its slot
/// is back there for the accept loop when it ends (R1-06).
#[tokio::test]
async fn a_file_connection_with_a_good_ticket_leaves_the_pre_pool() {
    use std::sync::atomic::Ordering;
    let (state, _dir) = state_with_files(|_| {});
    let limits = state.limits.clone();
    // What the accept loop took for this connection
    limits.acquire("127.0.0.1".parse().unwrap()).unwrap();
    let (bytes, hash) = blob(10, 3);
    let up = upload_ticket(&state, hash, 10);
    let mut io = open(&state);
    let mut rest = Vec::new();
    let wrong = format!(
        "GET {} HTTP/1.1\r\nAuthorization: Bearer wrong\r\n\r\n",
        path_of(&hash)
    );
    io.write_all(wrong.as_bytes()).await.unwrap();
    let (head, _) = answer(&mut io, &mut rest).await;
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 1);

    let put = format!(
        "PUT {}?offset=0 HTTP/1.1\r\nAuthorization: Bearer {up}\r\nContent-Length: 10\r\n\r\n",
        path_of(&hash)
    );
    io.write_all(put.as_bytes()).await.unwrap();
    io.write_all(&bytes).await.unwrap();
    let (head, _) = answer(&mut io, &mut rest).await;
    assert!(head.starts_with("HTTP/1.1 201"), "{head}");
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 0);
    assert_eq!(limits.files_total.load(Ordering::Relaxed), 1);

    drop(io);
    tokio::time::timeout(HANG, async {
        while limits.files_total.load(Ordering::Relaxed) != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the file slot is given back");
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 1);
}

/// A PUT refused before its body (here a 409 at the wrong offset) is
/// answered, and then its body is read before the close: closed with it
/// unread, the socket would reset, and a Windows peer loses the answer
/// (P9-01).
#[tokio::test]
async fn a_refused_put_has_its_body_read_before_the_close() {
    let (state, _dir) = state_with_files(|_| {});
    let (bytes, hash) = blob(1000, 4);
    let up = upload_ticket(&state, hash, 1000);
    let mut io = open(&state);
    let head = format!(
        "PUT {}?offset=500 HTTP/1.1\r\nAuthorization: Bearer {up}\r\nContent-Length: 500\r\n\r\n",
        path_of(&hash)
    );
    io.write_all(head.as_bytes()).await.unwrap();
    let (answer, _) = answer(&mut io, &mut Vec::new()).await;
    assert!(answer.starts_with("HTTP/1.1 409"), "{answer}");
    assert!(answer.contains("upload-offset: 0"), "{answer}");
    // Sent after the answer was read, as a peer slower than the relay
    tokio::time::sleep(Duration::from_millis(100)).await;
    io.write_all(&bytes[500..])
        .await
        .expect("the relay still reads the body");
    let mut end = [0u8; 1];
    assert_eq!(io.read(&mut end).await.unwrap(), 0);
}

#[tokio::test]
async fn a_file_request_must_be_plain_and_small() {
    let (state, _dir) = state_with_files(|_| {});
    let (_, hash) = blob(10, 2);
    let up = upload_ticket(&state, hash, 10);
    for (head, status) in [
        (
            format!(
                "PUT {} HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
                path_of(&hash)
            ),
            "501",
        ),
        // More than the upload has left: refused before a byte is read
        (
            format!(
                "PUT {}?offset=0 HTTP/1.1\r\nAuthorization: Bearer {up}\r\nContent-Length: 11\r\n\r\n",
                path_of(&hash)
            ),
            "413",
        ),
        // No ticket: refused before the body too, however large
        (
            format!(
                "PUT {}?offset=0 HTTP/1.1\r\nContent-Length: 1048577\r\n\r\n",
                path_of(&hash)
            ),
            "401",
        ),
        (
            format!(
                "PUT {} HTTP/1.1\r\nContent-Length: ten\r\n\r\n",
                path_of(&hash)
            ),
            "400",
        ),
        (format!("GET {}\r\n\r\n", path_of(&hash)), "400"),
        // S-029: what a proxy in front might read otherwise
        (
            format!(
                "PUT {}?offset=0 HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n",
                path_of(&hash)
            ),
            "400",
        ),
        (
            format!(
                "PUT {}?offset=0 HTTP/1.1\r\nContent-Length: +5\r\n\r\n",
                path_of(&hash)
            ),
            "400",
        ),
        (
            format!(
                "GET {} HTTP/1.1\nAuthorization: Bearer {up}\r\n\r\n",
                path_of(&hash)
            ),
            "400",
        ),
        ("GET /f/v1/nothex HTTP/1.1\r\n\r\n".to_string(), "404"),
        (format!("DELETE {} HTTP/1.1\r\n\r\n", path_of(&hash)), "405"),
    ] {
        let mut io = open(&state);
        io.write_all(head.as_bytes()).await.unwrap();
        let (answer, _) = answer(&mut io, &mut Vec::new()).await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{head:?} -> {answer}"
        );
    }
}

/// With the fallback off, the tunnel's path says so in a status the
/// native client reads as "this server has no TCP fallback".
#[tokio::test]
async fn the_tunnel_is_refused_with_403_when_the_fallback_is_off() {
    let (state, _dir) = state_with_files(|_| {});
    let mut io = open(&state);
    io.write_all(UPGRADE.as_bytes()).await.unwrap();
    let (head, _) = read_head(&mut io).await;
    assert!(head.starts_with("HTTP/1.1 403"), "{head}");
    // The other refusals keep their meaning
    let mut io = open(&state);
    io.write_all(UPGRADE.replacen("/voipc", "/other", 1).as_bytes())
        .await
        .unwrap();
    let (head, _) = read_head(&mut io).await;
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
}
