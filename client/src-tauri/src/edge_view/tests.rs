use super::*;
use voipc_protocol::codec::{decode_client_msg, PROTOCOL_VERSION};
use voipc_protocol::video::VIDEO_HEADER_SIZE;

fn view(host: &str) -> EdgeView {
    EdgeView {
        host: host.to_string(),
        port: 9991,
        cert_hashes: vec![[7; 32]],
        ticket: vec![1; 70],
    }
}

fn connects(todo: &[Do]) -> usize {
    todo.iter()
        .filter(|d| matches!(d, Do::Connect { .. }))
        .count()
}

fn fails(todo: &[Do]) -> Vec<u64> {
    todo.iter()
        .filter_map(|d| match d {
            Do::Fail { placement, .. } => Some(*placement),
            _ => None,
        })
        .collect()
}

#[test]
fn an_edge_view_is_checked_before_it_is_dialled() {
    for host in [
        "edge-1.example.net",
        "203.0.113.9",
        "2001:db8::9",
        "localhost",
    ] {
        assert!(valid_edge_view(&view(host)), "{host}");
    }
    for host in [
        "",
        "[2001:db8::9]",
        "edge one",
        "fe80::1%eth0",
        "a/b",
        &"a".repeat(254),
    ] {
        assert!(!valid_edge_view(&view(host)), "{host:?}");
    }
    let with = |f: fn(&mut EdgeView)| {
        let mut v = view("edge.example.net");
        f(&mut v);
        valid_edge_view(&v)
    };
    assert!(!with(|v| v.port = 0));
    assert!(!with(|v| v.cert_hashes.clear()));
    assert!(with(|v| v.cert_hashes = vec![[1; 32]; MAX_CERT_HASHES]));
    assert!(!with(|v| v.cert_hashes = vec![[1; 32]; MAX_CERT_HASHES + 1]));
    assert!(with(|v| v.ticket = vec![0; MAX_TICKET_BYTES]));
    assert!(!with(|v| v.ticket = vec![0; MAX_TICKET_BYTES + 1]));
}

/// The watchdog reads the last whole, decrypted frame only (the video receiver's
/// stamp; see `only_a_frame_that_decrypts_feeds_the_edge_watchdog` in network.rs),
/// and a relay that does not answer hears it again after 10 s more.
#[test]
fn edge_failed_due_counts_good_frames_only_and_again_after_10_s_more() {
    let ready = 1_000;
    assert!(!edge_failed_due(ready + EDGE_SILENT_MS - 1, ready, 0, None));
    assert!(edge_failed_due(ready + EDGE_SILENT_MS, ready, 0, None));
    // A frame from before the Ready (the relay's own, or another edge's) is none of this edge's
    assert!(edge_failed_due(ready + EDGE_SILENT_MS, ready, 999, None));
    // A good frame at 8 s puts it off to 53 s
    let good = 8_000;
    assert!(!edge_failed_due(52_999, ready, good, None));
    assert!(edge_failed_due(53_000, ready, good, None));
    // Told at 53 s and nothing since: again at 63 s, not before
    assert!(!edge_failed_due(62_999, ready, good, Some(53_000)));
    assert!(edge_failed_due(63_000, ready, good, Some(53_000)));
    // A frame after the word starts the count over from it
    assert!(!edge_failed_due(63_000, ready, 55_000, Some(53_000)));

    // The same through the rules: datagrams and records leave the stamp alone, so
    // only frames keep it quiet
    let mut rules = Rules::new(false);
    rules.open(0, 7, 1, view("edge.example.net"));
    rules.ready(500);
    assert!(fails(&rules.tick(10_499, 0, 7)).is_empty());
    assert_eq!(fails(&rules.tick(10_500, 0, 7)), [1], "silent 10 s");
    assert!(fails(&rules.tick(15_000, 0, 7)).is_empty(), "once");
    assert_eq!(fails(&rules.tick(20_500, 0, 7)), [1], "again 10 s later");
    assert!(
        fails(&rules.tick(30_000, 29_000, 7)).is_empty(),
        "a frame came"
    );
}

/// A viewer whose link cannot carry the share gets a keyframe and then nothing until the
/// sharer's next one, up to 30 s later: its edge works, and moving it would cost everybody.
#[test]
fn a_slow_viewer_of_a_working_edge_waits_past_the_sharers_periodic_keyframe() {
    let mut rules = Rules::new(false);
    rules.open(0, 7, 1, view("edge.example.net"));
    rules.ready(500);
    let first = 3_000;
    assert!(fails(&rules.tick(first + 30_000, first, 7)).is_empty());
    let next = first + 30_500;
    assert!(fails(&rules.tick(next + EDGE_STALLED_MS - 1, next, 7)).is_empty());
    let told = next + EDGE_STALLED_MS;
    assert_eq!(fails(&rules.tick(told, next, 7)), [1], "it stopped");
    // The relay does not answer: again after the short bound, not the long one
    assert!(fails(&rules.tick(told + EDGE_SILENT_MS - 1, next, 7)).is_empty());
    assert_eq!(fails(&rules.tick(told + EDGE_SILENT_MS, next, 7)), [1]);

    // On another edge the first frame counts afresh: what the last one brought says nothing
    rules.open(told + 20_000, 7, 2, view("other.example.net"));
    rules.ready(told + 20_500);
    assert_eq!(
        fails(&rules.tick(told + 20_500 + EDGE_SILENT_MS, next, 7)),
        [2]
    );
}

#[test]
fn edge_connects_are_spaced_5s() {
    let mut rules = Rules::new(false);
    assert_eq!(connects(&rules.open(0, 7, 1, view("a.example.net"))), 1);
    // The relay moves us at once: the new WatchAt waits for the spacing
    let todo = rules.open(1_000, 7, 2, view("b.example.net"));
    assert_eq!(todo[0], Do::Drop, "the old link ends at once");
    assert_eq!(connects(&todo), 0);
    assert_eq!(connects(&rules.tick(4_999, 0, 7)), 0);
    let todo = rules.tick(5_000, 0, 7);
    assert_eq!(
        todo,
        [Do::Connect {
            sharer: 7,
            view: view("b.example.net")
        }],
        "the WatchAt in force, not the one it replaced"
    );
    assert_eq!(connects(&rules.tick(5_250, 0, 7)), 0, "dialled once");
    // A view not to dial is reported at once and costs no connect
    assert_eq!(fails(&rules.open(6_000, 7, 3, view(""))), [3]);
    assert_eq!(
        connects(&rules.open(10_000, 7, 4, view("c.example.net"))),
        1
    );
}

#[test]
fn a_failed_connect_or_hello_is_reported_at_once_and_a_late_one_never() {
    let mut rules = Rules::new(false);
    rules.open(0, 7, 1, view("edge.example.net"));
    assert_eq!(fails(&rules.down(4_000)), [1]);
    // No answer from the relay: once more 10 s later
    assert!(fails(&rules.tick(13_999, 0, 7)).is_empty());
    assert_eq!(fails(&rules.tick(14_000, 0, 7)), [1]);
    // The relay put us back on itself: nothing more about that edge
    assert_eq!(rules.close(), [Do::Drop]);
    assert!(rules.tick(40_000, 0, 7).is_empty());
    assert!(rules.down(40_000).is_empty());
}

#[test]
fn an_edge_that_ends_the_link_is_reported_5_s_later_unless_the_relay_speaks_first() {
    let mut rules = Rules::new(false);
    rules.open(0, 7, 1, view("edge.example.net"));
    rules.ready(300);
    assert!(rules.down(2_000).is_empty(), "the relay may speak first");
    assert!(fails(&rules.tick(6_999, 2_000, 7)).is_empty());
    assert_eq!(fails(&rules.tick(7_000, 2_000, 7)), [1]);
    assert!(fails(&rules.tick(16_999, 2_000, 7)).is_empty());
    assert_eq!(
        fails(&rules.tick(17_000, 2_000, 7)),
        [1],
        "again 10 s later"
    );

    // The relay's revoke is followed by its WatchAt: no word from us
    let mut rules = Rules::new(false);
    rules.open(0, 7, 1, view("a.example.net"));
    rules.ready(300);
    rules.down(2_000);
    assert!(fails(&rules.open(2_100, 7, 2, view("b.example.net"))).is_empty());
    assert!(fails(&rules.tick(7_100, 2_000, 7)).is_empty());
}

#[test]
fn a_session_on_the_tcp_fallback_reports_every_placement_at_once() {
    let mut rules = Rules::new(true);
    let todo = rules.open(0, 7, 5, view("edge.example.net"));
    assert_eq!(fails(&todo), [5]);
    assert_eq!(connects(&todo), 0);
}

#[test]
fn the_link_closes_when_the_app_stops_watching_or_watches_another() {
    let mut rules = Rules::new(false);
    rules.open(0, 7, 1, view("edge.example.net"));
    rules.ready(100);
    assert!(rules.tick(200, 0, 7).is_empty());
    assert_eq!(rules.tick(300, 0, 0), [Do::Drop], "stopped watching");
    rules.open(6_000, 7, 2, view("edge.example.net"));
    assert_eq!(rules.tick(6_100, 0, 9), [Do::Drop], "watching another");
    assert!(rules.tick(60_000, 0, 9).is_empty(), "and nothing after");
}

/// A record or datagram queued by a link that a new `WatchAt` replaced, or that was
/// closed, must not reach the assembler after the new one's.
#[tokio::test]
async fn the_generation_filter_drops_an_old_generations_record() {
    let watching = Arc::new(AtomicU32::new(7));
    let mut pipes = Pipes::new(watching);
    let record = |frame: u8| vec![0x13, 0, 0, 0, 7, frame];
    pipes.gen.store(1, Ordering::Release);
    pipes.out.video.send((1, vec![record(1)])).await.unwrap();
    pipes.out.video.send((1, vec![record(2)])).await.unwrap();
    // A new link: what the old one queued is void
    pipes.gen.store(2, Ordering::Release);
    pipes.out.video.send((2, vec![record(3)])).await.unwrap();
    assert_eq!(pipes.video_in.next().await.unwrap(), [record(3)]);

    pipes
        .out
        .datagrams
        .send((1, Bytes::from(vec![0x15, 0, 0, 0, 7, 1])))
        .await
        .unwrap();
    pipes
        .out
        .datagrams
        .send((2, Bytes::from(vec![0x15, 0, 0, 0, 7, 2])))
        .await
        .unwrap();
    assert_eq!(
        &pipes.datagrams_in.next().await.unwrap()[..],
        [0x15, 0, 0, 0, 7, 2]
    );
}

#[tokio::test]
async fn only_the_watched_shares_video_and_screen_audio_come_in_from_an_edge() {
    let watching = Arc::new(AtomicU32::new(7));
    let mut pipes = Pipes::new(watching.clone());
    pipes.gen.store(1, Ordering::Release);
    let ours = vec![0x14, 0, 0, 0, 7, 1];
    let records = vec![
        vec![0x13, 0, 0, 0, 8, 1], // another share
        vec![0x05, 0, 0, 0, 7, 1], // voice is never an edge's
        vec![0x13, 0, 0, 7],       // too short for a sender
        ours.clone(),
    ];
    pipes.out.video.send((1, records)).await.unwrap();
    assert_eq!(pipes.video_in.next().await.unwrap(), [ours]);
    for packet in [
        vec![0x05, 0, 0, 0, 7, 1],
        vec![0x04, 0, 0, 0, 7, 1],
        vec![0x15, 0, 0, 0, 8, 1],
        vec![0x15, 0, 0, 0, 7, 9],
    ] {
        pipes
            .out
            .datagrams
            .send((1, Bytes::from(packet)))
            .await
            .unwrap();
    }
    assert_eq!(
        &pipes.datagrams_in.next().await.unwrap()[..],
        [0x15, 0, 0, 0, 7, 9]
    );
    // Not watching: nothing at all
    watching.store(0, Ordering::Relaxed);
    pipes
        .out
        .video
        .send((1, vec![vec![0x13, 0, 0, 0, 0, 1]]))
        .await
        .unwrap();
    drop(pipes.out);
    assert!(pipes.video_in.next().await.is_none());
}

// ── Against a stand-in edge on loopback ──────────────────────────────

type Server = wtransport::Endpoint<wtransport::endpoint::endpoint_side::Server>;

/// A stand-in edge: a self-signed P-256 certificate valid for ten days, as an edge's
/// own is, served at loopback. Returns its endpoint, port and certificate hash.
fn stand_in_edge() -> (Server, u16, [u8; 32]) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(vec!["edge.invalid".to_string()]).unwrap();
    let now =
        rcgen::date_time_ymd(1970, 1, 1) + SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    params.not_before = now - Duration::from_secs(3_600);
    params.not_after = now + Duration::from_secs(10 * 86_400);
    let cert = params.self_signed(&key).unwrap();
    let hash: [u8; 32] = ring::digest::digest(&ring::digest::SHA256, cert.der())
        .as_ref()
        .try_into()
        .unwrap();
    let identity = wtransport::Identity::new(
        wtransport::tls::CertificateChain::single(
            wtransport::tls::Certificate::from_der(cert.der().to_vec()).unwrap(),
        ),
        wtransport::tls::PrivateKey::from_der_pkcs8(key.serialize_der()),
    );
    let config = wtransport::ServerConfig::builder()
        .with_bind_address("127.0.0.1:0".parse().unwrap())
        .with_identity(identity)
        .build();
    let server = wtransport::Endpoint::server(config).unwrap();
    let port = server.local_addr().unwrap().port();
    (server, port, hash)
}

/// One viewer at the stand-in: the session at `pool::VIEW_PATH`, the hello read,
/// and the ticket it showed.
async fn take_viewer(server: &Server) -> (Connection, SendStream, Vec<u8>) {
    let request = server.accept().await.await.unwrap();
    assert_eq!(request.path(), pool::VIEW_PATH);
    let connection = request.accept().await.unwrap();
    let (send, mut recv) = connection.accept_bi().await.unwrap();
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.unwrap();
    let mut payload = vec![0u8; u32::from_be_bytes(len) as usize];
    recv.read_exact(&mut payload).await.unwrap();
    let ViewerMsg::Hello { ticket } = pool::decode_viewer_msg(&payload).unwrap();
    (connection, send, ticket)
}

async fn say(send: &mut SendStream, msg: EdgeViewMsg) {
    send.write_all(&pool::encode_edge_view_msg(&msg).unwrap())
        .await
        .unwrap();
}

type States = Arc<std::sync::Mutex<Vec<String>>>;

/// An edge task for sharer 7: its commands, its pipes' receiving ends, the control
/// frames it queues and the `edge-view` states it emits.
struct Task {
    cmds: mpsc::Sender<EdgeCmd>,
    video: EdgeIn<Vec<Vec<u8>>>,
    datagrams: EdgeIn<Bytes>,
    control: mpsc::UnboundedReceiver<Vec<u8>>,
    states: States,
}

fn edge_task(tunnel: bool) -> Task {
    let watching = Arc::new(AtomicU32::new(7));
    let pipes = Pipes::new(watching.clone());
    let (tx, control) = mpsc::unbounded_channel();
    let states = States::default();
    let seen = states.clone();
    let (cmds, cmd_rx) = mpsc::channel(8);
    tokio::spawn(run(
        cmd_rx,
        Ctx {
            tunnel,
            tcp_tx: ControlTx::new(tx, PROTOCOL_VERSION),
            out: pipes.out,
            gen: pipes.gen,
            watching,
            last_good_frame_ms: Arc::default(),
            emit: Box::new(move |sharer, _, state| {
                assert_eq!(sharer, 7);
                seen.lock().unwrap().push(state.to_string());
            }),
        },
    ));
    Task {
        cmds,
        video: pipes.video_in,
        datagrams: pipes.datagrams_in,
        control,
        states,
    }
}

async fn within<T>(what: &str, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), f)
        .await
        .unwrap_or_else(|_| panic!("no {what} within 5 s"))
}

/// The native path no browser lane runs: dialled by its hash, the ticket shown,
/// `Ready`, then the edge's frame records and screen audio reach the receivers'
/// ends, and its `Ended` closes the link without a word to the relay yet.
#[tokio::test]
async fn a_stand_in_edge_is_dialled_by_its_hash_and_its_media_comes_in() {
    let (server, port, hash) = stand_in_edge();
    let Task {
        cmds,
        mut video,
        mut datagrams,
        mut control,
        states,
    } = edge_task(false);
    cmds.send(EdgeCmd::Open {
        sharer: 7,
        placement: 1,
        view: EdgeView {
            host: "127.0.0.1".into(),
            port,
            cert_hashes: vec![[0; 32], hash],
            ticket: b"a ticket".to_vec(),
        },
    })
    .await
    .unwrap();
    let (connection, mut send, ticket) = within("viewer", take_viewer(&server)).await;
    assert_eq!(ticket, b"a ticket");
    say(&mut send, EdgeViewMsg::Ready).await;

    // Records as long as a video header at least, or the stream reader gives up
    let record = |sharer: u8| {
        let mut record = vec![0x13, 0, 0, 0, sharer];
        record.resize(VIDEO_HEADER_SIZE + 8, 42);
        record
    };
    let ours = record(7);
    let mut frame = connection.open_uni().await.unwrap().await.unwrap();
    for record in [record(8), ours.clone()] {
        frame
            .write_all(&(record.len() as u16).to_be_bytes())
            .await
            .unwrap();
        frame.write_all(&record).await.unwrap();
    }
    frame.finish().await.unwrap();
    assert_eq!(within("record", video.next()).await.unwrap(), [ours]);
    connection.send_datagram([0x15, 0, 0, 0, 7, 3]).unwrap();
    assert_eq!(
        &within("datagram", datagrams.next()).await.unwrap()[..],
        [0x15, 0, 0, 0, 7, 3]
    );

    say(
        &mut send,
        EdgeViewMsg::Ended {
            reason: "revoked".into(),
        },
    )
    .await;
    within("close", async {
        while states.lock().unwrap().last().map(String::as_str) != Some("closed") {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(*states.lock().unwrap(), ["connecting", "ready", "closed"]);
    assert!(
        control.try_recv().is_err(),
        "the relay may still speak first"
    );
}

/// The `EdgeFailed` the task queued, read back.
async fn edge_failed(control: &mut mpsc::UnboundedReceiver<Vec<u8>>) -> (u32, u64) {
    let frame = within("EdgeFailed", control.recv()).await.unwrap();
    match decode_client_msg(&frame[4..]).unwrap() {
        ClientMessage::EdgeFailed {
            sharer_user_id,
            placement,
        } => (sharer_user_id, placement),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_refused_ticket_is_reported_at_once() {
    let (server, port, hash) = stand_in_edge();
    let Task {
        cmds,
        video: _video,
        datagrams: _datagrams,
        mut control,
        states,
    } = edge_task(false);
    cmds.send(EdgeCmd::Open {
        sharer: 7,
        placement: 4,
        view: EdgeView {
            host: "127.0.0.1".into(),
            port,
            cert_hashes: vec![hash],
            ticket: b"used".to_vec(),
        },
    })
    .await
    .unwrap();
    let (_connection, mut send, _) = within("viewer", take_viewer(&server)).await;
    say(
        &mut send,
        EdgeViewMsg::Ended {
            reason: "ticket refused".into(),
        },
    )
    .await;
    assert_eq!(edge_failed(&mut control).await, (7, 4));
    assert_eq!(*states.lock().unwrap(), ["connecting", "closed", "failed"]);
}

/// The relay names the edge's certificate; any other, the right one for another
/// edge included, is refused before a ticket is shown.
#[tokio::test]
async fn an_edge_of_another_certificate_is_refused_and_reported() {
    let (server, port, hash) = stand_in_edge();
    let sessions = Arc::new(AtomicU32::new(0));
    let count = sessions.clone();
    tokio::spawn(async move {
        loop {
            if server.accept().await.await.is_ok() {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    assert!(transport::connect_edge("127.0.0.1", port, &[[9; 32]])
        .await
        .is_err());
    let Task {
        cmds,
        video: _video,
        datagrams: _datagrams,
        mut control,
        ..
    } = edge_task(false);
    let mut other = hash;
    other[0] ^= 1;
    cmds.send(EdgeCmd::Open {
        sharer: 7,
        placement: 2,
        view: EdgeView {
            host: "127.0.0.1".into(),
            port,
            cert_hashes: vec![other],
            ticket: b"secret".to_vec(),
        },
    })
    .await
    .unwrap();
    assert_eq!(edge_failed(&mut control).await, (7, 2));
    assert_eq!(
        sessions.load(Ordering::Relaxed),
        0,
        "no session came up, so no ticket was shown"
    );
}

#[tokio::test]
async fn a_tunnel_session_never_dials() {
    let Task {
        cmds,
        video: _video,
        datagrams: _datagrams,
        mut control,
        states,
    } = edge_task(true);
    cmds.send(EdgeCmd::Open {
        sharer: 7,
        placement: 3,
        view: view("127.0.0.1"),
    })
    .await
    .unwrap();
    assert_eq!(edge_failed(&mut control).await, (7, 3));
    assert_eq!(*states.lock().unwrap(), ["failed"]);
}
