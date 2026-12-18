use super::*;

const SECRET: &str = "edge-one-secret-of-at-least-32-chars";

fn pool_of(names: &[&str], local_first: u32) -> Pool {
    Pool::new(&PoolConfig {
        edges: names
            .iter()
            .map(|n| (n.to_string(), format!("{n}-{SECRET}")))
            .collect(),
        local_first,
    })
    .unwrap()
}

/// `pool` with edges linked straight into its registry, for `place` alone.
fn linked(pool: &Pool, edges: &[(&str, EdgeCaps)]) {
    let state = ServerState::for_tests();
    for (name, caps) in edges {
        let (tx, rx) = mpsc::channel(LINK_QUEUE);
        std::mem::forget(rx);
        pool.register(&state, name, caps.clone(), None, tx);
    }
}

fn on(placed: Option<(Placement, EdgeView)>) -> Option<String> {
    placed.map(|(p, _)| p.edge)
}

#[test]
fn no_pool_without_edges() {
    assert!(Pool::new(&PoolConfig::default()).is_none());
}

#[test]
fn a_viewer_goes_to_the_least_loaded_edge() {
    let pool = pool_of(&["e1", "e2"], 0);
    linked(
        &pool,
        &[
            ("e1", EdgeCaps::test(100, 100, 4)),
            ("e2", EdgeCaps::test(100, 300, 4)),
        ],
    );
    // 7.5 of 100 against 7.5 of 300
    assert_eq!(on(pool.place(1, 7500, &[], true)).as_deref(), Some("e2"));
    // Now e2 would be 15 of 300 for the first of share 2: still the lighter
    assert_eq!(on(pool.place(2, 7500, &[], true)).as_deref(), Some("e2"));
    let (viewers, kbps, shares) = pool.assigned("e2").unwrap();
    assert_eq!((viewers, kbps), (2, 15_000));
    assert_eq!(shares, HashMap::from([(1, 1), (2, 1)]));
    assert_eq!(pool.assigned("e1").unwrap().0, 0);
}

#[test]
fn an_edge_that_carries_the_share_wins_within_a_tenth() {
    let pool = pool_of(&["e1", "e2"], 0);
    linked(
        &pool,
        &[
            ("e1", EdgeCaps::test(100, 100, 4)),
            ("e2", EdgeCaps::test(100, 100, 4)),
        ],
    );
    // Alike, so the first by name
    assert_eq!(on(pool.place(1, 3000, &[], true)).as_deref(), Some("e1"));
    // e1 would be 6, 9 and 12 of 100, e2 3: e1 carries share 1, within 0.10
    for _ in 0..3 {
        assert_eq!(on(pool.place(1, 3000, &[], true)).as_deref(), Some("e1"));
    }
    // e1 would be 15 of 100, e2 3 of 100: more than 0.10 apart
    assert_eq!(on(pool.place(1, 3000, &[], true)).as_deref(), Some("e2"));
}

#[test]
fn an_edge_takes_no_more_shares_than_it_may() {
    let pool = pool_of(&["e1"], 0);
    linked(&pool, &[("e1", EdgeCaps::test(100, 1000, 2))]);
    assert!(pool.place(1, 2000, &[], true).is_some());
    assert!(pool.place(2, 2000, &[], true).is_some());
    assert!(pool.place(3, 2000, &[], true).is_none(), "a third share");
    assert!(
        pool.place(1, 2000, &[], true).is_some(),
        "a share it carries"
    );
}

#[test]
fn an_edge_takes_no_more_viewers_or_video_than_it_may() {
    let pool = pool_of(&["e1"], 0);
    linked(&pool, &[("e1", EdgeCaps::test(2, 1000, 4))]);
    assert!(pool.place(1, 2000, &[], true).is_some());
    assert!(pool.place(1, 2000, &[], true).is_some());
    assert!(pool.place(1, 2000, &[], true).is_none(), "max_viewers");
    let pool = pool_of(&["e1"], 0);
    linked(&pool, &[("e1", EdgeCaps::test(100, 15, 4))]);
    assert!(pool.place(1, 7500, &[], true).is_some());
    assert!(pool.place(1, 7500, &[], true).is_some());
    assert!(pool.place(1, 7500, &[], true).is_none(), "egress_mbit");
}

#[test]
fn an_edge_new_to_the_share_needs_room_here_for_its_feed() {
    let pool = pool_of(&["e1"], 0);
    linked(&pool, &[("e1", EdgeCaps::test(100, 1000, 4))]);
    assert!(pool.place(1, 2000, &[], false).is_none());
    assert!(pool.place(1, 2000, &[], true).is_some());
    assert!(
        pool.place(1, 2000, &[], false).is_some(),
        "it is fed already: no more for this relay"
    );
}

#[test]
fn an_avoided_edge_is_not_picked() {
    let pool = pool_of(&["e1", "e2"], 0);
    linked(
        &pool,
        &[
            ("e1", EdgeCaps::test(100, 1000, 4)),
            ("e2", EdgeCaps::test(100, 100, 4)),
        ],
    );
    assert_eq!(on(pool.place(1, 2000, &[], true)).as_deref(), Some("e1"));
    assert_eq!(
        on(pool.place(1, 2000, &["e1".into()], true)).as_deref(),
        Some("e2")
    );
    assert!(pool
        .place(1, 2000, &["e1".into(), "e2".into()], true)
        .is_none());
}

#[test]
fn a_placements_ticket_opens_on_its_edge_for_its_link_and_share() {
    let pool = pool_of(&["e1"], 0);
    linked(&pool, &[("e1", EdgeCaps::test(100, 1000, 4))]);
    let (first, view) = pool.place(42, 2000, &[], true).unwrap();
    let body = pool_keys::open(
        &pool_keys::ticket_key(&format!("e1-{SECRET}")),
        &view.ticket,
    )
    .unwrap();
    assert_eq!(
        (body.link, body.share, body.slot),
        (first.link, 42, first.slot)
    );
    assert_eq!((view.host.as_str(), view.port), ("127.0.0.1", 9991));
    let (second, _) = pool.place(42, 2000, &[], true).unwrap();
    assert_ne!(first.slot, second.slot, "a slot each");
    assert_ne!(first.id, second.id, "a placement each");
}

#[test]
fn a_link_id_is_random_not_counted() {
    let pool = pool_of(&["e1"], 0);
    let ids: std::collections::HashSet<u64> = (0..64).map(|_| pool.random_id()).collect();
    assert_eq!(ids.len(), 64);
    assert!(ids.iter().any(|&id| id > u32::MAX as u64));
}

fn hello(name: &str, version: u32, binding: &[u8; BIND_LEN], secret: &str) -> Vec<u8> {
    let msg = EdgeMsg::Hello {
        pool_version: version,
        name: name.into(),
        proof: pool_keys::proof(&pool_keys::proof_key(secret), binding, name),
        public_host: "edge1.example.org".into(),
        public_port: 9991,
        cert_hashes: vec![[1; 32]],
        max_viewers: 1000,
        egress_mbit: 8000,
        max_shares: 16,
        version: "1.15.0".into(),
    };
    voipc_protocol::pool::encode_edge_msg(&msg).unwrap()[4..].to_vec()
}

fn limits() -> ConnLimits {
    ConnLimits::new(64, 32)
}

#[test]
fn a_proven_hello_is_admitted_with_what_it_says() {
    let pool = pool_of(&["e1"], 8);
    let binding = [3; BIND_LEN];
    let frame = hello("e1", POOL_VERSION, &binding, &format!("e1-{SECRET}"));
    let Hello::Admit { name, caps } = pool.check_hello(&limits(), &frame, Some(&binding)) else {
        panic!("not admitted");
    };
    assert_eq!(name, "e1");
    assert_eq!(caps.address(), "edge1.example.org:9991");
    assert_eq!(
        (caps.max_viewers, caps.egress_mbit, caps.max_shares),
        (1000, 8000, 16)
    );
}

#[test]
fn a_hello_of_another_pool_version_is_told_this_ones() {
    let pool = pool_of(&["e1"], 8);
    let binding = [3; BIND_LEN];
    // Version 2, with fields after the version that version 1 does not read
    let mut frame = postcard::to_allocvec(&(0u8, 2u32, "e1", [9u8; 7])).unwrap();
    frame.extend_from_slice(b"later fields");
    assert_eq!(hello_version(&frame), Some(2));
    assert!(decode_edge_msg(&frame).is_err());
    let limits = limits();
    match pool.check_hello(&limits, &frame, Some(&binding)) {
        Hello::Refuse(CoreMsg::Refused { pool_version, .. }) => assert_eq!(pool_version, 1),
        _ => panic!("not refused with this relay's version"),
    }
    assert_eq!(
        limits.take_counts().into_iter().collect::<Vec<_>>(),
        [(("refused", "edge pool version"), 1)]
    );
    let (edges, warnings) = pool.report();
    assert_eq!(edges[0].pool_version, 0, "not proven");
    assert!(warnings[0].contains("pool version 2"), "{warnings:?}");
    assert!(warnings[0].contains("Unproven"), "{warnings:?}");
}

/// Anyone who reaches the port can send a hello of another version with a listed name,
/// which proves nothing: it keeps no proven edge's warning out, and says nothing of an
/// edge that is linked, then or later.
#[test]
fn a_refusal_for_another_pool_version_is_nobodys_word_for_the_edge() {
    let pool = pool_of(&["e1"], 8);
    let binding = [3; BIND_LEN];
    let limits = limits();
    let claim = postcard::to_allocvec(&(0u8, 2u32, "e1", [9u8; 7])).unwrap();
    pool.check_hello(&limits, &claim, Some(&binding));
    assert_eq!(pool.warnings.load(Ordering::Relaxed), 1);
    // A wrong secret of e1 is still warned about, within the same minute
    let wrong = hello(
        "e1",
        POOL_VERSION,
        &binding,
        "a-guessed-secret-of-at-least-32-chars",
    );
    pool.check_hello(&limits, &wrong, Some(&binding));
    assert_eq!(pool.warnings.load(Ordering::Relaxed), 2);

    // While e1 is linked a claim is kept nowhere, so it does not show once e1 goes
    let state = ServerState::for_tests();
    let (tx, _rx) = mpsc::channel(LINK_QUEUE);
    let (link, _) = pool.register(&state, "e1", EdgeCaps::test(10, 100, 4), None, tx);
    assert!(pool.report().1.is_empty());
    pool.check_hello(&limits, &claim, Some(&binding));
    assert!(pool.unlink(&state, "e1", link));
    let (edges, warnings) = pool.report();
    assert_eq!((edges[0].online, edges[0].pool_version), (false, 0));
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// The app counts its 10 s from its last whole frame, this relay from the last fragment,
/// which a sharer stalled within a frame sent later: a share is silent here well before
/// any of its viewers' 10 s are up, so none of them is moved for the sharer's stall.
#[test]
fn a_share_is_silent_here_before_any_viewers_10_s_are_up() {
    assert!(share_silent(0, 50_000), "nothing sent yet");
    assert!(!share_silent(40_000, 47_000));
    assert!(share_silent(40_000, 48_000), "8 s since its last fragment");
    assert!(share_silent(40_000, 47_001));
    assert!(
        !share_silent(40_000, 39_000),
        "a clock read before the packet"
    );
}

#[test]
fn a_hello_with_a_wrong_proof_or_name_is_closed_unanswered() {
    let pool = pool_of(&["e1"], 8);
    let binding = [3; BIND_LEN];
    let limits = limits();
    for frame in [
        hello(
            "e1",
            POOL_VERSION,
            &binding,
            "another-secret-of-at-least-32-chars",
        ),
        hello("e2", POOL_VERSION, &binding, &format!("e1-{SECRET}")),
        hello(
            &"e".repeat(33),
            POOL_VERSION,
            &binding,
            &format!("e1-{SECRET}"),
        ),
    ] {
        assert!(matches!(
            pool.check_hello(&limits, &frame, Some(&binding)),
            Hello::Close
        ));
    }
    // Made on another connection
    let frame = hello("e1", POOL_VERSION, &[4; BIND_LEN], &format!("e1-{SECRET}"));
    assert!(matches!(
        pool.check_hello(&limits, &frame, Some(&binding)),
        Hello::Close
    ));
    assert!(matches!(
        pool.check_hello(&limits, &frame, None),
        Hello::Close
    ));
    assert!(matches!(
        pool.check_hello(&limits, b"\x07junk", Some(&binding)),
        Hello::Close
    ));
    let counts = limits.take_counts();
    assert_eq!(counts[&("refused", "edge proof")], 5);
    assert_eq!(counts[&("refused", "edge hello")], 1);
}

#[test]
fn a_proven_edge_with_limits_no_viewer_could_use_is_told_why() {
    let pool = pool_of(&["e1"], 8);
    let binding = [3; BIND_LEN];
    let secret = format!("e1-{SECRET}");
    let with = |change: &dyn Fn(&mut EdgeMsg)| {
        let mut msg = decode_edge_msg(&hello("e1", POOL_VERSION, &binding, &secret)).unwrap();
        change(&mut msg);
        let frame = voipc_protocol::pool::encode_edge_msg(&msg).unwrap()[4..].to_vec();
        match pool.check_hello(&limits(), &frame, Some(&binding)) {
            Hello::Refuse(CoreMsg::Refused { reason, .. }) => reason,
            Hello::Admit { .. } => String::new(),
            _ => panic!("a proven edge is told"),
        }
    };
    let set = |f: fn(&mut EdgeMsg)| with(&f);
    assert_eq!(set(|_| {}), "");
    assert!(!set(|m| if let EdgeMsg::Hello { public_host, .. } = m {
        *public_host = "a b".into()
    })
    .is_empty());
    assert!(!set(|m| if let EdgeMsg::Hello { public_host, .. } = m {
        *public_host = "x".repeat(254)
    })
    .is_empty());
    assert_eq!(
        set(|m| if let EdgeMsg::Hello { public_host, .. } = m {
            *public_host = "2001:db8::1".into()
        }),
        ""
    );
    assert!(!set(|m| if let EdgeMsg::Hello { public_port, .. } = m {
        *public_port = 0
    })
    .is_empty());
    assert!(!set(|m| if let EdgeMsg::Hello { cert_hashes, .. } = m {
        cert_hashes.clear()
    })
    .is_empty());
    assert!(!set(|m| if let EdgeMsg::Hello { cert_hashes, .. } = m {
        *cert_hashes = vec![[0; 32]; 5]
    })
    .is_empty());
    assert!(!set(|m| if let EdgeMsg::Hello { max_shares, .. } = m {
        *max_shares = 65
    })
    .is_empty());
    assert!(!set(|m| if let EdgeMsg::Hello { max_viewers, .. } = m {
        *max_viewers = 0
    })
    .is_empty());
    assert!(!set(|m| if let EdgeMsg::Hello { egress_mbit, .. } = m {
        *egress_mbit = 0
    })
    .is_empty());
}

/// The warning about refused edges cannot be made a flood, nor print what a stranger
/// chose to call itself.
#[test]
fn a_thousand_failed_proofs_with_random_names_give_one_warning() {
    let pool = pool_of(&["e1"], 8);
    let binding = [3; BIND_LEN];
    let limits = limits();
    for _ in 0..1000 {
        let name: String = (0..12)
            .map(|_| (b'a' + rand::random::<u8>() % 26) as char)
            .collect();
        let frame = hello(
            &name,
            POOL_VERSION,
            &binding,
            "a-guessed-secret-of-at-least-32-chars",
        );
        assert!(matches!(
            pool.check_hello(&limits, &frame, Some(&binding)),
            Hello::Close
        ));
    }
    assert_eq!(pool.warnings.load(Ordering::Relaxed), 1);
    assert_eq!(limits.take_counts()[&("refused", "edge proof")], 1000);
    assert!(
        pool.lock().seen.keys().eq(["e1"]),
        "only listed names are kept"
    );
    // A listed name has a minute of its own
    let frame = hello(
        "e1",
        POOL_VERSION,
        &binding,
        "a-guessed-secret-of-at-least-32-chars",
    );
    pool.check_hello(&limits, &frame, Some(&binding));
    pool.check_hello(&limits, &frame, Some(&binding));
    assert_eq!(pool.warnings.load(Ordering::Relaxed), 2);
}

#[test]
fn hosts_are_names_or_addresses() {
    for good in [
        "edge1.example.org",
        "localhost",
        "10.0.0.1",
        "2001:db8::1",
        "a-b.c1",
    ] {
        assert!(host_ok(good), "{good}");
    }
    for bad in [
        "",
        "a b",
        "-a.org",
        "a-.org",
        "a..org",
        "a.org.",
        "[::1]",
        "a_b.org",
        &"a".repeat(64),
    ] {
        assert!(!host_ok(bad), "{bad}");
    }
}

/// Over QUIC, through the relay's own accept loop (`web::Routes::relay`): what a link's
/// first frame comes to, and that a link's end is an edge lost.
mod over_quic {
    use super::*;
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use voipc_protocol::pool::{decode_core_msg, encode_edge_msg, POOL_PATH};
    use wtransport::endpoint::endpoint_side::Client;
    use wtransport::Endpoint;

    const HANG: Duration = Duration::from_secs(60);

    /// Takes whatever certificate the relay shows: these tests are about what comes after.
    #[derive(Debug)]
    struct AnyCert;

    impl ServerCertVerifier for AnyCert {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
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

    /// A relay with `e1` in `[pool]`, serving on 127.0.0.1: its state and port.
    fn relay() -> (Arc<ServerState>, u16) {
        let mut config = crate::config::ServerConfig::default();
        config
            .pool
            .edges
            .insert("e1".into(), format!("e1-{SECRET}"));
        let state = Arc::new(ServerState::new(
            &config,
            crate::settings::ServerSettings::default(),
            Vec::new(),
            "test-admin-token".into(),
        ));
        let port = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let web = crate::web::WebTransport::bind_with(
            ([127, 0, 0, 1], port).into(),
            None,
            crate::web::Role::Relay,
        )
        .unwrap();
        tokio::spawn(web.run(state.clone(), state.limits.clone()));
        (state, port)
    }

    /// A link to the relay on `port`, its stream open: the endpoint, which must outlive
    /// it, the connection and its stream.
    async fn dial(
        port: u16,
    ) -> (
        Endpoint<Client>,
        Connection,
        (wtransport::SendStream, wtransport::RecvStream),
    ) {
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert))
        .with_no_client_auth();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let config = wtransport::ClientConfig::builder()
            .with_bind_address("127.0.0.1:0".parse().unwrap())
            .with_custom_tls(tls)
            .build();
        let endpoint = Endpoint::client(config).unwrap();
        let connection = tokio::time::timeout(
            HANG,
            endpoint.connect(format!("https://127.0.0.1:{port}{POOL_PATH}")),
        )
        .await
        .unwrap()
        .unwrap();
        let stream = connection.open_bi().await.unwrap().await.unwrap();
        (endpoint, connection, stream)
    }

    async fn answer(recv: &mut wtransport::RecvStream) -> CoreMsg {
        let mut buf = BytesMut::new();
        let frame =
            tokio::time::timeout(HANG, crate::web::read_frame(recv, &mut buf, MAX_POOL_FRAME))
                .await
                .unwrap()
                .ok()
                .expect("an answer");
        decode_core_msg(&frame).unwrap()
    }

    #[tokio::test]
    async fn a_link_of_another_pool_version_is_told_this_ones() {
        let (state, port) = relay();
        let (_endpoint, connection, (mut send, mut recv)) = dial(port).await;
        let payload = postcard::to_allocvec(&(0u8, 2u32, "e1", "fields of version 2")).unwrap();
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&payload);
        send.write_all(&frame).await.unwrap();
        let CoreMsg::Refused { pool_version, .. } = answer(&mut recv).await else {
            panic!("not refused");
        };
        assert_eq!(pool_version, POOL_VERSION);
        tokio::time::timeout(HANG, connection.closed())
            .await
            .unwrap();
        assert!(state.pool.as_ref().unwrap().assigned("e1").is_none());
    }

    #[tokio::test]
    async fn a_proven_link_is_welcomed_and_its_end_is_an_edge_lost() {
        let (state, port) = relay();
        let (_endpoint, connection, (mut send, mut recv)) = dial(port).await;
        let binding = crate::web::quic_binding(&connection).unwrap();
        let hello = EdgeMsg::Hello {
            pool_version: POOL_VERSION,
            name: "e1".into(),
            proof: pool_keys::proof(
                &pool_keys::proof_key(&format!("e1-{SECRET}")),
                &binding,
                "e1",
            ),
            public_host: "127.0.0.1".into(),
            public_port: 9991,
            cert_hashes: vec![[1; 32]],
            max_viewers: 10,
            egress_mbit: 100,
            max_shares: 4,
            version: "1.15.0".into(),
        };
        send.write_all(&encode_edge_msg(&hello).unwrap())
            .await
            .unwrap();
        let CoreMsg::Welcome { link, .. } = answer(&mut recv).await else {
            panic!("not welcomed");
        };
        let pool = state.pool.as_ref().unwrap();
        assert_eq!(pool.assigned("e1"), Some((0, 0, HashMap::new())));
        let (edges, _) = pool.report();
        assert!(edges[0].online);
        // A second hello on the link ends it
        send.write_all(&encode_edge_msg(&hello).unwrap())
            .await
            .unwrap();
        tokio::time::timeout(HANG, async {
            while pool.assigned("e1").is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the link stayed");
        assert!(on_edge_msg(&state, "e1", link, EdgeMsg::KeyframeWanted { share: 1 }).is_err());
        assert!(!pool.report().0[0].online);
    }
}
