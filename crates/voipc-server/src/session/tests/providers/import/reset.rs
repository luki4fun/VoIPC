//! A reset asked for a placeholder answers as for any account (the decoy).

use super::*;

// ── Reset ──

async fn reset_ask(
    state: &Arc<ServerState>,
    name: &str,
) -> (Client, Vec<VaultBlob>, bool, [u8; 16]) {
    let mut c = open_account(state, name, AccountStart::Reset).await;
    let Some(ServerMessage::AuthStep(AuthStep::ResetChallenge {
        blobs,
        second_factor,
        relay_id,
        challenge,
    })) = c.next().await
    else {
        panic!("no challenge for {name}")
    };
    assert_eq!(challenge.len(), 32);
    (c, blobs, second_factor, relay_id)
}

#[tokio::test]
async fn reset_says_the_same_of_an_unopened_account_and_an_opened_one() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(
        &mut ann,
        run,
        vec![member(1001, "waits", &[]), member(1002, "opened", &[])],
    )
    .await;
    bans(&mut ann, run, &[1003]).await;
    come(&state, &subject, 1002, &["opened"]).await.unwrap();

    let (_a, real, no_codes, real_relay) = reset_ask(&state, "opened").await;
    assert!(!no_codes);
    for name in ["waits", "dc-1003"] {
        let (_b, decoy, second, relay_id) = reset_ask(&state, name).await;
        assert_eq!(decoy.len(), real.len());
        for (d, r) in decoy.iter().zip(&real) {
            assert_eq!(d.k, r.k, "same keys, in the same order");
            assert_eq!(d.v.len(), r.v.len(), "{}", d.k);
            assert_eq!(d.v[0], r.v[0], "{}", d.k);
            assert_eq!(d.version, r.version, "{}", d.k);
        }
        assert_eq!(relay_id, real_relay);
        // One in four says it has codes, whoever asks and however often
        let id = account(&state, name).await.id;
        assert_eq!(second, relay_of(&state).decoy_codes(id));
        let (item, slot) = (&decoy[0].v, &decoy[1].v);
        assert_eq!(slot[33..41], item[1..9], "one data key, as in a real vault");
        // ... and the real one's says that test is the right one
        assert_eq!(real[1].v[33..41], real[0].v[1..9]);
    }
}

/// So that "it has codes" does not mean "somebody opened it".
#[tokio::test]
async fn some_unopened_accounts_say_they_have_codes() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let relay = relay_of(&state);
    let with = (0..=255u8)
        .filter(|n| relay.decoy_codes(AccountId([*n; 16])))
        .count();
    assert!((32..=96).contains(&with), "{with} of 256");
}

/// A sign-in's first step says neither: a name nobody has, an account nobody has opened, and
/// one with a password are all asked for the login key.
#[tokio::test]
async fn a_sign_in_says_the_same_of_an_unopened_account_and_of_no_account() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "waits", &[])]).await;
    register_with(&state, "opened").await;
    for name in ["opened", "waits", "nobody"] {
        let mut c = open_account(&state, name, AccountStart::Login).await;
        let first = c.next().await;
        assert!(
            matches!(
                first,
                Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { .. }))
            ),
            "{name}: {first:?}"
        );
    }
    let wrong = sign_in_as(&state, "opened", "not the password").await;
    assert!(wrong.contains("Wrong"), "{wrong}");
    for name in ["waits", "nobody"] {
        assert_eq!(sign_in_as(&state, name, "not the password").await, wrong);
    }
}

/// What a sign-in with a wrong password is told.
async fn sign_in_as(state: &Arc<ServerState>, name: &str, password: &str) -> String {
    let method = Method::Password {
        password: zeroize::Zeroizing::new(password.into()),
    };
    let (mut m, first) = SignIn::start(name, method, PROTOCOL_VERSION, APP_VERSION);
    m.bind(Binding::Tls(TEST_BIND));
    drive(&mut open_raw(state, &first).await, &mut m)
        .await
        .unwrap_err()
}

#[tokio::test]
async fn the_decoy_is_stable_across_asks_and_a_restart() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(
        &mut ann,
        run,
        vec![member(1001, "waits", &[]), member(1002, "other", &[])],
    )
    .await;
    let (_a, first, _, _) = reset_ask(&state, "waits").await;
    let (_b, again, _, _) = reset_ask(&state, "waits").await;
    assert_eq!(
        first.iter().map(|b| &b.v).collect::<Vec<_>>(),
        again.iter().map(|b| &b.v).collect::<Vec<_>>()
    );
    // Another account's says nothing of it
    let (_c, other, _, _) = reset_ask(&state, "other").await;
    assert_ne!(first[1].v, other[1].v);
    // The same after a restart, on the same database
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    let store = relay_of(&state).store().clone();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let mut restarted = ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    restarted.accounts = Some(Arc::new(relay));
    let restarted = Arc::new(restarted);
    let (_d, after, _, _) = reset_ask(&restarted, "waits").await;
    assert_eq!(first[0].v, after[0].v);
    assert_eq!(first[1].v, after[1].v);
}

fn a_reset_answer() -> ClientMessage {
    ClientMessage::AuthContinue(AuthContinue::ResetBound {
        signature: vec![0; 64],
        key_signature: vec![0; 64],
        login_key: vec![0; 32],
        pass_slot: vec![0; 101],
        totp: None,
        recovery_code: None,
        web: false,
    })
}

#[tokio::test]
async fn any_answer_to_the_decoy_gets_the_wrong_key_text() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(
        &mut ann,
        run,
        vec![member(1001, "waits", &[]), member(1002, "opened", &[])],
    )
    .await;
    come(&state, &subject, 1002, &["opened"]).await.unwrap();
    let says = |c: Option<ServerMessage>| match c {
        Some(ServerMessage::AuthError { reason }) => reason,
        other => panic!("{other:?}"),
    };
    let (mut real, _, _, _) = reset_ask(&state, "opened").await;
    real.send(&a_reset_answer()).await;
    let wrong = says(real.next().await);
    let (mut decoy, _, _, _) = reset_ask(&state, "waits").await;
    decoy.send(&a_reset_answer()).await;
    assert_eq!(says(decoy.next().await), wrong, "the same words");
    // Anything else is not a reset
    let (mut decoy, _, _, _) = reset_ask(&state, "waits").await;
    decoy
        .send(&ClientMessage::AuthContinue(AuthContinue::Secret {
            auth_secret: SECRET.to_vec(),
        }))
        .await;
    assert_ne!(says(decoy.next().await), wrong);
}

/// Through the client's machine: any key reads as a wrong one, on both.
#[tokio::test]
async fn a_recovery_key_on_the_decoy_is_a_wrong_key_at_the_client() {
    use voipc_crypto::account::recovery_text;
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(
        &mut ann,
        run,
        vec![member(1001, "waits", &[]), member(1002, "opened", &[])],
    )
    .await;
    come(&state, &subject, 1002, &["opened"]).await.unwrap();
    let key = recovery_text(&[3; 32]);
    let real = reset_with(&state, "opened", &key, "a password", None).await;
    let decoy = reset_with(&state, "waits", &key, "a password", None).await;
    assert_eq!(decoy.as_ref().err(), real.as_ref().err());
    assert!(decoy.is_err());
}

#[tokio::test]
async fn a_real_account_still_resets_and_an_unknown_name_still_says_so() {
    use voipc_crypto::account::recovery_text;
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let key = voipc_crypto::account::recovery_parse(signed.recovery.as_ref().unwrap()).unwrap();
    drop(c);
    tokio::time::sleep(Duration::from_millis(100)).await;
    reset_with(
        &state,
        "dee",
        &recovery_text(&key),
        "a brand new password",
        None,
    )
    .await
    .unwrap();
    let mut nobody = open_account(&state, "nobody", AccountStart::Reset).await;
    let Some(ServerMessage::AuthError { reason }) = nobody.next().await else {
        panic!("a challenge for nobody")
    };
    assert_eq!(reason, "No account of that name.");
}
