//! Signing a connection in (`session/auth.rs`): the handshake, the name rules.

use super::*;

#[test]
fn names_refuse_invisible_and_reordering_characters() {
    let bad = |name: &str| name.chars().any(bad_name_char);
    assert!(bad("admin\u{200B}"), "zero-width space");
    assert!(bad("Luki\u{202E}0240#"), "RTL override");
    assert!(
        bad("\u{3164}"),
        "Hangul filler, a name that prints as nothing"
    );
    assert!(bad("tab\there"), "control characters, as before");
    for fine in [
        "Luki#0420",
        "Zoë",
        "Ærøskøbing",
        "名前",
        "Ελένη",
        "a b-c_d.e",
    ] {
        assert!(!bad(fine), "{fine} must pass");
    }
}

/// Drives `handle_connection` over an in-memory duplex without QUIC —
/// exactly how the session bridge feeds it.
#[tokio::test]
async fn authenticates_over_duplex() {
    let config = legacy_config();
    let state = Arc::new(ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ));
    let (mut client, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, sid_rx) = oneshot::channel();
    let mut handler = tokio::spawn(handle_connection(
        server,
        "test".into(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));

    let auth = ClientMessage::Authenticate {
        username: "web".into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    client
        .write_all(&encode_client_msg(&auth).unwrap())
        .await
        .unwrap();

    let mut buf = BytesMut::new();
    let mut replies = Vec::new();
    let read_replies = async {
        while replies.len() < 4 {
            let n = client.read_buf(&mut buf).await.unwrap();
            assert!(n > 0, "server closed the connection");
            while let Some(payload) = try_decode_frame(&mut buf).unwrap() {
                replies.push(decode_server_msg(&payload).unwrap());
            }
        }
    };
    tokio::time::timeout(HANG, read_replies)
        .await
        .expect("replies before the hang guard");

    let ServerMessage::Authenticated { session_id, .. } = replies[0] else {
        panic!("expected Authenticated, got {:?}", replies[0]);
    };
    // The group key's switch comes next, before anything another task sends (plan 1f.8)
    assert!(matches!(
        replies[1],
        ServerMessage::GroupKeys { on: false, .. }
    ));
    assert!(matches!(replies[2], ServerMessage::ChannelList { .. }));
    assert!(matches!(
        replies[3],
        ServerMessage::UserList { channel_id: 0, .. }
    ));
    assert_eq!(state.sessions.len(), 1);
    // The bridge learns the session id as soon as the session exists
    assert_eq!(sid_rx.await.unwrap(), session_id);

    // Dropping our end is what the bridge does on teardown: the handler
    // must see EOF and clean the session up.
    drop(client);
    tokio::time::timeout(HANG, &mut handler)
        .await
        .expect("handler exits after EOF")
        .unwrap();
    assert!(state.sessions.is_empty());
}

/// A name is unique together with its tag, not on its own: two people can
/// both be alice as long as their tags differ. The tag rides on top of the
/// 32 characters a name may have, and only a real tag does.
#[tokio::test]
async fn a_tag_lets_two_people_share_a_name() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let _first = connect(&state, "alice#0001", lo).await;
    let _second = connect(&state, "alice#0002", lo).await;
    let _longest = connect(&state, &format!("{}#1234", "x".repeat(32)), lo).await;

    assert!(refusal(&state, "ALICE#0001").await.contains("taken"));
    assert!(refusal(&state, &"x".repeat(33)).await.contains("1-32"));
    // Five digits are no tag, so all of it is the name
    assert!(refusal(&state, &format!("{}#12345", "x".repeat(32)))
        .await
        .contains("1-32"));
    assert!(refusal(&state, "#0001").await.contains("1-32"));
    // Characters, as it says: 17 Cyrillic letters are 34 bytes, and were refused (REL-4)
    let _long = connect(&state, &format!("{}#1234", "Ж".repeat(32)), lo).await;
    assert!(refusal(&state, &"Ж".repeat(33)).await.contains("1-32"));
}
