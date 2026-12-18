use voipc_protocol::codec::decode_client_msg;

use super::*;

/// The slow first connect (1.17): a guest's keys are made before dialing (`guest_keys`), kept
/// in its connection's Signal state, and its `Authenticate` carries the bundle it is handed,
/// with no key work of its own after the link is up. A second attempt (an older relay's
/// protocol) gets a fresh identity.
#[tokio::test]
async fn a_guest_signs_in_with_the_keys_made_before_dialing() {
    let signal = Arc::new(std::sync::Mutex::new(SignalState::default()));
    let bundle = guest_keys(&signal).await.unwrap();
    {
        let kept = signal.lock().unwrap();
        assert!(kept.initialized);
        let own = voipc_crypto::prekey::bundle(kept.stores.as_ref().unwrap()).unwrap();
        assert_eq!(
            own.identity_key, bundle.identity_key,
            "the stores' own keys"
        );
    }

    let (mut ours, mut relay) = tokio::io::duplex(1 << 20);
    send_guest_auth(&mut ours, "guest", PROTOCOL_VERSION, bundle.clone())
        .await
        .unwrap();
    let mut buf = BytesMut::new();
    let payload = loop {
        if let Some(payload) = try_decode_frame(&mut buf).unwrap() {
            break payload;
        }
        assert!(relay.read_buf(&mut buf).await.unwrap() > 0);
    };
    let ClientMessage::Authenticate {
        username,
        protocol_version,
        identity_key,
        prekey_bundle,
        account,
        ..
    } = decode_client_msg(&payload).unwrap()
    else {
        panic!("not an Authenticate");
    };
    assert_eq!(
        (username.as_str(), protocol_version),
        ("guest", PROTOCOL_VERSION)
    );
    assert!(account.is_none(), "a guest");
    assert_eq!(identity_key.as_ref(), Some(&bundle.identity_key));
    assert_eq!(
        serde_json::to_value(prekey_bundle.expect("the bundle")).unwrap(),
        serde_json::to_value(&bundle).unwrap(),
        "the bundle it was handed"
    );

    let again = guest_keys(&signal).await.unwrap();
    assert_ne!(again.identity_key, bundle.identity_key, "a fresh identity");
}
