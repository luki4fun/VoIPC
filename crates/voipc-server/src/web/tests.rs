/// What a wait for something that must come allows: past it the relay hung, a slow
/// machine is not (the lanes' rule 1).
const HANG: Duration = Duration::from_secs(60);
use super::*;

use std::pin::Pin;
use std::sync::Mutex;

use bytes::BytesMut;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use wtransport::config::{DnsLookupFuture, DnsResolver};
use wtransport::endpoint::endpoint_side::Client;
use wtransport::{ClientConfig, RecvStream};

use voipc_protocol::codec::{
    decode_server_msg, encode_client_msg, try_decode_frame, APP_VERSION, PROTOCOL_VERSION,
};
use voipc_protocol::messages::{ClientMessage, ServerMessage};
use voipc_protocol::video::{VideoPacket, MAX_FRAGMENTS_PER_FRAME};
use voipc_protocol::voice::{VoicePacket, VoicePacketType};

use crate::settings::ServerSettings;
use crate::video_link::ViewerLink;

/// Resolves every host name to the one test endpoint address — the same
/// trick the native client uses to send `NATIVE_SNI` while dialing an IP.
#[derive(Debug)]
struct Fixed(SocketAddr);

impl DnsResolver for Fixed {
    fn resolve(&self, _host: &str) -> Pin<Box<dyn DnsLookupFuture>> {
        let addr = self.0;
        Box::pin(async move { Ok(Some(addr)) })
    }
}

/// Accepts any certificate and records the SHA-256 of the leaf.
#[derive(Debug)]
struct Capture(Arc<Mutex<Option<[u8; 32]>>>);

impl ServerCertVerifier for Capture {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        *self.0.lock().unwrap() = Some(Sha256::digest(end_entity.as_ref()).into());
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}

/// An endpoint on 127.0.0.1 with a throwaway operator identity; returns
/// the SHA-256 of that operator certificate too.
fn test_server() -> (WebTransport, Arc<ServerState>, [u8; 32]) {
    let operator = Identity::self_signed(["localhost"]).unwrap();
    let der = operator.certificate_chain().as_slice()[0].der().to_vec();
    let native_hash: [u8; 32] = Sha256::digest(&der).into();
    let certs = vec![CertificateDer::from(der)];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        operator.private_key().secret_der().to_vec(),
    ));
    let config = ServerConfig {
        host: "127.0.0.1".into(),
        udp_port: 0,
        ..ServerConfig::default()
    };
    let web = WebTransport::bind(&config, certs, key).unwrap();
    let state = Arc::new(ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ));
    (web, state, native_hash)
}

/// Connects with `sni` as the TLS server name. The endpoint must outlive
/// the connection, so it is returned as well.
async fn connect(
    addr: SocketAddr,
    sni: &str,
    seen: Arc<Mutex<Option<[u8; 32]>>>,
) -> (Endpoint<Client>, Connection) {
    let (endpoint, connection) = connect_to(addr, sni, SESSION_PATH, seen).await;
    (endpoint, connection.unwrap())
}

/// `connect`, to a session at `path`, however that ends.
async fn connect_to(
    addr: SocketAddr,
    sni: &str,
    path: &str,
    seen: Arc<Mutex<Option<[u8; 32]>>>,
) -> (
    Endpoint<Client>,
    std::result::Result<Connection, wtransport::error::ConnectingError>,
) {
    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(Capture(seen)))
    .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let config = ClientConfig::builder()
        .with_bind_address("127.0.0.1:0".parse().unwrap())
        .with_custom_tls(tls)
        .dns_resolver(Fixed(addr))
        .build();
    let endpoint = Endpoint::client(config).unwrap();
    let connection = tokio::time::timeout(
        HANG,
        endpoint.connect(format!("https://{sni}:{}{path}", addr.port())),
    )
    .await
    .expect("the connect neither went through nor failed");
    (endpoint, connection)
}

#[tokio::test(start_paused = true)]
async fn a_viewers_drops_ask_within_its_gap_and_its_time_admission_ends_at_its_keyframe() {
    // A viewer that is behind is refused a delta; the drop asks for its keyframe once, and a
    // second drop right after the keyframe asks nobody while the viewer's gap is closed
    // (`video_link`), then once it opens (W3 review R1: it used to ask nobody until whatever
    // keyframe came, the sharer's 30 s one at worst)
    let link = Arc::new(ViewerLink::default());
    link.track_deliveries();
    // Its path queued: 400 ms against a least of 50 (the tunnel lane here samples none)
    let t0 = tokio::time::Instant::now();
    link.saw_rtt(Duration::from_millis(50), t0);
    link.saw_rtt(Duration::from_millis(400), t0);
    let (media_tx, media_rx) = mpsc::channel(64);
    let (video_tx, mut video_rx) = mpsc::channel(1024);
    let (lane_tx, _lane_rx) = crate::tunnel::DatagramLane::channel(16);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let hook = asks_into(&asked);
    let pump = tokio::spawn(pump_media_out(
        DatagramSink::Tunnel(lane_tx),
        media_rx,
        video_tx,
        None,
        hook,
        false,
        Some(link.clone()),
    ));
    let send = |packets: Vec<Bytes>| {
        let media_tx = media_tx.clone();
        async move {
            for packet in packets {
                media_tx.send(packet).await.unwrap();
            }
            // Let the pump take them at this instant
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
    };
    send(frame(true, 1, 2)).await;
    tokio::time::advance(Duration::from_millis(100)).await;
    send(frame(false, 2, 1)).await;
    // Frame 1 waits 301 ms, 251 past the least round trip: behind
    tokio::time::advance(Duration::from_millis(201)).await;
    send(frame(false, 3, 1)).await;
    // Gone (given up: no rate sample, so no window, which these tiny frames would not tell
    // anything): no longer behind, but the deltas wait for a keyframe
    link.delivered(of_7(1), tokio::time::Instant::now(), false);
    link.delivered(of_7(2), tokio::time::Instant::now(), false);
    send(frame(false, 4, 1)).await;
    send(frame(true, 5, 1)).await;
    send(frame(false, 6, 1)).await;
    // Behind again a second later: one more drop, within the gap
    tokio::time::advance(Duration::from_secs(1)).await;
    send(frame(false, 7, 1)).await;
    assert_eq!(
        *asked.lock().unwrap(),
        [7],
        "the second drop asked again inside the viewer's gap"
    );
    // A drop's start counts for its sharer's link counts for a second (row 4.6)
    let now = tokio::time::Instant::now();
    assert!(link.dropped_lately(now));
    assert!(!link.dropped_lately(now + Duration::from_secs(1)));
    // The drop goes on with the gap closed: nobody asked
    tokio::time::advance(Duration::from_millis(500)).await;
    send(frame(false, 8, 1)).await;
    assert_eq!(*asked.lock().unwrap(), [7]);
    // This path cannot carry the share (it showed a queue, and a drop holds it): its drop is
    // not asked for again once its gap opened (`video_link::Gap::Held`), and a delta that only
    // waits for the drop's keyframe says nothing of the link
    tokio::time::advance(Duration::from_millis(2600)).await;
    send(frame(false, 9, 1)).await;
    send(frame(false, 10, 1)).await;
    assert!(!link.dropped_lately(tokio::time::Instant::now()));
    drop(media_tx);
    pump.await.unwrap();

    let mut frames = Vec::new();
    while let Ok(packet) = video_rx.try_recv() {
        frames.push(u32::from_be_bytes(packet[5..9].try_into().unwrap()));
    }
    assert_eq!(frames, [1, 1, 2, 5, 6]);
    assert_eq!(
        *asked.lock().unwrap(),
        [7],
        "a path that cannot carry the share was asked for again"
    );
}

#[tokio::test(start_paused = true)]
async fn a_drop_on_a_path_with_room_is_asked_for_again_each_time_its_gap_opens() {
    // W3 review R1, W5: a drop asked for its keyframe only when it started, and one that
    // started inside the viewer's gap asked nobody. A viewer whose path has room (it shows no
    // queue: a lossy link) has it asked for within 2 s, again while the drop lasts
    let link = Arc::new(ViewerLink::default());
    link.track_deliveries();
    link.saw_rtt(Duration::from_millis(50), tokio::time::Instant::now());
    let (media_tx, media_rx) = mpsc::channel(64);
    // Room for one fragment, which nobody takes: every delta after it is refused for room
    let (video_tx, _video_rx) = mpsc::channel(1);
    let (lane_tx, _lane_rx) = crate::tunnel::DatagramLane::channel(16);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let hook = asks_into(&asked);
    let pump = tokio::spawn(pump_media_out(
        DatagramSink::Tunnel(lane_tx),
        media_rx,
        video_tx,
        None,
        hook,
        false,
        Some(link.clone()),
    ));
    let mut asks = Vec::new();
    for id in 1..=20u32 {
        let key = id == 1;
        for packet in frame(key, id, 1) {
            media_tx.send(packet).await.unwrap();
        }
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        asks.push(asked.lock().unwrap().len());
        tokio::time::advance(Duration::from_millis(500)).await;
    }
    drop(media_tx);
    pump.await.unwrap();
    // Frame 2 (at 0.5 s) starts the drop and asks; then every 2 s while it lasts
    assert_eq!(
        asks,
        [0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5]
    );
}

#[tokio::test(start_paused = true)]
async fn a_viewers_wait_for_its_first_keyframe_asks_nobody() {
    // An edge's viewer starts on a keyframe its join asked for already: the deltas before it
    // ask nobody, however long they come (the joiner asks again itself)
    let link = Arc::new(ViewerLink::default());
    let (media_tx, media_rx) = mpsc::channel(64);
    let (video_tx, mut video_rx) = mpsc::channel(1024);
    let (lane_tx, _lane_rx) = crate::tunnel::DatagramLane::channel(16);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let hook = asks_into(&asked);
    let pump = tokio::spawn(pump_media_out(
        DatagramSink::Tunnel(lane_tx),
        media_rx,
        video_tx,
        None,
        hook,
        true,
        Some(link.clone()),
    ));
    for id in 1..=10 {
        for packet in frame(false, id, 1) {
            media_tx.send(packet).await.unwrap();
        }
        // Let the pump take it at this instant
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_millis(500)).await;
    }
    for packet in frame(true, 11, 1) {
        media_tx.send(packet).await.unwrap();
    }
    drop(media_tx);
    pump.await.unwrap();
    assert!(
        asked.lock().unwrap().is_empty(),
        "the wait at the start asked"
    );
    assert_eq!(
        video_rx.try_recv().map(|p| p[5..9].to_vec()),
        Ok(vec![0, 0, 0, 11])
    );
    assert!(
        !link.dropped_lately(tokio::time::Instant::now()),
        "the wait at the start counted as a drop for the link"
    );
}

#[tokio::test]
async fn a_feed_asks_on_every_drop_as_before_and_a_viewer_once_in_its_gap() {
    // Two drops, each ended by a keyframe: an edge's feed asks for both (the share's budget
    // is its bound), a viewer only for the first
    let room = 3 + MAX_FRAGMENTS_PER_FRAME;
    let packets = [
        frame(false, 1, 3),
        frame(false, 2, 3),
        frame(true, 3, 3),
        frame(false, 4, 3),
        frame(false, 5, 3),
    ]
    .concat();
    let (_, _, asked) = pumped(packets.clone(), room, false).await;
    assert_eq!(asked, [7, 7]);
    let (_, _, asked) =
        pumped_for(packets, room, false, Some(Arc::new(ViewerLink::default()))).await;
    assert_eq!(asked, [7]);
}

/// W5 review R4: what the relay's feed to an edge drops is the relay's own drop (every viewer
/// on that edge loses the frame): counted for the share by why, as a viewer's drops are; each
/// drop's start still asks within the share's budget and counts for the Load view. An edge's
/// own pumps count frames, not the asks they make.
#[tokio::test]
async fn a_feeds_drops_are_the_relays_counted_by_why_and_an_edge_counts_frames() {
    // Two drops (no room for frames 2 and 4), the second given up until a keyframe (5)
    let room = 3 + MAX_FRAGMENTS_PER_FRAME;
    let packets = [
        frame(false, 1, 3),
        frame(false, 2, 3),
        frame(true, 3, 3),
        frame(false, 4, 3),
        frame(false, 5, 3),
    ]
    .concat();
    let run = |hook: KeyframeHook| {
        let packets = packets.clone();
        async move {
            let (media_tx, media_rx) = mpsc::channel(packets.len());
            let (video_tx, _video_rx) = mpsc::channel(room);
            let (lane_tx, _lane_rx) = crate::tunnel::DatagramLane::channel(16);
            for packet in packets {
                media_tx.send(packet).await.unwrap();
            }
            drop(media_tx);
            pump_media_out(
                DatagramSink::Tunnel(lane_tx),
                media_rx,
                video_tx,
                None,
                hook,
                false,
                None,
            )
            .await;
        }
    };
    let state = Arc::new(crate::state::test_support::make_state());
    run(KeyframeHook::Feed(state.clone())).await;
    let minute = state.video_drops.take_minute(|_| true);
    let counts = minute
        .get(&crate::video_stream::Stream::share(7))
        .copied()
        .unwrap_or_default();
    assert_eq!(counts.line(), "admission 2, give-up 1");
    assert_eq!(
        state
            .limits
            .take_counts()
            .get(&("edge", "feed dropped frames")),
        Some(&2),
        "each drop's start, as before"
    );
    // On an edge: the frames, once each, and no ask counted as a frame
    let frames = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let hook = {
        let (frames, asked) = (frames.clone(), asked.clone());
        KeyframeHook::Edge {
            ask: Arc::new(move |sharer| asked.lock().unwrap().push(sharer)),
            dropped: Arc::new(move |n| {
                frames.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
            }),
        }
    };
    run(hook).await;
    assert_eq!(frames.load(std::sync::atomic::Ordering::Relaxed), 3);
    assert_eq!(*asked.lock().unwrap(), [7, 7]);
}

/// A viewer's pump under its window (W3f), on a paused clock: what it handed to the stream
/// writer (frame ids), what went out as datagrams, whom it asked.
struct WindowRig {
    link: Arc<ViewerLink>,
    media_tx: mpsc::Sender<Bytes>,
    video_rx: mpsc::Receiver<Bytes>,
    lane_rx: mpsc::Receiver<(tokio::time::Instant, Bytes)>,
    asked: Arc<Mutex<Vec<SessionId>>>,
}

impl WindowRig {
    /// Its window: 1200 bytes (10 000 B/s over 2 x 50 ms + 20 ms), 300 ms the most a delta
    /// waits (250 ms past 50) while more waits than the path delivered in that long. A frame of
    /// 10 test fragments is 390 bytes.
    fn new() -> Self {
        let link = Arc::new(ViewerLink::default());
        link.track_deliveries();
        let t0 = tokio::time::Instant::now();
        link.saw_rtt(Duration::from_millis(50), t0);
        link.admitted(u32::MAX, 100, false, t0);
        link.delivered(u32::MAX, t0 + Duration::from_millis(10), true);
        link.saw_rtt(Duration::from_millis(120), t0);
        assert_eq!(link.window(t0), Some(1_200));
        let (media_tx, media_rx) = mpsc::channel(256);
        let (video_tx, video_rx) = mpsc::channel(1024);
        let (lane_tx, lane_rx) = crate::tunnel::DatagramLane::channel(16);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let hook = asks_into(&asked);
        tokio::spawn(pump_media_out(
            DatagramSink::Tunnel(lane_tx),
            media_rx,
            video_tx,
            None,
            hook,
            false,
            Some(link.clone()),
        ));
        Self {
            link,
            media_tx,
            video_rx,
            lane_rx,
            asked,
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    /// Its path keeps showing a queue (120 ms against a least of 50): its window holds.
    fn queued(&self) {
        let now = tokio::time::Instant::now();
        self.link.saw_rtt(Duration::from_millis(120), now);
    }

    async fn send(&self, packets: Vec<Bytes>) {
        self.queued();
        for packet in packets {
            self.media_tx.send(packet).await.unwrap();
        }
        Self::settle().await;
    }

    /// The frames handed to the writer since the last look, one id per frame.
    fn written(&mut self) -> Vec<u32> {
        let mut frames: Vec<u32> = Vec::new();
        while let Ok(packet) = self.video_rx.try_recv() {
            let id = u32::from_be_bytes(packet[5..9].try_into().unwrap());
            if frames.last() != Some(&id) {
                frames.push(id);
            }
        }
        frames
    }

    /// Frames 1 to `id` delivered now (those in flight).
    async fn delivered(&self, id: u32) {
        self.queued();
        for id in 1..=id {
            self.link
                .delivered(of_7(id), tokio::time::Instant::now(), true);
        }
        Self::settle().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_frame_that_does_not_fit_its_viewers_window_waits_whole_and_goes_when_there_is_room() {
    // W3f: the frames past a viewer's window wait at the relay, in order, not in its
    // connection: its voice goes on meanwhile, and a delivery lets them go
    let mut rig = WindowRig::new();
    rig.send(frame(true, 1, 10)).await;
    rig.send(frame(false, 2, 10)).await;
    rig.send(frame(false, 3, 10)).await;
    // 1170 bytes in flight: the next 390 do not fit
    rig.send(frame(false, 4, 10)).await;
    rig.send(frame(false, 5, 10)).await;
    assert_eq!(rig.written(), [1, 2, 3]);
    assert_eq!(rig.link.in_flight_bytes(), 1_170);
    // Voice never waits behind them
    rig.send(vec![Bytes::from_static(&[0x01, 0, 0, 0, 9])])
        .await;
    assert!(rig.lane_rx.try_recv().is_ok(), "voice waited behind video");
    // Frame 1 delivered: room for frame 4, whole, and not yet for frame 5
    rig.delivered(1).await;
    assert_eq!(rig.written(), [4]);
    assert_eq!(rig.video_rx.len(), 0);
    rig.delivered(3).await;
    assert_eq!(rig.written(), [5]);
    assert!(rig.asked.lock().unwrap().is_empty());
    assert!(!rig.link.dropped_lately(tokio::time::Instant::now()));
}

#[tokio::test(start_paused = true)]
async fn a_frame_behind_a_waiting_one_waits_too_even_when_it_would_fit() {
    // Frames reach the viewer in order: a small one never overtakes a large one that waits
    let mut rig = WindowRig::new();
    rig.send(frame(true, 1, 10)).await;
    rig.send(frame(false, 2, 10)).await;
    // 780 in flight: 780 more do not fit, 39 would
    rig.send(frame(false, 3, 20)).await;
    rig.send(frame(false, 4, 1)).await;
    assert_eq!(rig.written(), [1, 2]);
    rig.delivered(2).await;
    assert_eq!(rig.written(), [3, 4]);
}

#[tokio::test(start_paused = true)]
async fn a_delta_that_waits_too_long_is_dropped_with_what_waits_behind_it() {
    // A viewer whose link cannot carry the share: its oldest waiting delta waits 300 ms
    // (250 ms past its least round trip), then it and every frame behind it are dropped,
    // deltas are refused until a keyframe, and the drop asks for one
    let mut rig = WindowRig::new();
    rig.send(frame(true, 1, 10)).await;
    rig.delivered(1).await;
    rig.send(frame(false, 2, 10)).await;
    rig.send(frame(false, 3, 10)).await;
    rig.send(frame(false, 4, 10)).await;
    rig.send(frame(false, 5, 10)).await;
    tokio::time::advance(Duration::from_millis(200)).await;
    rig.send(frame(false, 6, 10)).await;
    assert_eq!(rig.written(), [1, 2, 3, 4]);
    assert!(rig.asked.lock().unwrap().is_empty());
    // 300 ms after frame 5 began to wait, with nothing else coming
    tokio::time::advance(Duration::from_millis(100)).await;
    WindowRig::settle().await;
    assert_eq!(*rig.asked.lock().unwrap(), [7]);
    assert!(rig.link.dropped_lately(tokio::time::Instant::now()));
    // Room again: nothing of the dropped frames goes, and deltas wait for the keyframe
    rig.delivered(4).await;
    rig.send(frame(false, 7, 10)).await;
    assert_eq!(rig.written(), Vec::<u32>::new());
    rig.send(frame(true, 8, 10)).await;
    rig.send(frame(false, 9, 10)).await;
    assert_eq!(rig.written(), [8, 9]);
    assert_eq!(*rig.asked.lock().unwrap(), [7]);
}

#[tokio::test(start_paused = true)]
async fn deltas_behind_a_keyframe_in_flight_wait_for_it_and_their_wait_counts_from_its_delivery() {
    // A link that carries the share may need longer for a keyframe than its window says (a
    // lossy link's retransmissions): the deltas behind it wait at the relay, and dropping
    // them would only cost the viewer another keyframe
    let mut rig = WindowRig::new();
    rig.send(frame(true, 1, 10)).await;
    rig.send(frame(false, 2, 10)).await;
    rig.send(frame(false, 3, 10)).await;
    rig.send(frame(false, 4, 10)).await;
    rig.send(frame(false, 5, 10)).await;
    rig.send(frame(false, 6, 10)).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    WindowRig::settle().await;
    assert_eq!(rig.written(), [1, 2, 3]);
    assert!(
        rig.asked.lock().unwrap().is_empty(),
        "dropped behind a keyframe"
    );
    // Delivered: frame 4 goes, and the wait of frames 5 and 6 (more than the path delivered
    // lately) counts from now
    rig.delivered(1).await;
    assert_eq!(rig.written(), [4]);
    tokio::time::advance(Duration::from_millis(299)).await;
    WindowRig::settle().await;
    assert!(rig.asked.lock().unwrap().is_empty());
    tokio::time::advance(Duration::from_millis(1)).await;
    WindowRig::settle().await;
    assert_eq!(*rig.asked.lock().unwrap(), [7]);
}

#[tokio::test(start_paused = true)]
async fn a_keyframe_waits_for_room_however_long_and_ends_the_wait_of_the_frames_before_it() {
    let mut rig = WindowRig::new();
    rig.send(frame(true, 1, 10)).await;
    rig.send(frame(false, 2, 10)).await;
    rig.send(frame(false, 3, 10)).await;
    rig.send(frame(false, 4, 10)).await;
    // A keyframe: frame 4 waits for nothing now; the keyframe waits for room
    rig.send(frame(true, 5, 10)).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    rig.send(frame(false, 6, 10)).await;
    assert_eq!(rig.written(), [1, 2, 3]);
    assert!(
        rig.asked.lock().unwrap().is_empty(),
        "a waiting keyframe dropped"
    );
    // Room: the keyframe whole, then the delta behind it
    rig.delivered(3).await;
    assert_eq!(rig.written(), [5, 6]);
    assert_eq!(rig.link.in_flight_bytes(), 780);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_keyframe_keeps_waiting_alone_when_too_much_piles_up_behind_it() {
    // Past two of the largest frames waiting, the deltas behind a waiting keyframe are
    // dropped (and deltas refused until the next keyframe, which the drop asks for); the
    // keyframe still goes when there is room
    let mut rig = WindowRig::new();
    rig.send(frame(true, 1, 10)).await;
    rig.send(frame(false, 2, 10)).await;
    rig.send(frame(false, 3, 10)).await;
    rig.send(frame(true, 4, 10)).await;
    rig.send(frame(false, 5, 255)).await;
    assert!(rig.asked.lock().unwrap().is_empty());
    rig.send(frame(false, 6, 255)).await;
    assert_eq!(*rig.asked.lock().unwrap(), [7]);
    rig.delivered(3).await;
    rig.send(frame(false, 7, 1)).await;
    assert_eq!(rig.written(), [1, 2, 3, 4]);
    rig.delivered(4).await;
    rig.send(frame(true, 8, 1)).await;
    assert_eq!(rig.written(), [8]);
}

#[tokio::test(start_paused = true)]
async fn a_wait_its_path_drains_soon_is_no_drop() {
    // A delta that waited 300 ms behind frames whose acks are slow (a lossy link's
    // retransmissions), while the path delivered more lately than waits: it goes once there
    // is room, it is not dropped
    let mut rig = WindowRig::new();
    rig.send(frame(true, 1, 10)).await;
    rig.delivered(1).await;
    rig.send(frame(false, 2, 10)).await;
    rig.send(frame(false, 3, 10)).await;
    rig.send(frame(false, 4, 10)).await;
    rig.send(frame(false, 5, 1)).await;
    // 300 ms on: the keyframe's 390 bytes came lately, 39 wait
    tokio::time::advance(Duration::from_millis(300)).await;
    WindowRig::settle().await;
    assert_eq!(rig.written(), [1, 2, 3, 4]);
    assert!(
        rig.asked.lock().unwrap().is_empty(),
        "dropped what the path drains"
    );
    rig.delivered(2).await;
    assert_eq!(rig.written(), [5]);
}

#[tokio::test(start_paused = true)]
async fn each_frame_is_reported_as_its_stream_completes() {
    // A frame waiting for a retransmission does not hold the reports of the frames written
    // after it, whose streams are acked
    let link = Arc::new(ViewerLink::default());
    link.track_deliveries();
    let t0 = tokio::time::Instant::now();
    link.admitted(1, 100, false, t0);
    link.admitted(2, 200, false, t0);
    let (done_tx, done_rx) = mpsc::channel::<super::pumps::Written>(8);
    let (first_tx, first_rx) = oneshot::channel::<()>();
    done_tx
        .send((
            1.into(),
            Some(Box::pin(async move { first_rx.await.is_ok() })),
        ))
        .await
        .unwrap();
    done_tx
        .send((2.into(), Some(Box::pin(async { true }))))
        .await
        .unwrap();
    let watched = link.clone();
    let reports =
        tokio::spawn(async move { super::pumps::report_deliveries(done_rx, &watched).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        link.in_flight_bytes(),
        100,
        "frame 2's report waited for frame 1's"
    );
    first_tx.send(()).unwrap();
    drop(done_tx);
    reports.await.unwrap();
    assert_eq!(link.in_flight_bytes(), 0);
}

#[tokio::test]
async fn a_viewers_frames_are_in_flight_until_their_streams_are_acked() {
    // The writer reports each frame once the peer acked all of its stream, which is what
    // the link judges a viewer behind by. Here the relay's own endpoint is the peer.
    let (web, state, _) = test_server();
    let addr = web.local_addr().unwrap();
    tokio::spawn(web.run(
        state,
        Arc::new(ConnLimits::from_config(&ServerConfig::default())),
    ));
    let (_endpoint, connection) = connect(addr, NATIVE_SNI, Arc::default()).await;
    let link = Arc::new(ViewerLink::default());
    // As the writer does when it starts, which may be after the first frames are admitted
    link.track_deliveries();
    // A queued path, so that `behind` says whether anything is in flight
    let start = tokio::time::Instant::now();
    link.saw_rtt(Duration::from_millis(1), start);
    link.saw_rtt(Duration::from_secs(1), start);
    let (video_tx, video_rx) = mpsc::channel(64);
    tokio::spawn(pump_video_streams(
        connection.clone(),
        video_rx,
        Some(link.clone()),
    ));
    for id in 1..=3 {
        link.admitted(of_7(id), 1000, id == 1, start);
        for packet in frame(id == 1, id, 2) {
            video_tx.send(packet).await.unwrap();
        }
    }
    let later = || tokio::time::Instant::now() + Duration::from_secs(3600);
    assert!(link.behind(later()), "frames written were not in flight");
    tokio::time::timeout(HANG, async {
        while link.behind(later()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the frames' streams were never reported acked");
}

#[test]
fn a_routing_post_is_bounded_by_the_roster() {
    // `resolve` intersects every listener with every speaker, so a body the
    // 512 KiB limit allows — about fifteen thousand players — is a quarter
    // of a second of a runtime worker and a gigabyte of sets, per POST.
    assert!(routes_within_bounds(64, 64).is_ok());
    assert!(routes_within_bounds(0, 64).is_ok());
    assert!(
        routes_within_bounds(65, 64).is_err(),
        "an oversized table was accepted"
    );
    // A server with no configured limit still bounds the endpoint
    assert!(routes_within_bounds(2, 0).is_err());
}

#[test]
fn buses_resolve_to_who_hears_whom_and_nothing_else() {
    // Two players share a bus, a third shares none: the whole enforcement
    // model, and the reason the relay never learns what a bus is.
    let body: RoutesBody = serde_json::from_str(
        r#"{"channel":"Ingame","epoch":1,"boot":"a","players":[
                 {"user":1,"pub":["w:7f"],"sub":["w:7f","r:police"]},
                 {"user":2,"pub":["r:police"],"sub":["w:7f"]},
                 {"user":3,"pub":["w:aa"],"sub":["w:aa"]}]}"#,
    )
    .unwrap();
    let routes = resolve(body);
    assert_eq!(routes.hear[&1], [2].into_iter().collect());
    assert_eq!(routes.hear[&2], [1].into_iter().collect());
    assert!(
        routes.hear[&3].is_empty(),
        "a player heard somebody off their buses"
    );
    // Nobody hears themselves through this table; that is the mixer's job
    assert!(!routes.hear[&1].contains(&1));

    // A field this endpoint does not know is refused rather than ignored:
    // that is what keeps a coordinate from arriving by accident.
    assert!(serde_json::from_str::<RoutesBody>(
        r#"{"channel":"I","epoch":1,"players":[{"user":1,"pos":[1,2,3]}]}"#
    )
    .is_err());
}

#[tokio::test]
async fn sni_selects_the_certificate() {
    let (web, state, native_hash) = test_server();
    let addr = web.local_addr().unwrap();
    let browser_hash: [u8; 32] = *web.info().cert_hash.read().unwrap().as_ref();
    tokio::spawn(web.run(
        state,
        Arc::new(ConnLimits::from_config(&ServerConfig::default())),
    ));

    let seen = Arc::new(Mutex::new(None));
    let (_endpoint, connection) = connect(addr, NATIVE_SNI, seen.clone()).await;
    assert_eq!(seen.lock().unwrap().unwrap(), native_hash);
    connection.close(VarInt::from_u32(0), b"");

    let seen = Arc::new(Mutex::new(None));
    let (_endpoint, connection) = connect(addr, "localhost", seen.clone()).await;
    assert_eq!(seen.lock().unwrap().unwrap(), browser_hash);
    assert_ne!(browser_hash, native_hash);
    connection.close(VarInt::from_u32(0), b"");
}

/// A bare QUIC client's connection to the relay: HTTP/3 by name, but only what the test
/// writes. The endpoint has to live as long as the connection.
async fn bare_client(
    addr: SocketAddr,
    transport: wtransport::quinn::TransportConfig,
) -> (wtransport::quinn::Endpoint, wtransport::quinn::Connection) {
    use wtransport::quinn;

    let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(Capture(Arc::default())))
    .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let mut config = quinn::ClientConfig::new(Arc::new(
        quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap(),
    ));
    config.transport_config(Arc::new(transport));
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(config);
    let connection = tokio::time::timeout(HANG, endpoint.connect(addr, "localhost").unwrap())
        .await
        .expect("handshake")
        .unwrap();
    (endpoint, connection)
}

/// A session request whose answer cannot be sent gives its
/// pre-authentication slot back at the setup deadline, and the connection
/// goes with it (S-003). The client is a bare QUIC one that grants the
/// relay just enough connection credit for its SETTINGS, so the answer to
/// the CONNECT never fits.
#[tokio::test]
async fn a_session_whose_answer_never_gets_through_gives_its_slot_back() {
    use std::sync::atomic::Ordering;
    use wtransport::proto::session::SessionRequest as Connect;
    use wtransport::proto::settings::Settings;
    use wtransport::proto::stream_header::StreamHeader;
    use wtransport::quinn;

    let (mut web, state, _) = test_server();
    web.setup_time = Duration::from_secs(4);
    let addr = web.local_addr().unwrap();
    let limits = Arc::new(ConnLimits::from_config(&ServerConfig::default()));
    tokio::spawn(web.run(state, limits.clone()));

    // What the relay writes first: its control stream with the SETTINGS
    // of wtransport's `LocalSettingsStream`
    let relay_first = StreamHeader::new_control().write_size()
        + Settings::builder()
            .qpack_max_table_capacity(VarInt::from_u32(0))
            .qpack_blocked_streams(VarInt::from_u32(0))
            .enable_connect_protocol()
            .enable_webtransport()
            .enable_h3_datagrams()
            .webtransport_max_sessions(VarInt::from_u32(1))
            .build()
            .generate_frame()
            .write_size();

    let mut transport = quinn::TransportConfig::default();
    transport
        .receive_window(quinn::VarInt::from_u32(relay_first as u32))
        .keep_alive_interval(Some(Duration::from_millis(300)));
    let (_endpoint, connection) = bare_client(addr, transport).await;

    let mut control = Vec::new();
    StreamHeader::new_control().write(&mut control).unwrap();
    Settings::builder()
        .enable_connect_protocol()
        .enable_webtransport()
        .enable_h3_datagrams()
        .build()
        .generate_frame()
        .write(&mut control)
        .unwrap();
    let mut uni = connection.open_uni().await.unwrap();
    uni.write_all(&control).await.unwrap();
    let mut connect = Vec::new();
    Connect::new(format!("https://localhost:{}/voipc", addr.port()))
        .unwrap()
        .headers()
        .generate_frame()
        .write(&mut connect)
        .unwrap();
    let (mut send, _recv) = connection.open_bi().await.unwrap();
    send.write_all(&connect).await.unwrap();

    // The request is in and waiting on its answer, holding the slot
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 1);
    assert!(connection.close_reason().is_none());

    let released = tokio::time::timeout(HANG, async {
        while limits.pre_total.load(Ordering::Relaxed) != 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(released.is_ok(), "the slot is still held");
    tokio::time::timeout(HANG, connection.closed())
        .await
        .expect("the relay closes the connection");
}

/// A client that never signs in and sends only the first half of a stream's type is gone at
/// the setup deadline, its connection with its slot. wtransport 0.7.2 reads a stream's first
/// bytes in a task nobody owned: that one outlived the driver, its stream kept the QUIC
/// connection open for as long as the client answered pings, and no limit counted it
/// (upstream issue #330). The fork ends those tasks with the driver.
#[tokio::test]
async fn half_a_stream_type_does_not_outlive_the_setup_deadline() {
    use std::sync::atomic::Ordering;
    use wtransport::proto::settings::Settings;
    use wtransport::proto::stream_header::StreamHeader;
    use wtransport::quinn;

    let (mut web, state, _) = test_server();
    web.setup_time = Duration::from_secs(2);
    let addr = web.local_addr().unwrap();
    let limits = Arc::new(ConnLimits::from_config(&ServerConfig::default()));
    tokio::spawn(web.run(state, limits.clone()));

    let mut control = Vec::new();
    StreamHeader::new_control().write(&mut control).unwrap();
    Settings::builder()
        .enable_connect_protocol()
        .enable_webtransport()
        .enable_h3_datagrams()
        .build()
        .generate_frame()
        .write(&mut control)
        .unwrap();

    let half_open = |two_way: bool| {
        let control = control.clone();
        async move {
            let mut transport = quinn::TransportConfig::default();
            transport.keep_alive_interval(Some(Duration::from_millis(300)));
            let (endpoint, connection) = bare_client(addr, transport).await;
            // 0x40 starts a number of two bytes; the second never comes
            let mut half = if two_way {
                connection.open_bi().await.unwrap().0
            } else {
                connection.open_uni().await.unwrap()
            };
            half.write_all(&[0x40]).await.unwrap();
            let mut uni = connection.open_uni().await.unwrap();
            uni.write_all(&control).await.unwrap();
            (endpoint, connection, half, uni)
        }
    };
    let (two_way, one_way) = tokio::join!(half_open(true), half_open(false));

    // Both are in setup, each holding a slot
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 2);
    assert!(two_way.1.close_reason().is_none() && one_way.1.close_reason().is_none());

    let closed = |connection: quinn::Connection| async move {
        tokio::time::timeout(HANG, connection.closed())
            .await
            .is_ok()
    };
    let (two_way, one_way) = tokio::join!(closed(two_way.1.clone()), closed(one_way.1.clone()));
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 0);
    assert!(
        two_way && one_way,
        "still open after the deadline: two-way {}, one-way {}",
        !two_way,
        !one_way
    );
}

/// A client's SETTINGS that arrive in two parts, with its session request in between,
/// still open the session. wtransport 0.7.2 reads the control stream inside a select!
/// that drops the read at every other event, so the half it had read was lost and the
/// rest parsed as garbage: the relay closed with H3_FRAME_UNEXPECTED or EXCESSIVE_LOAD
/// (about 2 connects in 1000 on a busy relay, since its own client writes a frame in
/// three writes). The workspace patches wtransport for it (`[patch.crates-io]`); once a
/// wtransport release passes this test without the patch, the patch goes.
#[tokio::test]
async fn settings_split_by_the_session_request_still_open_the_session() {
    use wtransport::proto::bytes::BufferReader;
    use wtransport::proto::frame::{Frame, FrameKind};
    use wtransport::proto::headers::Headers;
    use wtransport::proto::session::SessionRequest as Connect;
    use wtransport::proto::settings::Settings;
    use wtransport::proto::stream_header::StreamHeader;
    use wtransport::quinn;

    let (mut web, state, _) = test_server();
    web.setup_time = Duration::from_secs(4);
    let addr = web.local_addr().unwrap();
    let limits = Arc::new(ConnLimits::from_config(&ServerConfig::default()));
    tokio::spawn(web.run(state, limits));

    let (_endpoint, connection) = bare_client(addr, quinn::TransportConfig::default()).await;

    let mut control = Vec::new();
    StreamHeader::new_control().write(&mut control).unwrap();
    let head = control.len() + 2; // the stream's type, then the frame's kind and length
    Settings::builder()
        .enable_connect_protocol()
        .enable_webtransport()
        .enable_h3_datagrams()
        .build()
        .generate_frame()
        .write(&mut control)
        .unwrap();
    assert!(control.len() > head, "a payload to hold back");
    let mut uni = connection.open_uni().await.unwrap();
    uni.write_all(&control[..head]).await.unwrap();
    // The relay has read the frame's kind and length and waits for the rest
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut connect = Vec::new();
    Connect::new(format!("https://localhost:{}/voipc", addr.port()))
        .unwrap()
        .headers()
        .generate_frame()
        .write(&mut connect)
        .unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    send.write_all(&connect).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    uni.write_all(&control[head..]).await.unwrap();

    // The answer to the request: a HEADERS frame saying 200
    let got = tokio::time::timeout(Duration::from_secs(3), async {
        let mut got = Vec::new();
        while !matches!(Frame::read(&mut BufferReader::new(&got)), Ok(Some(_))) {
            let chunk = recv.read_chunk(1024, true).await.unwrap();
            got.extend_from_slice(&chunk.expect("the relay ended the stream").bytes);
        }
        got
    })
    .await
    .expect("no answer to the session request: the relay lost part of the SETTINGS");
    let answer = Frame::read(&mut BufferReader::new(&got)).unwrap().unwrap();
    assert!(matches!(answer.kind(), FrameKind::Headers));
    assert_eq!(
        Headers::with_frame(&answer).unwrap().get(":status"),
        Some("200")
    );
}

/// Linux doubles what it reports and caps it at twice `rmem_max`, which is 212,992 on a
/// stock system: any socket that asked gets more than one that did not.
#[cfg(target_os = "linux")]
#[test]
fn the_udp_socket_asks_for_more_room_than_the_default() {
    let asked = udp_socket("127.0.0.1:0".parse().unwrap()).unwrap();
    let default = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let room = |s: &std::net::UdpSocket| socket2::SockRef::from(s).recv_buffer_size().unwrap();
    assert!(
        room(&asked) > room(&default),
        "{} {}",
        room(&asked),
        room(&default)
    );
}

/// What a session ends with waits for its reader. Closing as soon as the peer's QUIC had
/// acked it threw it away unread, and a busy page showed "Connection lost" instead.
#[tokio::test]
async fn a_sessions_last_word_waits_for_a_slow_reader() {
    let (web, state, _) = test_server();
    let addr = web.local_addr().unwrap();
    tokio::spawn(web.run(
        state.clone(),
        Arc::new(ConnLimits::from_config(&ServerConfig::default())),
    ));
    let (_endpoint, connection) = connect(addr, NATIVE_SNI, Arc::default()).await;
    let (mut send, mut recv) = connection.open_bi().await.unwrap().await.unwrap();
    let auth = ClientMessage::Authenticate {
        username: "native".into(),
        protocol_version: PROTOCOL_VERSION + 1,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    send.write_all(&encode_client_msg(&auth).unwrap())
        .await
        .unwrap();

    // Well past the relay's refusal and the ack for it, and nobody has read anything
    tokio::time::sleep(Duration::from_secs(2)).await;
    let closed = tokio::time::timeout(Duration::from_millis(100), connection.closed()).await;
    assert!(closed.is_err(), "the relay did not wait: {closed:?}");
    let mut buf = BytesMut::new();
    let last = loop {
        if let Some(payload) = try_decode_frame(&mut buf).unwrap() {
            break decode_server_msg(&payload).unwrap();
        }
        assert!(recv.read_buf(&mut buf).await.unwrap() > 0, "nothing came");
    };
    assert!(matches!(last, ServerMessage::Refused { .. }), "{last:?}");

    // Someone who never hangs up does not hold it for long
    tokio::time::timeout(LINGER + HANG, connection.closed())
        .await
        .expect("the relay closes in the end");
}

#[tokio::test]
async fn native_session_authenticates_and_relays_media() {
    let (web, state, _) = test_server();
    let addr = web.local_addr().unwrap();
    tokio::spawn(web.run(
        state.clone(),
        Arc::new(ConnLimits::from_config(&ServerConfig::default())),
    ));
    let (_endpoint, connection) = connect(addr, NATIVE_SNI, Arc::default()).await;

    // Control: Authenticate → Authenticated
    let (mut send, mut recv) = connection.open_bi().await.unwrap().await.unwrap();
    let auth = ClientMessage::Authenticate {
        username: "native".into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    send.write_all(&encode_client_msg(&auth).unwrap())
        .await
        .unwrap();
    let mut buf = BytesMut::new();
    let session_id = tokio::time::timeout(HANG, async {
        loop {
            if let Some(payload) = try_decode_frame(&mut buf).unwrap() {
                match decode_server_msg(&payload).unwrap() {
                    ServerMessage::Authenticated { session_id, .. } => return session_id,
                    other => panic!("unexpected reply: {other:?}"),
                }
            }
            assert!(
                recv.read_buf(&mut buf).await.unwrap() > 0,
                "control stream closed"
            );
        }
    })
    .await
    .expect("Authenticated");
    assert_eq!(state.sessions.len(), 1);
    // The session holds its transport's video link (1.16): what it asks itself and what
    // its pumps ask for it go through one gap
    tokio::time::timeout(HANG, async {
        while state.sessions.get(&session_id).unwrap().video_link.viewer() != Some(session_id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the session never took its transport's link");

    // Media: a ping datagram comes back as a pong
    connection
        .send_datagram(VoicePacket::ping(session_id, 77).to_bytes())
        .unwrap();
    let pong = tokio::time::timeout(HANG, connection.receive_datagram())
        .await
        .expect("pong")
        .unwrap();
    let pong = VoicePacket::from_bytes(&pong).unwrap();
    assert_eq!(pong.packet_type, VoicePacketType::Pong);
    assert_eq!(pong.sequence, 77);

    // A foreign session id in the header is dropped, not answered
    connection
        .send_datagram(VoicePacket::ping(session_id + 1, 78).to_bytes())
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), connection.receive_datagram())
            .await
            .is_err()
    );

    // Video: a two-fragment frame on its own stream is accepted (no
    // viewers, so it goes nowhere) and the session stays healthy
    let mut frame = connection.open_uni().await.unwrap().await.unwrap();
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
        frame
            .write_all(&(packet.len() as u16).to_be_bytes())
            .await
            .unwrap();
        frame.write_all(&packet).await.unwrap();
    }
    frame.shutdown().await.unwrap();
    connection
        .send_datagram(VoicePacket::ping(session_id, 79).to_bytes())
        .unwrap();
    let pong = tokio::time::timeout(HANG, connection.receive_datagram())
        .await
        .expect("pong after video")
        .unwrap();
    assert_eq!(VoicePacket::from_bytes(&pong).unwrap().sequence, 79);

    // Closing the connection cleans the session up
    connection.close(VarInt::from_u32(0), b"");
    tokio::time::timeout(HANG, async {
        while !state.sessions.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("session removed");
}

/// The ban list is asked at accept, on the way through `serve`: nothing
/// else would notice the filter going missing, since the ban tests ask
/// `refused_at_accept` themselves.
#[tokio::test]
async fn a_banned_address_is_refused_at_accept_through_serve() {
    let (web, state, _) = test_server();
    let addr = web.local_addr().unwrap();
    let limits = Arc::new(ConnLimits::from_config(&ServerConfig::default()));
    tokio::spawn(web.run(state.clone(), limits.clone()));
    let ip: IpAddr = "127.0.0.1".parse().unwrap();
    let key = crate::bans::Key::Addr(crate::bans::addr_key(&state, ip));
    state.bans.insert(
        key,
        crate::bans::Ban {
            id: 1,
            label: "native".into(),
            reason: "test".into(),
            by: "server shell".into(),
            created_at: crate::bans::now_secs(),
            expires_at: None,
            addr: None,
            alias: None,
        },
    );

    let (_endpoint, refused) = connect_to(addr, NATIVE_SNI, SESSION_PATH, Arc::default()).await;
    assert!(refused.is_err(), "a banned address got a session");
    let counts = limits.take_counts();
    assert!(counts.get(&("refused", "banned")) >= Some(&1), "{counts:?}");
    assert!(
        !counts.contains_key(&("setup failed", "QUIC handshake failed")),
        "it got as far as a handshake: {counts:?}"
    );
    assert!(state.sessions.is_empty());

    // The same connect without the ban goes through
    state.bans.remove(&key);
    let (_endpoint, connection) = connect(addr, NATIVE_SNI, Arc::default()).await;
    connection.close(VarInt::from_u32(0), b"");
}

/// An edge tells its core the hashes viewers may pin: the new certificate's
/// first, then the one it replaced, never an older one.
#[tokio::test]
async fn a_rotation_names_the_new_certificate_then_the_one_before() {
    let (web, state, _) = test_server();
    let addr = web.local_addr().unwrap();
    let mut hashes = web.cert_hashes();
    let served =
        |web: &WebTransport| -> [u8; 32] { *web.info().cert_hash.read().unwrap().as_ref() };
    let first = hashes.borrow_and_update().clone();
    assert_eq!(first, [served(&web)]);

    web.rotate_certificate();
    assert!(hashes.has_changed().unwrap(), "the rotation told nobody");
    let second = hashes.borrow_and_update().clone();
    assert_eq!(second.len(), 2, "{second:?}");
    assert_ne!(second[0], first[0]);
    assert_eq!(second, [served(&web), first[0]]);

    web.rotate_certificate();
    let third = hashes.borrow_and_update().clone();
    assert_eq!(third, [served(&web), second[0]]);

    // And a browser is given the newest
    tokio::spawn(web.run(
        state,
        Arc::new(ConnLimits::from_config(&ServerConfig::default())),
    ));
    let seen = Arc::new(Mutex::new(None));
    let (_endpoint, connection) = connect(addr, "localhost", seen.clone()).await;
    assert_eq!(seen.lock().unwrap().unwrap(), third[0]);
    connection.close(VarInt::from_u32(0), b"");
}

#[tokio::test]
async fn an_edge_link_is_not_found_while_the_relay_has_no_edges() {
    let (web, state, _) = test_server();
    assert!(!crate::pool::serves_edges(&state));
    let addr = web.local_addr().unwrap();
    let limits = Arc::new(ConnLimits::from_config(&ServerConfig::default()));
    tokio::spawn(web.run(state, limits.clone()));
    let (_endpoint, link) = connect_to(addr, NATIVE_SNI, POOL_PATH, Arc::default()).await;
    assert!(
        matches!(
            link,
            Err(wtransport::error::ConnectingError::SessionRejected)
        ),
        "{:?}",
        link.map(|_| ())
    );
    // Counted once the 404 is out, which the client may see first
    let counted = tokio::time::timeout(HANG, async {
        loop {
            let counts = limits.take_counts();
            if !counts.is_empty() {
                return counts;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("nothing was counted");
    assert_eq!(
        counted.into_iter().collect::<Vec<_>>(),
        [(("setup failed", "unknown path"), 1)]
    );
}

/// Signs `username` in over `connection`; its control stream, which must stay open.
async fn signed_in(connection: &Connection, username: &str) -> (SendStream, RecvStream) {
    let (mut send, mut recv) = connection.open_bi().await.unwrap().await.unwrap();
    let auth = ClientMessage::Authenticate {
        username: username.into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    send.write_all(&encode_client_msg(&auth).unwrap())
        .await
        .unwrap();
    let Ok(answer) = read_frame(&mut recv, &mut BytesMut::new(), 1 << 16).await else {
        panic!("{username} got no answer");
    };
    let answer = decode_server_msg(&answer).unwrap();
    assert!(
        matches!(answer, ServerMessage::Authenticated { .. }),
        "{answer:?}"
    );
    (send, recv)
}

/// How much `connection` can send on a stream the relay never reads: what the relay holds.
async fn parked(connection: &Connection) -> usize {
    let (mut send, _recv) = connection.open_bi().await.unwrap().await.unwrap();
    let mut total = 0;
    let quiet = Duration::from_secs(2);
    while let Ok(Ok(n)) = tokio::time::timeout(quiet, send.write(&[0; 16 * 1024])).await {
        total += n;
    }
    total
}

/// What a peer can make the relay hold is small until it signed in: 1024 strangers fit in the
/// pre pool, and with a sharer's window each could park 2 MiB.
#[tokio::test]
async fn a_stranger_can_park_little_and_a_signed_in_peer_a_sharers_window() {
    let (web, state, _) = test_server();
    let addr = web.local_addr().unwrap();
    tokio::spawn(web.run(state.clone(), state.limits.clone()));
    let (_one, stranger) = connect(addr, NATIVE_SNI, Arc::default()).await;
    let (_two, sharer) = connect(addr, NATIVE_SNI, Arc::default()).await;
    let _control = signed_in(&sharer, "sharer").await;
    let (little, much) = tokio::join!(parked(&stranger), parked(&sharer));
    assert!(little <= 256 * 1024, "a stranger parked {little} bytes");
    assert!(much > 1024 * 1024, "a signed-in peer got only {much}");
}

/// What an edge's viewer endpoint is made of: no operator certificate, no
/// ban list, and a route of its own that is handed the session and its
/// pre-authentication slot.
#[tokio::test]
async fn a_route_is_handed_its_session_and_its_slot() {
    use std::sync::atomic::Ordering;
    use voipc_protocol::pool::VIEW_PATH;

    let web =
        WebTransport::bind_with("127.0.0.1:0".parse().unwrap(), None, Role::EdgeViewers).unwrap();
    let addr = web.local_addr().unwrap();
    let viewers_pin = web.cert_hashes().borrow()[0];
    let limits = Arc::new(ConnLimits::new(64, 32));
    let (handed_tx, mut handed) = mpsc::channel(1);
    let routes = Routes::new(None).at(VIEW_PATH, move |connection, peer, slot| {
        let handed = handed_tx.clone();
        async move {
            let _ = handed.send((connection, peer, slot)).await;
        }
    });
    tokio::spawn(web.serve(limits.clone(), Arc::new(routes)));

    // Without an operator certificate, the app's name gets the one viewers pin
    let seen = Arc::new(Mutex::new(None));
    let (_endpoint, connection) = connect_to(addr, NATIVE_SNI, VIEW_PATH, seen.clone()).await;
    let connection = connection.unwrap();
    assert_eq!(seen.lock().unwrap().unwrap(), viewers_pin);
    let (_session, peer, slot) = tokio::time::timeout(HANG, handed.recv())
        .await
        .expect("the route was not called")
        .unwrap();
    assert_eq!(peer.ip(), IpAddr::from([127, 0, 0, 1]));
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 1);
    drop(slot);
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 0);
    connection.close(VarInt::from_u32(0), b"");

    // A relay's paths are none of its business
    for path in [SESSION_PATH, POOL_PATH] {
        let (_endpoint, other) = connect_to(addr, "localhost", path, Arc::default()).await;
        assert!(other.is_err(), "{path} was served");
    }
}

fn fragment(key: bool, id: u32, index: u8, count: u8) -> Bytes {
    VideoPacket::encrypted_fragment(key, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
        .to_bytes()
        .into()
}

/// Frame `id` of `fragment`'s share (session 7), as the link knows it.
fn of_7(id: u32) -> crate::video_stream::FrameKey {
    crate::video_stream::FrameKey {
        stream: crate::video_stream::Stream::share(7),
        id,
    }
}

/// A whole frame of `count` fragments.
fn frame(key: bool, id: u32, count: u8) -> Vec<Bytes> {
    (0..count).map(|i| fragment(key, id, i, count)).collect()
}

/// A hook that writes down whom it asks, as an edge's (its frames counted nowhere).
fn asks_into(asked: &Arc<Mutex<Vec<SessionId>>>) -> KeyframeHook {
    let asked = asked.clone();
    KeyframeHook::Edge {
        ask: Arc::new(move |sharer| asked.lock().unwrap().push(sharer)),
        dropped: Arc::new(|_| {}),
    }
}

/// Runs `pump_media_out` over `packets` into a video queue of `room`
/// fragments, through a tunnel lane. What came out: each video fragment's
/// frame id, the datagrams, and whom the hook was asked for.
async fn pumped(
    packets: Vec<Bytes>,
    room: usize,
    start_on_key: bool,
) -> (Vec<u32>, Vec<Bytes>, Vec<SessionId>) {
    pumped_for(packets, room, start_on_key, None).await
}

/// `pumped`, for a viewer's `link` (None: an edge's feed).
async fn pumped_for(
    packets: Vec<Bytes>,
    room: usize,
    start_on_key: bool,
    link: Option<Arc<ViewerLink>>,
) -> (Vec<u32>, Vec<Bytes>, Vec<SessionId>) {
    let (media_tx, media_rx) = mpsc::channel(packets.len());
    let (video_tx, mut video_rx) = mpsc::channel(room);
    let (lane_tx, mut lane_rx) = crate::tunnel::DatagramLane::channel(16);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let hook = asks_into(&asked);
    for packet in packets {
        media_tx.send(packet).await.unwrap();
    }
    drop(media_tx);
    pump_media_out(
        DatagramSink::Tunnel(lane_tx),
        media_rx,
        video_tx,
        None,
        hook,
        start_on_key,
        link,
    )
    .await;
    let mut frames = Vec::new();
    while let Ok(packet) = video_rx.try_recv() {
        frames.push(u32::from_be_bytes(packet[5..9].try_into().unwrap()));
    }
    let mut datagrams = Vec::new();
    while let Ok((_, packet)) = lane_rx.try_recv() {
        datagrams.push(packet);
    }
    let asked = asked.lock().unwrap().clone();
    (frames, datagrams, asked)
}

#[tokio::test]
async fn a_pump_that_starts_on_a_key_lets_no_delta_through_before_one() {
    let audio = Bytes::from_static(&[0x15, 0, 0, 0, 7, 1, 2, 3]);
    let packets: Vec<Bytes> = [
        frame(false, 1, 2),
        vec![audio.clone()],
        frame(true, 2, 2),
        frame(false, 3, 1),
    ]
    .concat();

    let (frames, datagrams, asked) = pumped(packets.clone(), 1024, true).await;
    assert_eq!(frames, [2, 2, 3]);
    assert_eq!(datagrams, [audio], "screen audio waits for nothing");
    assert!(
        asked.is_empty(),
        "the wait at the start asked for a keyframe"
    );

    // The relay's own viewers start where they join, as before
    let (frames, _, asked) = pumped(packets, 1024, false).await;
    assert_eq!(frames, [1, 1, 2, 2, 3]);
    assert!(asked.is_empty());
}

#[tokio::test]
async fn a_drop_asks_the_hook_for_one_keyframe() {
    // Room for one delta and what a keyframe needs: the second delta does
    // not fit, nor does anything after it until the keyframe
    let room = 3 + MAX_FRAGMENTS_PER_FRAME;
    let packets = [
        frame(false, 1, 3),
        frame(false, 2, 3),
        frame(false, 3, 3),
        frame(true, 4, 3),
    ]
    .concat();
    let (frames, _, asked) = pumped(packets, room, false).await;
    assert_eq!(frames, [1, 1, 1, 4, 4, 4]);
    assert_eq!(
        asked,
        [7],
        "one ask for the sharer, at the start of the drop"
    );
}

#[tokio::test]
async fn a_frame_is_read_whole_and_no_further() {
    use voipc_protocol::pool::{
        decode_viewer_msg, encode_edge_view_msg, encode_viewer_msg, EdgeViewMsg, ViewerMsg,
    };
    let hello = ViewerMsg::Hello {
        ticket: vec![5; 70],
    };
    let (mut near, mut far) = tokio::io::duplex(4096);
    far.write_all(
        &[
            encode_viewer_msg(&hello).unwrap(),
            encode_edge_view_msg(&EdgeViewMsg::Ready).unwrap(),
        ]
        .concat(),
    )
    .await
    .unwrap();
    let mut buf = BytesMut::new();
    let first = read_frame(&mut near, &mut buf, 512).await.ok().unwrap();
    assert_eq!(decode_viewer_msg(&first).unwrap(), hello);
    assert!(buf.is_empty(), "read past the frame's end: {buf:?}");
    assert_eq!(
        read_frame(&mut near, &mut buf, 512).await.ok(),
        Some(vec![0])
    );

    // An empty frame is a frame; the end of the stream is no frame
    far.write_all(&[0, 0, 0, 0]).await.unwrap();
    assert_eq!(
        read_frame(&mut near, &mut buf, 512).await.ok(),
        Some(vec![])
    );
    drop(far);
    assert!(matches!(
        read_frame(&mut near, &mut buf, 512).await,
        Err(NoFrame::Closed)
    ));
}

#[tokio::test]
async fn a_frame_longer_than_its_bound_is_refused_unread() {
    let (mut near, mut far) = tokio::io::duplex(4096);
    // Its length alone: refused without waiting for the rest
    far.write_all(&513u32.to_be_bytes()).await.unwrap();
    let mut buf = BytesMut::new();
    let read = tokio::time::timeout(HANG, read_frame(&mut near, &mut buf, 512)).await;
    assert!(matches!(read, Ok(Err(NoFrame::Malformed))));
}

#[tokio::test]
async fn a_frame_read_cut_off_halfway_goes_on_where_it_stopped() {
    let (mut near, mut far) = tokio::io::duplex(4096);
    let whole = [&10u32.to_be_bytes()[..], b"0123456789"].concat();
    let mut buf = BytesMut::new();
    far.write_all(&whole[..2]).await.unwrap();
    let cut = tokio::time::timeout(
        Duration::from_millis(50),
        read_frame(&mut near, &mut buf, 64),
    )
    .await;
    assert!(cut.is_err(), "a frame came from half a length");
    far.write_all(&whole[2..9]).await.unwrap();
    let cut = tokio::time::timeout(
        Duration::from_millis(50),
        read_frame(&mut near, &mut buf, 64),
    )
    .await;
    assert!(cut.is_err(), "a frame came from half its bytes");
    far.write_all(&whole[9..]).await.unwrap();
    assert_eq!(
        read_frame(&mut near, &mut buf, 64).await.ok(),
        Some(b"0123456789".to_vec())
    );
}

// ── Files on h2 ──────────────────────────────────────────────────────

use crate::files::test_support::{blob, path_of, read_ticket, state_with_files, upload_ticket};

fn request(
    method: Method,
    uri: &str,
    headers: &[(&str, String)],
    body: Bytes,
) -> Request<Full<Bytes>> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value);
    }
    builder.body(Full::new(body)).unwrap()
}

/// A page from another relay may use the cache: the preflight for a
/// ticketed `PUT` is answered, and no answer ever allows credentials.
#[tokio::test]
async fn files_answer_a_cors_preflight_and_never_allow_credentials() {
    let (state, _dir) = state_with_files(|_| {});
    let (_, hash) = blob(10, 1);
    let ip: IpAddr = "127.0.0.1".parse().unwrap();
    let resp = files(
        request(Method::OPTIONS, &path_of(&hash), &[], Bytes::new()),
        &state,
        ip,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let h = resp.headers();
    assert_eq!(h["access-control-allow-origin"], "*");
    assert!(h["access-control-allow-methods"]
        .to_str()
        .unwrap()
        .contains("PUT"));
    assert!(h["access-control-allow-headers"]
        .to_str()
        .unwrap()
        .contains("authorization"));
    assert!(h.get("access-control-allow-credentials").is_none());
}

#[tokio::test]
async fn files_go_up_and_down_over_h2() {
    let (state, _dir) = state_with_files(|_| {});
    let ip: IpAddr = "127.0.0.1".parse().unwrap();
    let (bytes, hash) = blob(5000, 2);
    let up = upload_ticket(&state, hash, 5000);
    let auth = |t: &str| ("authorization", format!("Bearer {t}"));
    let put = request(
        Method::PUT,
        &format!("{}?offset=0", path_of(&hash)),
        &[auth(&up)],
        Bytes::from(bytes.clone()),
    );
    assert_eq!(files(put, &state, ip).await.status(), StatusCode::CREATED);

    let down = read_ticket(&state, hash);
    let get = request(
        Method::GET,
        &path_of(&hash),
        &[auth(&down), ("range", "bytes=100-".into())],
        Bytes::new(),
    );
    let resp = files(get, &state, ip).await;
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(resp.headers()["content-range"], "bytes 100-4999/5000");
    assert_eq!(
        resp.headers()["access-control-expose-headers"],
        "content-range, upload-offset"
    );
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], &bytes[100..]);

    // A body longer than its upload has left is refused, with the CORS
    // headers a page from another relay needs to read why; one whose
    // ticket is no upload's is refused before its body is read
    let (_, small) = blob(10, 3);
    let up = upload_ticket(&state, small, 10);
    let big = request(
        Method::PUT,
        &format!("{}?offset=0", path_of(&small)),
        &[auth(&up)],
        Bytes::from(vec![0u8; 11]),
    );
    let resp = files(big, &state, ip).await;
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(resp.headers()["access-control-allow-origin"], "*");
    let spent = request(
        Method::PUT,
        &format!("{}?offset=0", path_of(&hash)),
        &[auth(&down)],
        Bytes::from(vec![0u8; crate::files::MAX_CHUNK + 1]),
    );
    assert_eq!(
        files(spent, &state, ip).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

/// Row 6.2: what a relay viewer's media pump drops is counted for its share by why, where the
/// relay keeps its counts (`ServerState::video_drops`): a delta refused while the viewer is
/// behind, and the deltas after it until the keyframe.
#[tokio::test(start_paused = true)]
async fn a_relay_viewers_drops_are_counted_for_the_share_by_why() {
    use crate::video_drops::Why;
    let state = Arc::new(crate::state::test_support::make_state());
    let link = Arc::new(ViewerLink::default());
    link.track_deliveries();
    let t0 = tokio::time::Instant::now();
    link.saw_rtt(Duration::from_millis(50), t0);
    link.saw_rtt(Duration::from_millis(400), t0);
    let (media_tx, media_rx) = mpsc::channel(64);
    let (video_tx, _video_rx) = mpsc::channel(1024);
    let (lane_tx, _lane_rx) = crate::tunnel::DatagramLane::channel(16);
    let pump = tokio::spawn(pump_media_out(
        DatagramSink::Tunnel(lane_tx),
        media_rx,
        video_tx,
        None,
        KeyframeHook::Core(state.clone()),
        false,
        Some(link.clone()),
    ));
    let send = |packets: Vec<Bytes>| {
        let media_tx = media_tx.clone();
        async move {
            for packet in packets {
                media_tx.send(packet).await.unwrap();
            }
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
    };
    send(frame(true, 1, 2)).await;
    tokio::time::advance(Duration::from_millis(100)).await;
    send(frame(false, 2, 1)).await;
    // Frame 1 waits 301 ms, 251 past the least round trip: behind
    tokio::time::advance(Duration::from_millis(201)).await;
    send(frame(false, 3, 1)).await;
    send(frame(false, 4, 1)).await;
    send(frame(false, 5, 1)).await;
    // The keyframe ends the drop; nothing more is counted
    send(frame(true, 6, 1)).await;
    let minute = state.video_drops.take_minute(|_| true);
    let counts = minute
        .get(&crate::video_stream::Stream::share(7))
        .copied()
        .unwrap_or_default();
    assert_eq!(
        (
            counts.get(Why::Behind),
            counts.get(Why::GiveUp),
            counts.line()
        ),
        (1, 2, "behind 1, give-up 2".to_string())
    );
    drop(media_tx);
    pump.await.unwrap();
}

/// A camera's fragment (protocol 28) from `sender`: the share's header, the camera's types.
fn camera_fragment(key: bool, sender: u32, id: u32, index: u8, count: u8) -> Bytes {
    let mut bytes =
        VideoPacket::encrypted_fragment(key, sender, id, index, count, 0, 1, 0x5EED, vec![0; 16])
            .to_bytes();
    bytes[0] = if key { 0x17 } else { 0x16 };
    bytes.into()
}

/// What a pump for a relay viewer (`link`) made of `packets`: the share's queue and the
/// cameras' queue, each as (sender, frame id) per fragment.
async fn pumped_with_cameras(
    state: &Arc<ServerState>,
    packets: Vec<Bytes>,
    link: Arc<ViewerLink>,
) -> (Vec<(u32, u32)>, Vec<(u32, u32)>) {
    let (media_tx, media_rx) = mpsc::channel(packets.len());
    let (video_tx, mut video_rx) = mpsc::channel(1024);
    let (camera_tx, mut camera_rx) = mpsc::channel(crate::web::CAMERA_QUEUE);
    let (lane_tx, _lane_rx) = crate::tunnel::DatagramLane::channel(16);
    for packet in packets {
        media_tx.send(packet).await.unwrap();
    }
    drop(media_tx);
    pump_media_out(
        DatagramSink::Tunnel(lane_tx),
        media_rx,
        video_tx,
        Some(camera_tx),
        KeyframeHook::Core(state.clone()),
        false,
        Some(link),
    )
    .await;
    let seen = |packet: Bytes| {
        (
            u32::from_be_bytes(packet[1..5].try_into().unwrap()),
            u32::from_be_bytes(packet[5..9].try_into().unwrap()),
        )
    };
    let mut share = Vec::new();
    while let Ok(packet) = video_rx.try_recv() {
        share.push(seen(packet));
    }
    let mut cameras = Vec::new();
    while let Ok(packet) = camera_rx.try_recv() {
        cameras.push(seen(packet));
    }
    (share, cameras)
}

/// 1.17: cameras go to their own queue, never the share's, each camera through its own
/// admission, which starts on its keyframe (the viewer joined it mid-stream) whatever the
/// others do; a camera's frame ids are its own, apart from the share's of the same sender.
#[tokio::test]
async fn cameras_go_to_their_own_queue_each_from_its_own_keyframe() {
    let state = Arc::new(crate::state::test_support::make_state());
    let link = Arc::new(ViewerLink::default());
    let packets = vec![
        camera_fragment(false, 8, 1, 0, 1),
        fragment(true, 1, 0, 2),
        camera_fragment(true, 8, 2, 0, 2),
        camera_fragment(true, 9, 1, 0, 1),
        fragment(true, 1, 1, 2),
        camera_fragment(true, 8, 2, 1, 2),
        camera_fragment(false, 9, 2, 0, 1),
        // The same id as the share's frame, of the same sender (7): its own frame
        camera_fragment(true, 7, 1, 0, 1),
    ];
    let (share, cameras) = pumped_with_cameras(&state, packets, link).await;
    assert_eq!(share, [(7, 1), (7, 1)]);
    assert_eq!(cameras, [(8, 2), (9, 1), (8, 2), (9, 2), (7, 1)]);
    let minute = state.video_drops.take_minute(|_| true);
    assert_eq!(
        minute[&crate::video_stream::Stream::camera(8)].line(),
        "give-up 1",
        "its delta before its first keyframe"
    );
    assert!(!minute.contains_key(&crate::video_stream::Stream::share(7)));
}

/// Several cameras' frames go into the one cameras' queue interleaved: each camera decides
/// against the room the others' frames let in still need, so a keyframe that would not fit
/// beside them is refused whole and counted, and no frame let in loses its tail in a full queue
/// (cam-a review F7).
#[tokio::test]
async fn interleaved_camera_keyframes_never_overfill_the_cameras_queue() {
    let state = Arc::new(crate::state::test_support::make_state());
    let link = Arc::new(ViewerLink::default());
    // Three cameras' keyframes of 200 fragments each, round robin: 600 > the queue's 512
    let count = 200u8;
    assert!(3 * usize::from(count) > crate::web::CAMERA_QUEUE);
    let mut packets = Vec::new();
    for index in 0..count {
        for sender in [8, 9, 10] {
            packets.push(camera_fragment(true, sender, 1, index, count));
        }
    }
    let (_, cameras) = pumped_with_cameras(&state, packets, link).await;
    for sender in [8, 9] {
        let got = cameras.iter().filter(|c| c.0 == sender).count();
        assert_eq!(got, usize::from(count), "camera {sender}'s keyframe whole");
    }
    assert!(
        !cameras.iter().any(|c| c.0 == 10),
        "the third keyframe is refused whole"
    );
    let minute = state.video_drops.take_minute(|_| true);
    assert_eq!(
        minute[&crate::video_stream::Stream::camera(10)].line(),
        "admission 1"
    );
}

/// 1.17: a camera yields first. While the viewer's path is held to its window (it showed a
/// queue), a camera's frame is refused rather than kept waiting, and so are its deltas after
/// it until a keyframe; the share's frames go on by the window as before. The camera's drops
/// count for that camera alone, never in the share's link counts; its frames in flight count
/// in the link's flight (they are on the path).
#[tokio::test(start_paused = true)]
async fn a_camera_yields_while_the_path_is_held_and_its_drops_are_its_own() {
    let state = Arc::new(crate::state::test_support::make_state());
    let link = Arc::new(ViewerLink::default());
    link.track_deliveries();
    let t0 = tokio::time::Instant::now();
    link.saw_rtt(Duration::from_millis(50), t0);
    // A rate sample: 10 kB in 10 ms
    link.admitted(u32::MAX, 10_000, false, t0);
    link.delivered(u32::MAX, t0 + Duration::from_millis(10), true);
    tokio::time::advance(Duration::from_millis(20)).await;

    // The path has room: a camera's keyframe and delta go, and count in the flight
    let (_, cameras) = pumped_with_cameras(
        &state,
        vec![
            camera_fragment(true, 8, 1, 0, 1),
            camera_fragment(false, 8, 2, 0, 1),
        ],
        link.clone(),
    )
    .await;
    assert_eq!(cameras, [(8, 1), (8, 2)]);
    assert!(link.in_flight_bytes() > 0);
    let now = tokio::time::Instant::now();
    link.delivered(
        crate::video_stream::FrameKey {
            stream: crate::video_stream::Stream::camera(8),
            id: 1,
        },
        now,
        true,
    );
    link.delivered(
        crate::video_stream::FrameKey {
            stream: crate::video_stream::Stream::camera(8),
            id: 2,
        },
        now,
        true,
    );
    assert_eq!(
        link.in_flight_bytes(),
        0,
        "the camera's frames, not the share's"
    );

    // The path shows a queue: held to its window
    link.saw_rtt(Duration::from_millis(150), now);
    assert!(link.window(now).is_some());
    let (share, cameras) = pumped_with_cameras(
        &state,
        vec![
            fragment(true, 5, 0, 1),
            camera_fragment(true, 8, 3, 0, 1),
            camera_fragment(false, 8, 4, 0, 1),
        ],
        link.clone(),
    )
    .await;
    assert_eq!(share, [(7, 5)], "the share goes by its window");
    assert!(cameras.is_empty(), "the camera yields: {cameras:?}");
    let now = tokio::time::Instant::now();
    assert!(link.camera_dropped_lately(8, now));
    assert!(
        !link.dropped_lately(now),
        "never in the share's link counts"
    );
    let minute = state.video_drops.take_minute(|_| true);
    assert_eq!(
        minute[&crate::video_stream::Stream::camera(8)].line(),
        "give-up 1, yield 1"
    );
    link.forget_camera(8);
    assert_eq!(link.cameras_kept(), 0);
}

/// A viewer whose path showed a queue lately and whose rate is known: what a share's frames are
/// held to their window by.
fn queued_link(now: tokio::time::Instant) -> Arc<ViewerLink> {
    let link = Arc::new(ViewerLink::default());
    link.track_deliveries();
    link.saw_rtt(Duration::from_millis(30), now);
    link.admitted(u32::MAX, 10_000, false, now);
    link.delivered(u32::MAX, now + Duration::from_millis(10), true);
    link.saw_rtt(Duration::from_millis(90), now);
    assert!(link.window(now).is_some());
    link
}

/// Wi-Fi raises a healthy link's round trip by 60 ms for a moment, many times a minute. With no
/// share for them to give way to, a viewer's cameras go on, and stop only for a deep queue.
/// Beside a share they still yield.
#[tokio::test(start_paused = true)]
async fn with_no_share_a_raised_round_trip_stops_no_camera() {
    let state = Arc::new(crate::state::test_support::make_state());
    let link = queued_link(tokio::time::Instant::now());
    let camera = |id| {
        vec![
            camera_fragment(true, 8, id, 0, 1),
            camera_fragment(false, 8, id + 1, 0, 1),
        ]
    };
    let (_, cameras) = pumped_with_cameras(&state, camera(1), link.clone()).await;
    assert_eq!(cameras, [(8, 1), (8, 2)], "no share: the camera goes on");

    // The round trip 370 ms up: a queue its voice waits in
    tokio::time::advance(Duration::from_millis(300)).await;
    link.saw_rtt(Duration::from_millis(400), tokio::time::Instant::now());
    let (_, cameras) = pumped_with_cameras(&state, camera(3), link.clone()).await;
    assert!(
        cameras.is_empty(),
        "a deep queue stops them, keyframes too: {cameras:?}"
    );

    let link = queued_link(tokio::time::Instant::now());
    let mut packets = vec![fragment(true, 5, 0, 1)];
    packets.extend(camera(1));
    let (_, cameras) = pumped_with_cameras(&state, packets, link).await;
    assert!(cameras.is_empty(), "beside a share it yields: {cameras:?}");
}

/// A share its viewer cannot carry is most of the time in a drop. When it ends in one, the
/// viewer's cameras come back.
#[tokio::test(start_paused = true)]
async fn cameras_come_back_after_a_share_that_ended_in_a_drop() {
    let state = Arc::new(crate::state::test_support::make_state());
    let link = queued_link(tokio::time::Instant::now());
    link.saw_share(tokio::time::Instant::now());
    link.dropped(tokio::time::Instant::now());
    let camera = || vec![camera_fragment(true, 8, 1, 0, 1)];
    let (_, cameras) = pumped_with_cameras(&state, camera(), link.clone()).await;
    assert!(cameras.is_empty(), "beside the share it yields");
    tokio::time::advance(crate::video_link::SHARE_LATELY).await;
    let (_, cameras) = pumped_with_cameras(&state, camera(), link).await;
    assert_eq!(cameras, [(8, 1)], "the share is over");
}

/// A sharer whose camera is on sends both over one link, a frame per stream. A share frame that
/// came whole goes to its viewers at once, though a camera frame's stream opened before it and
/// says nothing yet (its bytes were lost, or wait behind the share's at a congested sender), and
/// though one stopped halfway.
#[tokio::test]
async fn a_camera_frame_that_is_late_holds_no_share_frame_back() {
    use crate::state::test_support::{add_user_with_media, make_state, put_in_channel};
    use voipc_protocol::types::VideoCodec;
    let state = Arc::new(make_state());
    let (alice, _, _) = add_user_with_media(&state, "alice");
    let (bob, _, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice, alice), (bob, bob)]).await;
    state
        .start_screen_share(alice, alice, 5, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state.watch_screen_share(bob, bob, alice, 5).await.unwrap();
    let camera = crate::state::CameraFormat {
        codec: VideoCodec::H264,
        width: 640,
        height: 360,
        same_clock: false,
    };
    state.start_camera(alice, 5, camera).await.unwrap();
    state.watch_cameras(bob, 5, &[alice], 1).await;

    let (web, _, _) = test_server();
    let addr = web.local_addr().unwrap();
    let relay = state.clone();
    let routes = Routes::new(None).at(SESSION_PATH, move |connection, _peer, _slot| {
        let state = relay.clone();
        async move { super::pumps::pump_video_in(&connection, alice, &state).await }
    });
    tokio::spawn(web.serve(Arc::new(ConnLimits::new(64, 32)), Arc::new(routes)));
    let (_endpoint, connection) = connect(addr, NATIVE_SNI, Arc::default()).await;

    let packet = |kind: u8, id: u32| {
        let mut packet =
            VideoPacket::encrypted_fragment(true, alice, id, 0, 1, 0, 1, 0x5EED, vec![7; 100])
                .to_bytes();
        packet[0] = kind;
        packet
    };
    let open = || async { connection.open_uni().await.unwrap().await.unwrap() };
    let record = |packet: &[u8]| [&(packet.len() as u16).to_be_bytes()[..], packet].concat();
    let within = Duration::from_secs(5);
    let share = async |id: u32| {
        let mut stream = open().await;
        stream.write_all(&record(&packet(0x14, id))).await.unwrap();
        stream.shutdown().await.unwrap();
    };

    share(1).await;
    let first = tokio::time::timeout(within, bob_media.recv()).await;
    assert_eq!(first.unwrap().unwrap()[0], 0x14);

    // One camera frame's stream names nothing yet, the next stopped halfway
    let mut unnamed = open().await;
    let mut halfway = open().await;
    let late = record(&packet(0x17, 8));
    halfway.write_all(&late[..60]).await.unwrap();
    // Long enough for the relay to take both streams first
    tokio::time::sleep(Duration::from_millis(100)).await;
    for id in 2..4 {
        share(id).await;
        let came = tokio::time::timeout(within, bob_media.recv())
            .await
            .unwrap_or_else(|_| panic!("share frame {id} waits for a camera's"));
        let came = came.unwrap();
        assert_eq!((came[0], u32::from(came[8])), (0x14, id));
    }

    // The camera's own frames still go in their order
    halfway.write_all(&late[60..]).await.unwrap();
    halfway.shutdown().await.unwrap();
    unnamed.write_all(&record(&packet(0x17, 7))).await.unwrap();
    unnamed.shutdown().await.unwrap();
    let mut cameras = Vec::new();
    while cameras.len() < 2 {
        let came = tokio::time::timeout(within, bob_media.recv()).await;
        let came = came.expect("the camera's frames").unwrap();
        cameras.push((came[0], came[8]));
    }
    assert_eq!(cameras, [(0x17, 7), (0x17, 8)]);
}

/// On the TCP fallback nothing says how the viewer's path is but its camera lane, which its
/// writer empties last: behind a share the path hardly carries it may hold what came in half a
/// second, not seconds of old picture. What it refused counts for the camera, and once the
/// writer gets on, the camera's next keyframe starts it again.
#[tokio::test(start_paused = true)]
async fn cameras_on_the_tcp_fallback_wait_half_a_second_at_most() {
    let state = Arc::new(crate::state::test_support::make_state());
    let link = Arc::new(ViewerLink::default());
    let (media_tx, media_rx) = mpsc::channel(64);
    let (video_tx, _video_rx) = mpsc::channel(1024);
    let (camera_tx, mut camera_rx) = mpsc::channel(crate::web::CAMERA_QUEUE);
    let (lane_tx, _lane_rx) = crate::tunnel::DatagramLane::channel(16);
    let pump = tokio::spawn(pump_media_out(
        DatagramSink::Tunnel(lane_tx),
        media_rx,
        video_tx,
        Some(camera_tx),
        KeyframeHook::Core(state.clone()),
        false,
        Some(link),
    ));
    let taken = |rx: &mut mpsc::Receiver<Bytes>| std::iter::from_fn(|| rx.try_recv().ok()).count();
    // 30 frames a second of one fragment, a keyframe first, and a writer that takes none
    let every = Duration::from_millis(33);
    for id in 0..150 {
        let sent = media_tx.send(camera_fragment(id == 0, 8, id, 0, 1));
        sent.await.unwrap();
        tokio::time::sleep(every).await;
    }
    let held = taken(&mut camera_rx);
    assert!((15..=17).contains(&held), "{held} frames held of 5 s");
    let minute = state.video_drops.take_minute(|_| true);
    assert!(minute.contains_key(&crate::video_stream::Stream::camera(8)));

    // The writer gets on: a keyframe and what follows it go
    for id in 200..260 {
        let sent = media_tx.send(camera_fragment(id == 200, 8, id, 0, 1));
        sent.await.unwrap();
        tokio::time::sleep(every).await;
        assert_eq!(taken(&mut camera_rx), 1, "frame {id}");
    }
    drop(media_tx);
    pump.await.unwrap();
}

/// A round trip that stays raised is no moment of Wi-Fi: the viewer's path is too small for its
/// cameras, and its voice waits in the queue they make. They give way then as beside a share,
/// and for a while at once whenever the queue shows again; later they are tried anew.
#[tokio::test(start_paused = true)]
async fn a_queue_that_lasts_stops_cameras_with_no_share_too() {
    let state = Arc::new(crate::state::test_support::make_state());
    let link = queued_link(tokio::time::Instant::now());
    let camera = |id| vec![camera_fragment(true, 8, id, 0, 1)];
    let raised = Duration::from_millis(90);
    // Raised for a second and more by the camera's frames, a sample every 100 ms
    let (_, cameras) = pumped_with_cameras(&state, camera(0), link.clone()).await;
    assert_eq!(cameras, [(8, 0)]);
    for _ in 0..11 {
        link.saw_rtt(raised, tokio::time::Instant::now());
        tokio::time::advance(Duration::from_millis(100)).await;
    }
    link.saw_rtt(raised, tokio::time::Instant::now());
    let (_, cameras) = pumped_with_cameras(&state, camera(1), link.clone()).await;
    assert!(cameras.is_empty(), "the queue lasts: {cameras:?}");

    // It drained: the camera goes on, and stops at the first sign of the queue
    link.saw_rtt(Duration::from_millis(30), tokio::time::Instant::now());
    tokio::time::advance(crate::video_link::HELD_FOR).await;
    let (_, cameras) = pumped_with_cameras(&state, camera(2), link.clone()).await;
    assert_eq!(cameras, [(8, 2)]);
    link.saw_rtt(raised, tokio::time::Instant::now());
    let (_, cameras) = pumped_with_cameras(&state, camera(3), link.clone()).await;
    assert!(cameras.is_empty(), "known to be small: {cameras:?}");

    // Long after, one raised round trip says nothing again
    link.saw_rtt(Duration::from_millis(30), tokio::time::Instant::now());
    tokio::time::advance(crate::video_link::SMALL_FIRST).await;
    link.saw_rtt(Duration::from_millis(30), tokio::time::Instant::now());
    link.saw_rtt(raised, tokio::time::Instant::now());
    let (_, cameras) = pumped_with_cameras(&state, camera(4), link).await;
    assert_eq!(cameras, [(8, 4)]);
}

/// REL-2: a socket that dropped nothing counts 0. `None` is a count that cannot be read, which
/// the log and the Load tab say.
#[cfg(target_os = "linux")]
#[test]
fn a_port_without_drops_counts_none_of_them() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    assert_eq!(udp_drops(socket.local_addr().unwrap().port()), Some(0));
    assert_eq!(udp_drops(1), Some(0), "nothing is bound there");
}
