//! The relay's part in end-to-end keys (`session/e2e.rs`): prekey bundles and their caps.

use super::*;

/// The key material a client uploads is opaque to us and we hold it until
/// they disconnect. Unbounded, one client parks a hundred 60 KiB blobs in
/// our memory — and a bundle built from them is a message too long to
/// frame, so whoever asked for it is told nothing at all and can never open
/// a session with that person.
#[tokio::test]
async fn an_oversized_prekey_bundle_is_refused_at_the_door() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        "mallory".into(),
        lo,
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut client = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    client
        .send(&ClientMessage::Authenticate {
            username: "mallory".into(),
            protocol_version: PROTOCOL_VERSION,
            app_version: APP_VERSION.to_string(),
            identity_key: None,
            prekey_bundle: Some(PreKeyBundleData {
                identity_key: vec![0u8; 60_000],
                ..test_bundle(0)
            }),
            account: None,
        })
        .await;
    client
        .expect("AuthError", |m| {
            matches!(m, ServerMessage::AuthError { .. })
        })
        .await;
    assert_eq!(state.user_count(), 0, "the session was registered anyway");
}

/// ...and the same bound on the ones uploaded later, which arrive by
/// another door and used to be counted but not measured.
#[tokio::test]
async fn an_oversized_uploaded_prekey_is_not_stored() {
    let state = admin_state();
    let (mut alice, _) = connect_with_bundle(&state, "alice", test_bundle(0)).await;
    alice
        .send(&ClientMessage::UploadPreKeys {
            prekeys: vec![
                OneTimePreKey {
                    id: 1,
                    public_key: vec![0u8; 33],
                },
                OneTimePreKey {
                    id: 2,
                    public_key: vec![0u8; 60_000],
                },
            ],
        })
        .await;
    // Answered by nothing, so measure it against a round trip that is.
    alice.send(&ClientMessage::Ping { timestamp: 7 }).await;
    alice
        .expect("Pong", |m| matches!(m, ServerMessage::Pong { .. }))
        .await;

    let session = state.sessions.get(&1).unwrap();
    let prekeys = &session.bundle.as_ref().unwrap().prekeys;
    assert_eq!(prekeys.len(), 1, "the oversized key was stored");
    assert_eq!(prekeys[0].id, 1);
}

/// The Kyber key goes to whoever asks, with one one-time key; the owner is
/// asked for more once, when the pool reaches the low mark.
#[tokio::test]
async fn a_bundle_carries_the_kyber_key_and_a_low_pool_asks_for_more() {
    let state = admin_state();
    let (mut alice, alice_id) =
        connect_with_bundle(&state, "alice", test_bundle(PREKEYS_LOW as u32 + 1)).await;
    let (mut bob, _) = connect_with_bundle(&state, "bob", test_bundle(0)).await;

    bob.send(&ClientMessage::RequestPreKeyBundle {
        target_user_id: alice_id,
    })
    .await;
    let ServerMessage::PreKeyBundle { bundle, .. } = bob
        .expect("PreKeyBundle", |m| {
            matches!(m, ServerMessage::PreKeyBundle { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(bundle.prekeys.len(), 1);
    assert_eq!(
        (
            bundle.kyber_prekey_id,
            bundle.kyber_prekey.len(),
            bundle.kyber_prekey_signature.len()
        ),
        (1, MAX_KEM_KEY_BYTES, 64)
    );
    alice.expect("PreKeysLow", |m| matches!(m, ServerMessage::PreKeysLow { remaining } if *remaining == PREKEYS_LOW as u32)).await;

    // Below the mark: no second ask
    bob.send(&ClientMessage::RequestPreKeyBundle {
        target_user_id: alice_id,
    })
    .await;
    bob.expect("PreKeyBundle", |m| {
        matches!(m, ServerMessage::PreKeyBundle { .. })
    })
    .await;
    alice.send(&ClientMessage::Ping { timestamp: 1 }).await;
    let next = alice
        .expect("Pong or PreKeysLow", |m| {
            matches!(
                m,
                ServerMessage::Pong { .. } | ServerMessage::PreKeysLow { .. }
            )
        })
        .await;
    assert!(
        matches!(next, ServerMessage::Pong { .. }),
        "asked again: {next:?}"
    );
}

/// A Kyber key larger than Kyber1024 is refused at the door like any key.
#[test]
fn an_oversized_kyber_key_is_refused() {
    let b = PreKeyBundleData {
        kyber_prekey: vec![0u8; MAX_KEM_KEY_BYTES + 1],
        ..test_bundle(0)
    };
    assert!(!bundle_is_sane(&b));
    assert!(bundle_is_sane(&test_bundle(3)));
}

/// The budget for relaying keys belongs to the pair, not the sender: an
/// honest client hands a key to every member of every channel it shares
/// with them, which is a wide burst at many people and never a burst at
/// one. A single per-session budget could only be set wide enough for the
/// first or tight enough for the second — and set wide, a flood at one
/// member fills the queue their real keys have to arrive through.
#[tokio::test]
async fn keys_to_many_members_pass_while_a_flood_at_one_is_capped() {
    // A small server on purpose: the per-target burst is sized from how
    // many channels can exist here, and on a 50-channel one it is wider
    // than the per-frame control budget — which would then be the thing
    // this test measured.
    let state = Arc::new(ServerState::new(
        &legacy_config(),
        ServerSettings {
            max_channels: 4,
            ..ServerSettings::default()
        },
        Vec::new(),
        "test-admin-token".into(),
    ));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    let mut carol = connect(&state, "carol", lo).await; // user 3
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;
    carol
        .send(&ClientMessage::JoinChannel {
            channel_id,
            password: None,
        })
        .await;
    carol
        .expect("the text channel", text_joined(channel_id))
        .await;

    // Past one target's budget, aimed at Bob — and deliberately still
    // inside the per-frame control budget, so it is this limiter being
    // measured and not that one.
    let burst = state
        .sessions
        .get(&1)
        .map(|s| s.key_relay_burst as usize)
        .expect("alice has a session");
    let flood = burst + 5;
    for i in 0..flood {
        alice
            .send(&ClientMessage::DistributeSenderKey {
                channel_id,
                target_user_id: 2,
                distribution_message: vec![i as u8],
                message_type: 1,
            })
            .await;
    }
    // Carol's key is sent last and must still arrive: her budget is her
    // own, and the flood at Bob has not touched it.
    alice
        .send(&ClientMessage::DistributeSenderKey {
            channel_id,
            target_user_id: 3,
            distribution_message: vec![0xAA],
            message_type: 1,
        })
        .await;
    let got = carol
        .expect("SenderKeyReceived", |m| {
            matches!(m, ServerMessage::SenderKeyReceived { .. })
        })
        .await;
    assert!(matches!(
        got,
        ServerMessage::SenderKeyReceived { from_user_id: 1, distribution_message, .. }
            if distribution_message == vec![0xAA]
    ));

    // Bob got his burst and no more. Counted against a message that must
    // arrive after them rather than against a timeout.
    key_check(&mut alice, channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![7],
        })
        .await;
    let mut relayed = 0usize;
    loop {
        match bob.next().await {
            Some(ServerMessage::SenderKeyReceived { .. }) => relayed += 1,
            Some(ServerMessage::TextPost { .. }) => break,
            Some(_) => continue,
            None => panic!("connection closed"),
        }
    }
    assert!(
        relayed < flood && relayed <= burst + 2,
        "{relayed} of {flood} keys relayed at one member"
    );
    assert!(relayed > 0, "an honest key to a member must still pass");
}
