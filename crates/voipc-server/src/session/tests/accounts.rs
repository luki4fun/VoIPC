//! Accounts on the relay: sign-up, sign-in, devices, keys, resets, the kept log's account side.

use super::*;

// ── Accounts ───────────────────────────────────────────────────────

/// Sends what an app's session asks, and feeds it the relay's answers, until one reaches
/// the page: that answer, what the page hears of it, and what the session did with it.
async fn through(
    c: &mut Client,
    session: &mut voipc_crypto::account_session::AccountSession,
    mut a: voipc_crypto::account_session::Actions,
) -> (
    AccountReply,
    serde_json::Value,
    voipc_crypto::account_session::Actions,
) {
    loop {
        for m in std::mem::take(&mut a.send) {
            c.send(&m).await;
        }
        let ServerMessage::Account(r) = c.expect("an answer", |m| reply(m).is_some()).await else {
            unreachable!()
        };
        a = session.on_reply(&r);
        if let Some((_, page)) = a.emit.iter().find(|(n, _)| *n == "account-reply") {
            let page = page.clone();
            return (r, page, a);
        }
    }
}

/// An account made before 1.12, whose password l4f holds as Argon2 of its secret, with a
/// real identity (the move to the login key is signed by it).
async fn legacy_account(state: &Arc<ServerState>, name: &str) -> voipc_crypto::IdentityKeyPair {
    let relay = state.accounts.as_ref().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    let code = relay
        .accounts
        .invite_create_as_host(&ctx, Some(name), 1)
        .await
        .unwrap();
    let form = l4f_accounts::service::InviteForm {
        code: &code,
        username: name,
        password: &l4f_accounts::util::b64u(&SECRET),
        email: None,
        display_name: None,
    };
    relay.accounts.register_invite(&ctx, form).await.unwrap();
    assert!(relay
        .accounts
        .hostkey(
            relay
                .store()
                .user_by_username(name)
                .await
                .unwrap()
                .unwrap()
                .id
        )
        .await
        .unwrap()
        .is_none());
    voipc_crypto::generate_identity_key_pair()
}

/// W3: the password never leaves the device. An account made before 1.12 signs in with
/// its secret once more, and its app moves it to the login key at once, signed by the
/// identity over this connection; from then on the key is the only password there is.
#[tokio::test]
async fn an_account_moves_to_its_login_key_once_after_a_sign_in_with_its_secret() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    let id = legacy_account(&state, "lex").await;
    let public = id.identity_key().serialize().to_vec();
    let key = test_key().public_key();
    let set = |id: &voipc_crypto::IdentityKeyPair, b: Binding, slot: Option<Vec<u8>>| {
        ClientMessage::Account(AccountRequest::LoginKeySet {
            login_key: key.to_vec(),
            identity_sig: voipc_crypto::account::login_key_proof(
                id,
                &relay_id,
                "lex",
                &key,
                slot.as_deref(),
                &b,
            ),
            pass_slot: slot,
            web: b.web(),
        })
    };
    let refused = |m: ServerMessage| match m {
        ServerMessage::Account(AccountReply::Error { request, reason }) => {
            assert_eq!(request, "LoginKeySet");
            reason
        }
        other => panic!("{other:?}"),
    };

    // The secret, one more time (the relay asks for nothing else of this account)
    let mut c = login(&state, "lex", &public, false).await;
    c.expect("signed in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
    let mut other = login(&state, "lex", &public, false).await;
    other
        .expect("signed in", |m| {
            matches!(
                m,
                ServerMessage::Authenticated {
                    account: Some(_),
                    ..
                }
            )
        })
        .await;
    c = login(&state, "lex", &public, false).await;
    c.expect("signed in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
    // A server between holds no identity, and its own connection
    c.send(&set(
        &voipc_crypto::generate_identity_key_pair(),
        Binding::Tls(TEST_BIND),
        None,
    ))
    .await;
    assert_eq!(
        refused(c.expect("refused", |m| reply(m).is_some()).await),
        crate::accounts::NOT_THIS_CONNECTION
    );
    // The account's own over another connection: what an app passed on by a server in
    // between sends. Named so, the app tells its person (rc.2 device run)
    c.send(&set(&id, Binding::Tls([0x77; 32]), None)).await;
    assert_eq!(
        refused(c.expect("refused", |m| reply(m).is_some()).await),
        voipc_crypto::bind::NOT_THIS_CONNECTION
    );
    // The account's own, over this connection
    c.send(&set(&id, Binding::Tls(TEST_BIND), None)).await;
    let r = c.expect("saved", |m| reply(m).is_some()).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::LoginKeySaved)),
        "{r:?}"
    );
    // Once per sign-in with the secret
    c.send(&set(&id, Binding::Tls(TEST_BIND), None)).await;
    assert!(refused(c.expect("refused", |m| reply(m).is_some()).await).contains("password first"));

    // The secret opens nothing now, and the key does
    let mut old = open_account(&state, "lex", AccountStart::Login).await;
    let Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { .. })) = old.next().await else {
        panic!("the relay still asks for the secret")
    };
    old.send(&ClientMessage::AuthContinue(AuthContinue::Secret {
        auth_secret: SECRET.to_vec(),
    }))
    .await;
    assert!(matches!(
        old.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    let mut keyed = login(&state, "lex", &public, false).await;
    keyed
        .expect("signed in with the key", |m| {
            matches!(
                m,
                ServerMessage::Authenticated {
                    account: Some(_),
                    ..
                }
            )
        })
        .await;
    // A key sign-in moves nothing: it never held the secret
    keyed.send(&set(&id, Binding::Tls(TEST_BIND), None)).await;
    assert!(
        refused(keyed.expect("refused", |m| reply(m).is_some()).await).contains("password first")
    );
    drop(other);
}

/// A direct conversation's new key, put while its writer goes by a pseudonym, tells the other
/// party nothing at that moment: the news would tie the alias writing to them to the account
/// (pseudonym review, 1.7). The key is kept as ever.
#[tokio::test]
async fn a_direct_key_put_under_a_pseudonym_tells_the_other_party_nothing_then() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut a, ai) = register(&state, "amy").await;
    let (mut b, bi) = register(&state, "ben").await;
    let conv = voipc_protocol::conv::dm_conv(&ai.id, &bi.id);
    let put = |epoch: u32| {
        ClientMessage::Account(AccountRequest::EpochPut {
            conv: conv.clone(),
            epoch,
            wraps: vec![
                voipc_protocol::messages::WrapIn {
                    recipient: ai.id,
                    wrapped: vec![1; 64],
                },
                voipc_protocol::messages::WrapIn {
                    recipient: bi.id,
                    wrapped: vec![2; 64],
                },
            ],
        })
    };
    let news = async |b: &mut Client| loop {
        match tokio::time::timeout(Duration::from_millis(300), b.next()).await {
            Ok(Some(ServerMessage::Account(AccountReply::LogNews { .. }))) => return true,
            Ok(Some(_)) => continue,
            _ => return false,
        }
    };
    // The control: as herself, he hears at once
    a.send(&put(1)).await;
    let r = a.expect("stored", |m| reply(m).is_some()).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::EpochStored { .. })),
        "{r:?}"
    );
    assert!(news(&mut b).await);

    // Under a pseudonym in an anonymous channel she is in
    let uid = state
        .sessions
        .get(&*state.account_sessions.get(&ai.id).unwrap())
        .unwrap()
        .user_id;
    {
        let mut channels = state.channels.write().await;
        let lobby = channels.get_mut(&0).unwrap();
        lobby.info.anonymous = true;
        lobby.members.insert(uid);
        lobby.pseudonyms.insert(uid, "Quiet Fox".into());
    }
    assert!(state.names_of(uid).await.1.is_some());
    a.send(&put(2)).await;
    let r = a.expect("stored", |m| reply(m).is_some()).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::EpochStored { .. })),
        "{r:?}"
    );
    assert!(
        !news(&mut b).await,
        "nothing told while she goes by the alias"
    );
}

/// The 1.12 gap: an account that signs in only by a remembered device or a provider never
/// gave its password's secret at a sign-in. A request that proves it the old way (a relay
/// that said `NOT_KEYED`) lets it move, once; a wrong one does not.
#[tokio::test]
async fn a_password_proven_again_moves_an_account_that_signed_in_another_way() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let id = legacy_account(&state, "ivy").await;
    let public = id.identity_key().serialize().to_vec();
    let key = test_key().public_key();
    let set = ClientMessage::Account(AccountRequest::LoginKeySet {
        login_key: key.to_vec(),
        identity_sig: voipc_crypto::account::login_key_proof(
            &id,
            &relay.relay_id,
            "ivy",
            &key,
            None,
            &Binding::Tls(TEST_BIND),
        ),
        pass_slot: None,
        web: false,
    });
    let again = |secret: &[u8]| {
        ClientMessage::Account(AccountRequest::RecoveryKeyNew {
            secret: secret.to_vec(),
            recovery_slot: vec![1; 101],
            reset_key: vec![2; 32],
            totp: None,
            recovery_code: None,
        })
    };
    let answer = |m: ServerMessage| match m {
        ServerMessage::Account(r) => r,
        other => panic!("{other:?}"),
    };
    let mut c = login(&state, "ivy", &public, false).await;
    c.expect("signed in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
    // As after a sign-in by a remembered device or a provider: no secret on this connection
    let account = relay
        .store()
        .user_by_username("ivy")
        .await
        .unwrap()
        .unwrap()
        .id;
    let sid = *state.account_sessions.get(&account.0).unwrap();
    state
        .sessions
        .get_mut(&sid)
        .unwrap()
        .account
        .as_mut()
        .unwrap()
        .by_secret = false;
    let password_first = |r: AccountReply| {
        matches!(r, AccountReply::Error { ref request, ref reason }
            if request == "LoginKeySet" && reason.contains("password first"))
    };

    // The control: nothing proven, no move
    c.send(&set).await;
    assert!(password_first(answer(
        c.expect("refused", |m| reply(m).is_some()).await
    )));
    // A wrong password proves nothing
    c.send(&again(&[9; 32])).await;
    let r = answer(c.expect("refused", |m| reply(m).is_some()).await);
    assert!(
        matches!(&r, AccountReply::Error { request, .. } if request == "RecoveryKeyNew"),
        "{r:?}"
    );
    c.send(&set).await;
    assert!(password_first(answer(
        c.expect("refused", |m| reply(m).is_some()).await
    )));
    assert!(relay.accounts.hostkey(account).await.unwrap().is_none());

    // The right one, and the move right behind it
    c.send(&again(&SECRET)).await;
    c.expect("its answer", |m| reply(m).is_some()).await;
    c.send(&set).await;
    let r = answer(c.expect("saved", |m| reply(m).is_some()).await);
    assert!(matches!(r, AccountReply::LoginKeySaved), "{r:?}");
    assert_eq!(relay.accounts.hostkey(account).await.unwrap(), Some(key));
}

/// W3, end to end with the app's own code: an account whose password l4f holds as Argon2
/// signs in with its secret, its session moves it to the login key at once, and the next
/// sign-in is by the key.
#[tokio::test]
async fn an_apps_first_sign_in_at_22_moves_its_account_to_the_login_key() {
    use voipc_crypto::account::{derive, stretch, LoginKey, Method, SignIn};
    use voipc_crypto::account_session::AccountSession;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, _, signed) = register_with(&state, "moe").await;
    let relay = state.accounts.as_ref().unwrap();
    let id = relay
        .store()
        .user_by_username("moe")
        .await
        .unwrap()
        .unwrap()
        .id;
    // As before 1.12: the password's secret, under Argon2
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    let secret = derive("correct horse battery", &signed.relay_id, "moe").auth_secret;
    relay
        .accounts
        .password_set_as_host(&ctx, id, &l4f_accounts::util::b64u(&secret))
        .await
        .unwrap();
    assert!(relay.accounts.hostkey(id).await.unwrap().is_none());

    let (mut m, first) = SignIn::start(
        "moe",
        Method::Password {
            password: zeroize::Zeroizing::new("correct horse battery".into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    let info = drive(&mut c, &mut m).await.unwrap();
    let signed = m.finish().unwrap();
    assert!(signed.login_key.is_some() && !signed.keyed);
    let (mut session, _) = AccountSession::start(
        signed,
        &info,
        Default::default(),
        false,
        true,
        PROTOCOL_VERSION,
    );
    let a = session.after_connect();
    assert!(a.send.iter().any(|m| matches!(
        m,
        ClientMessage::Account(AccountRequest::LoginKeySet {
            pass_slot: None,
            ..
        })
    )));
    for m in a.send {
        c.send(&m).await;
    }
    c.expect("saved", |m| {
        matches!(m, ServerMessage::Account(AccountReply::LoginKeySaved))
    })
    .await;
    let key = LoginKey::from_master(&stretch("correct horse battery", &relay.relay_id, "moe"));
    assert_eq!(
        relay.accounts.hostkey(id).await.unwrap(),
        Some(key.public_key())
    );
    // The next sign-in is by the key, and opens the same vault
    let again = password_sign_in(&state, "moe", "correct horse battery")
        .await
        .unwrap();
    assert!(again.keyed && again.login_key.is_none());
}

/// W3 and W1-24: the login key's answer is bound to the connection. A browser's says it
/// is one, and an app never makes that shape.
#[tokio::test]
async fn a_login_key_answer_holds_only_on_its_own_connection() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    let (_c, _) = register(&state, "kay").await;
    for (b, holds) in [
        (Binding::Tls([0x77; 32]), false),
        (Binding::Tls(TEST_BIND), true),
        (Binding::Web, true),
    ] {
        let mut c = open_account(&state, "kay", AccountStart::Login).await;
        let Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { challenge, .. })) =
            c.next().await
        else {
            panic!("no key challenge")
        };
        c.send(&ClientMessage::AuthContinue(AuthContinue::KeySig {
            signature: test_key().sign(&relay_id, "kay", &challenge, &b),
            web: b.web(),
        }))
        .await;
        c.send(&keys(&IDENTITY, false)).await;
        let m = c
            .expect("an end", |m| {
                matches!(
                    m,
                    ServerMessage::Authenticated { .. } | ServerMessage::AuthError { .. }
                )
            })
            .await;
        assert_eq!(
            matches!(m, ServerMessage::Authenticated { .. }),
            holds,
            "{b:?}: {m:?}"
        );
    }
    // The 21 shapes are refused at 22: no secret, no unbound sign-up
    let mut c = open_account(&state, "kay", AccountStart::Login).await;
    c.next().await;
    c.send(&ClientMessage::AuthContinue(AuthContinue::Secret {
        auth_secret: SECRET.to_vec(),
    }))
    .await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    let mut c = open_account(&state, "kim", AccountStart::Register { invite: None }).await;
    let Some(ServerMessage::AuthStep(AuthStep::Salt { pow: Some(pow), .. })) = c.next().await
    else {
        panic!("a puzzle")
    };
    c.send(&ClientMessage::AuthContinue(AuthContinue::Register {
        auth_secret: SECRET.to_vec(),
        altcha: solve(&pow.altcha),
        ts: pow.ts,
        vault: vec![reset_slot()],
    }))
    .await;
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("signed up with a secret")
    };
    assert!(reason.contains("unexpected"), "{reason}");
}

#[tokio::test]
async fn an_account_signs_up_and_signs_in_with_its_vault_and_identity() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (alice, info) = register(&state, "alice").await;
    assert_eq!(info.name, "alice");
    assert!(info.scopes.is_empty() && !info.needs_2fa && !info.totp_enabled);
    let session = state.sessions.iter().next().unwrap();
    assert_eq!(session.username, "alice", "an account's name is bare");
    assert!(session.account.is_some());
    drop(session);
    drop(alice);

    // Signing in again: the vault comes back, the identity must match.
    let mut c = login(&state, "Alice", &IDENTITY, false).await;
    let ServerMessage::AuthStep(AuthStep::Vault { blobs }) = c
        .expect("Vault", |m| matches!(m, ServerMessage::AuthStep(_)))
        .await
    else {
        unreachable!()
    };
    assert_eq!(
        (blobs[0].k.as_str(), blobs[0].v.as_slice()),
        ("slot.hkdf", &[1, 2, 3][..])
    );
    c.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;

    let mut other = login(&state, "alice", &[6; 33], false).await;
    let ServerMessage::AuthError { reason } = other
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("identity"), "{reason}");
    let mut reset = login(&state, "alice", &[6; 33], true).await;
    reset
        .expect("Authenticated", |m| {
            matches!(
                m,
                ServerMessage::Authenticated {
                    account: Some(_),
                    ..
                }
            )
        })
        .await;
    assert_eq!(
        state
            .accounts
            .as_ref()
            .unwrap()
            .identity(l4f_accounts::model::AccountId(info.id))
            .await
            .unwrap(),
        Some(vec![6; 33])
    );

    // Another password is another key
    let mut wrong = open_account(&state, "alice", AccountStart::Login).await;
    let Some(ServerMessage::AuthStep(AuthStep::KeyChallenge {
        challenge,
        relay_id,
    })) = wrong.next().await
    else {
        panic!("a keyed account is asked for its key")
    };
    wrong
        .send(&ClientMessage::AuthContinue(AuthContinue::KeySig {
            signature: voipc_crypto::account::LoginKey::from_master(&[8; 32]).sign(
                &relay_id,
                "alice",
                &challenge,
                &Binding::Tls(TEST_BIND),
            ),
            web: false,
        }))
        .await;
    assert!(
        matches!(wrong.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("Wrong"))
    );
}

#[tokio::test]
async fn a_second_sign_in_takes_over_and_the_first_is_told_not_to_return() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut first, _) = register(&state, "bob").await;
    let mut second = login(&state, "bob", &IDENTITY, false).await;
    second
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await;
    let ServerMessage::Disconnected { reason } = first
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("another device"), "{reason}");
    // News about the new session may still be on its way to the old one.
    while first.next().await.is_some() {}
    first.assert_closed().await;
    // The old session's cleanup must not take the name or the account from the new one.
    assert_eq!(state.sessions.len(), 1);
    let sid = *state.username_to_session.get("bob").unwrap();
    assert!(state.sessions.contains_key(&sid));
    assert_eq!(
        state.account_sessions.iter().next().map(|e| *e.value()),
        Some(sid)
    );
}

/// What the app's own reconnect hears while another device of the account is signed in.
const IN_USE: &str = "You are signed in on another device.";

/// Remembers another device of the account on `c`, whose sign-in was a moment ago.
async fn remember_on(c: &mut Client, relay_id: [u8; 16]) -> voipc_crypto::account::DeviceKey {
    let (enrol, ask) = voipc_crypto::account::DeviceEnrol::start(relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).unwrap()).await;
    let added = c.expect("added", |m| reply(m).is_some()).await;
    assert!(matches!(
        added,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));
    enrol.key
}

/// Signs in with a device's key; `auto`: as the app's reconnect does with nobody asking. The
/// open connection, or the refusal.
async fn by_device(
    state: &Arc<ServerState>,
    signed: &voipc_crypto::account::SignedIn,
    key: &voipc_crypto::account::DeviceKey,
    auto: bool,
) -> Result<Client, String> {
    use voipc_crypto::account::{sign_in_version, DeviceKey, Method, SignIn};
    let method = Method::Device {
        key: DeviceKey::from_parts(key.device_id, key.pkcs8().to_vec()).unwrap(),
        relay_id: signed.relay_id,
        dek: signed.vault.dek(),
    };
    let version = sign_in_version(APP_VERSION, auto);
    let (mut m, first) = SignIn::start(&signed.name, method, PROTOCOL_VERSION, &version);
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    drive(&mut c, &mut m).await?;
    Ok(c)
}

/// REG-1, DEV-1: the device in use wins. An app that comes back by itself is refused while
/// the account is live on another device, and nothing of that session is touched. A person
/// signing in by hand takes over as before, and so does the same device's own reconnect.
#[tokio::test]
async fn a_reconnect_by_itself_does_not_take_the_account_from_another_device() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut phone, info, signed) = register_with(&state, "bea").await;
    // Signed in with the password, its key not added yet: nobody says it is the PC
    let pc_key = remember_on(&mut phone, signed.relay_id).await;
    let phone_key = remember_on(&mut phone, signed.relay_id).await;
    let live = || *state.account_sessions.get(&info.id).unwrap();
    let on_phone = live();
    let refused = by_device(&state, &signed, &pc_key, true).await;
    assert_eq!(refused.err().as_deref(), Some(IN_USE));
    assert_eq!(live(), on_phone, "the phone keeps the account");
    settled(&mut phone).await;

    // The phone's link died and the relay has not noticed: its own reconnect takes over, by
    // the key its password session added
    let mut back = by_device(&state, &signed, &phone_key, true)
        .await
        .expect("the same device");
    assert_ne!(live(), on_phone);
    let ua = |s: &crate::state::UserSession| s.account.as_ref().unwrap().info.ua.clone();
    let ua = ua(state.sessions.get(&live()).unwrap().value());
    assert!(ua.ends_with(APP_VERSION), "the mark goes no further: {ua}");
    let refused = by_device(&state, &signed, &pc_key, true).await;
    assert_eq!(refused.err().as_deref(), Some(IN_USE));

    // Somebody at the PC: by hand it takes over, and the phone's reconnect waits in turn
    let mut pc = by_device(&state, &signed, &pc_key, false).await.unwrap();
    let ServerMessage::Disconnected { reason } = back
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(reason, "signed in on another device");
    let refused = by_device(&state, &signed, &phone_key, true).await;
    assert_eq!(refused.err().as_deref(), Some(IN_USE));
    settled(&mut pc).await;

    // Until the PC is gone
    drop(pc);
    tokio::time::timeout(HANG, async {
        while state.account_sessions.contains_key(&info.id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the PC's session ended");
    by_device(&state, &signed, &phone_key, true)
        .await
        .expect("nobody else is signed in");
}

/// Both come back by themselves at once, as after a restart of the relay: one gets in and
/// stays, the other hears why it waits. Neither puts the other out.
#[tokio::test]
async fn of_two_devices_that_come_back_at_once_one_gets_in_and_stays() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info, signed) = register_with(&state, "bob").await;
    let one = remember_on(&mut c, signed.relay_id).await;
    let two = remember_on(&mut c, signed.relay_id).await;
    for _ in 0..5 {
        drop(c);
        tokio::time::timeout(HANG, async {
            while state.account_sessions.contains_key(&info.id) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("nobody signed in");
        let both = tokio::join!(
            by_device(&state, &signed, &one, true),
            by_device(&state, &signed, &two, true),
        );
        let (mut won, lost) = match both {
            (Ok(won), Err(lost)) | (Err(lost), Ok(won)) => (won, lost),
            (a, b) => panic!("in: {}, {}", a.is_ok(), b.is_ok()),
        };
        assert_eq!(lost, IN_USE);
        settled(&mut won).await;
        assert_eq!(state.sessions.len(), 1);
        c = won;
    }
}

#[tokio::test]
async fn guests_need_a_tag_and_cannot_take_an_accounts_name() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_carol, _) = register(&state, "carol").await;
    assert!(refusal(&state, "dave").await.contains("#tag"));
    assert!(refusal(&state, "Carol#1234")
        .await
        .contains("belongs to an account"));
    // S-014: a look-alike in another script is no account's name, and
    // would pass for one; a name in another script that looks like no
    // account is anybody's to take
    assert!(refusal(&state, "\u{441}arol#1234")
        .await
        .contains("looks like"));
    assert!(refusal(&state, "c\u{430}rol#1234")
        .await
        .contains("looks like"));
    // W1-30: the move's names, refused alike whether such an account is here or not, so
    // the answer does not say which Discord ids were banned there; sign-up keeps them too
    for name in ["dc-1003#1234", "DC-5#1234", "d\u{441}-5#1234"] {
        let why = refusal(&state, name).await;
        assert!(why.contains("moved from Discord"), "{name}: {why}");
    }
    // Drawn alike, or an account's name with a mark after it
    for name in [
        "Caro\u{406}#1234",
        "caroI#1234",
        "carol.#1234",
        "_carol_#1234",
    ] {
        let why = refusal(&state, name).await;
        assert!(why.contains("looks like"), "{name}: {why}");
    }
    // Names people trust: no account may have one either
    for name in ["Admin#1234", "m0derator#1234", "support!#1234"] {
        let why = refusal(&state, name).await;
        assert!(why.contains("staff"), "{name}: {why}");
    }
    connect(&state, "Modest#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    let mut c = open_account(&state, "dc-77", AccountStart::Register { invite: None }).await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("moved from Discord"))
    );
    connect(&state, "dc-cat#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    connect(&state, "J\u{fc}rgen#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    connect(
        &state,
        "\u{43c}\u{430}\u{448}\u{430}#1234",
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    )
    .await;
    let mut guest = connect(&state, "dave#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    guest
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    let ServerMessage::AdminError { reason } = guest
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(
        reason.contains("account"),
        "a guest cannot claim admin with the token: {reason}"
    );

    let (required, _db_required) =
        relay_state(AccountsMode::Required, RegistrationMode::Invite).await;
    let mut g = open(&required, "erin#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    assert!(matches!(
        g.next().await,
        Some(ServerMessage::AuthStep(AuthStep::AccountRequired {
            registration: Registration::Invite
        }))
    ));
    g.assert_closed().await;
}

#[tokio::test]
async fn invites_are_the_way_in_when_sign_up_is_not_open() {
    use sha2::Digest;
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Invite).await;
    let mut c = open_account(&state, "frank", AccountStart::Register { invite: None }).await;
    assert!(
        matches!(c.next().await, Some(ServerMessage::AuthError { reason }) if reason.contains("invite"))
    );

    let raw = [3u8; 16];
    let hash: [u8; 32] = sha2::Sha256::digest(raw).into();
    let relay = state.accounts.as_ref().unwrap();
    relay
        .store()
        .insert_invite(&hash, None, Some("frank"), l4f_accounts::util::now() + 3600)
        .await
        .unwrap();
    let code = l4f_accounts::util::b64u(&raw);
    let mut c = open_account(
        &state,
        "frank",
        AccountStart::Register { invite: Some(code) },
    )
    .await;
    assert!(
        matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::Salt { pow: None, .. }))
        ),
        "no proof of work with an invite"
    );
    c.send(&ClientMessage::AuthContinue(AuthContinue::RegisterKey {
        login_key: test_key().public_key().to_vec(),
        altcha: String::new(),
        ts: String::new(),
        vault: vec![reset_slot()],
    }))
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    c.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
}

#[tokio::test]
async fn the_admin_token_makes_the_first_admin_whose_rights_wait_for_codes() {
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut gina, _) = register(&state, "gina").await;
    gina.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let ServerMessage::Account(AccountReply::Info(info)) =
        gina.expect("Info", |m| reply(m).is_some()).await
    else {
        panic!("the new admin is told what changed")
    };
    assert!(
        info.needs_2fa && info.scopes.is_empty(),
        "admin rights wait for a second factor: {info:?}"
    );
    assert!(!state.can(
        *state.username_to_session.get("gina").unwrap(),
        crate::accounts::Powers::KICK
    ));

    let secret = totp_on(&mut gina).await;
    let ServerMessage::Account(AccountReply::Info(info)) = gina
        .expect("Info", |m| {
            matches!(m, ServerMessage::Account(AccountReply::Info(_)))
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(info.scopes, ["*"]);
    gina.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;

    // The token is spent once an admin exists.
    let (mut hank, _) = register(&state, "hank").await;
    hank.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    let ServerMessage::AdminError { reason } = hank
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("already"), "{reason}");

    // A new device: password, then a code; a wrong code asks again.
    let mut c = open_account(&state, "gina", AccountStart::Login).await;
    password_answer(&mut c, &state, "gina").await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::NeedTotp))
    ));
    c.send(&ClientMessage::AuthContinue(AuthContinue::Totp {
        code: "000000".into(),
    }))
    .await;
    assert!(
        matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::NeedTotp))
        ),
        "a wrong code asks again"
    );
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    c.send(&ClientMessage::AuthContinue(AuthContinue::Totp { code }))
        .await;
    c.expect("Vault", |m| {
        matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
    })
    .await;
    c.send(&keys(&IDENTITY, false)).await;
    let ServerMessage::Authenticated {
        account: Some(info),
        ..
    } = c
        .expect("Authenticated", |m| {
            matches!(m, ServerMessage::Authenticated { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(info.scopes, ["*"]);
    let sid = *state.username_to_session.get("gina").unwrap();
    assert!(state.is_admin(sid) && state.can(sid, crate::accounts::Powers::KICK));
    // The app shows its admin controls only on AdminStatus: a later
    // sign-in needs it as much as the first.
    let uid = state.sessions.get(&sid).unwrap().user_id;
    c.expect(
        "AdminStatus",
        |m| matches!(m, ServerMessage::AdminStatus { user_id, is_admin: true } if *user_id == uid),
    )
    .await;
}

#[tokio::test]
async fn a_remembered_device_signs_in_alone_and_its_signature_does_not_replay() {
    use ring::signature::KeyPair;
    let (state, _db_state) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay_id = state.accounts.as_ref().unwrap().relay_id;
    let (mut ivy, _) = register(&state, "ivy").await;
    let pkcs8 =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let key = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let device_id = vec![0x42u8; 16];
    let origin = format!("voipc://{}", hex::encode(relay_id));
    let sign = |challenge: &str| {
        let msg = l4f_accounts::verify::devkey::message(
            &origin,
            &device_id,
            &l4f_accounts::challenge::challenge_bytes(challenge),
        );
        key.sign(&msg).as_ref().to_vec()
    };
    let device = voipc_crypto::account::DeviceKey::from_parts(
        device_id.clone().try_into().unwrap(),
        pkcs8.as_ref().to_vec(),
    )
    .unwrap();
    // l4f's signature, and the device key over this connection (22)
    let answer = |challenge: &str, b: Binding| {
        ClientMessage::AuthContinue(AuthContinue::DeviceSigBound {
            signature: sign(challenge),
            bind: device.sign_bound(&relay_id, challenge, &b),
            web: b.web(),
        })
    };
    ivy.send(&ClientMessage::Account(AccountRequest::DeviceChallenge))
        .await;
    let ServerMessage::Account(AccountReply::DeviceChallenge { challenge }) =
        ivy.expect("challenge", |m| reply(m).is_some()).await
    else {
        panic!("a fresh sign-in may remember its device")
    };
    let signature = sign(&challenge);
    ivy.send(&ClientMessage::Account(AccountRequest::DeviceAdd {
        device_id: device_id.clone(),
        public_key: key.public_key().as_ref().to_vec(),
        signature,
    }))
    .await;
    assert!(matches!(
        ivy.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));

    let mut d = open_account(
        &state,
        "ivy",
        AccountStart::DeviceKey {
            device_id: device_id.clone(),
        },
    )
    .await;
    let Some(ServerMessage::AuthStep(AuthStep::DeviceChallenge {
        challenge,
        relay_id: rid,
    })) = d.next().await
    else {
        panic!("a device challenge")
    };
    assert_eq!(rid, relay_id);
    let first = answer(&challenge, Binding::Tls(TEST_BIND));
    d.send(&first).await;
    d.expect("Vault", |m| {
        matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
    })
    .await;
    d.send(&keys(&IDENTITY, false)).await;
    d.expect("Authenticated", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;

    // The same signature on another connection: another challenge, another nonce.
    let mut replay = open_account(
        &state,
        "ivy",
        AccountStart::DeviceKey {
            device_id: device_id.clone(),
        },
    )
    .await;
    replay.next().await;
    replay.send(&first).await;
    assert!(
        matches!(replay.next().await, Some(ServerMessage::AuthError { .. })),
        "a replayed signature is refused"
    );

    // W1-24: what a server between the app and this relay holds. Each with l4f's signature
    // right for this challenge, so only the binding stops it.
    let forwarded = [
        // The app's end of a forwarder's connection has another exporter
        answer("", Binding::Tls([0x77; 32])),
        // The unbound shape, as a 21 relay takes it
        ClientMessage::AuthContinue(AuthContinue::DeviceSig {
            signature: Vec::new(),
        }),
    ];
    for (i, msg) in forwarded.into_iter().enumerate() {
        let mut c = open_account(
            &state,
            "ivy",
            AccountStart::DeviceKey {
                device_id: device_id.clone(),
            },
        )
        .await;
        let Some(ServerMessage::AuthStep(AuthStep::DeviceChallenge { challenge, .. })) =
            c.next().await
        else {
            panic!("a device challenge")
        };
        let msg = match msg {
            ClientMessage::AuthContinue(AuthContinue::DeviceSigBound { .. }) => {
                answer(&challenge, Binding::Tls([0x77; 32]))
            }
            _ => ClientMessage::AuthContinue(AuthContinue::DeviceSig {
                signature: sign(&challenge),
            }),
        };
        c.send(&msg).await;
        let Some(ServerMessage::AuthError { reason }) = c.next().await else {
            panic!("case {i}: a forwarded answer signed in")
        };
        if i == 0 {
            assert_eq!(reason, crate::accounts::NOT_THIS_CONNECTION);
        }
    }

    // H1-14: a remembered device alone cannot replace the identity every
    // contact pinned; that takes the password
    let mut reset = open_account(
        &state,
        "ivy",
        AccountStart::DeviceKey {
            device_id: device_id.clone(),
        },
    )
    .await;
    let Some(ServerMessage::AuthStep(AuthStep::DeviceChallenge { challenge, .. })) =
        reset.next().await
    else {
        panic!("a device challenge")
    };
    reset
        .send(&answer(&challenge, Binding::Tls(TEST_BIND)))
        .await;
    reset
        .expect("Vault", |m| {
            matches!(m, ServerMessage::AuthStep(AuthStep::Vault { .. }))
        })
        .await;
    reset.send(&keys(&[7u8; 33], true)).await;
    let Some(ServerMessage::AuthError { reason }) = reset.next().await else {
        panic!("the reset went through")
    };
    assert!(reason.contains("password"), "{reason}");
}

/// A 0.12 app (protocol 11) reads only `AuthError`, and stops
/// reconnecting on its words.
#[tokio::test]
async fn a_pre_1_0_client_is_told_to_update() {
    #[derive(serde::Serialize)]
    enum Old {
        Authenticate {
            username: String,
            protocol_version: u32,
            app_version: String,
            identity_key: Option<Vec<u8>>,
            prekey_bundle: Option<PreKeyBundleData>,
        },
    }
    let state = admin_state();
    let (mut stream, server) = tokio::io::duplex(65536);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        "old".into(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let payload = postcard::to_allocvec(&Old::Authenticate {
        username: "old".into(),
        protocol_version: FIRST_STRUCTURED_REFUSAL - 1,
        app_version: "0.12.0".into(),
        identity_key: None,
        prekey_bundle: None,
    })
    .unwrap();
    stream
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await
        .unwrap();
    stream.write_all(&payload).await.unwrap();
    let mut c = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("an old client hears why")
    };
    // The words a 0.12 client stops reconnecting on (connect.ts)
    assert!(
        reason.contains("version mismatch") && reason.contains("please update your app"),
        "{reason}"
    );
}

/// Protocol match only: another app version on the same protocol is in.
#[tokio::test]
async fn another_app_version_on_the_same_protocol_is_admitted() {
    let state = admin_state();
    let first = ClientMessage::Authenticate {
        username: "newer-patch".into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: "1.0.7".into(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    let mut c = open_raw(&state, &first).await;
    c.expect("Authenticated", |m| {
        matches!(m, ServerMessage::Authenticated { .. })
    })
    .await;
}

/// A 1.x app one protocol behind (12, the first that reads `Refused`)
/// hears that it is the one to update.
#[tokio::test]
async fn a_client_one_protocol_behind_is_told_to_update() {
    let state = admin_state();
    let first = ClientMessage::Authenticate {
        username: "older".into(),
        protocol_version: PROTOCOL_VERSION - 1,
        app_version: "1.2.0".into(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    let mut c = open_raw(&state, &first).await;
    let Some(ServerMessage::Refused {
        code,
        server_protocol,
        text,
        ..
    }) = c.next().await
    else {
        panic!("not refused")
    };
    assert_eq!((code, server_protocol), (REFUSED_VERSION, PROTOCOL_VERSION));
    assert!(
        text.contains("version mismatch") && text.contains("please update your app"),
        "{text}"
    );
}

/// A newer client hears, in a form it can read, that the server is the
/// one behind.
#[tokio::test]
async fn a_newer_client_is_told_the_server_needs_an_update() {
    let state = admin_state();
    let first = ClientMessage::Authenticate {
        username: "future".into(),
        protocol_version: PROTOCOL_VERSION + 1,
        app_version: "1.1.0".into(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    };
    let mut c = open_raw(&state, &first).await;
    let Some(ServerMessage::Refused {
        code,
        server_protocol,
        server_version,
        text,
    }) = c.next().await
    else {
        panic!("not refused")
    };
    assert_eq!(
        (code, server_protocol, server_version.as_str()),
        (REFUSED_VERSION, PROTOCOL_VERSION, APP_VERSION)
    );
    assert!(
        text.contains("version mismatch") && text.contains("the server needs an update"),
        "{text}"
    );
}

/// A guest whose stream holds next to nothing, so that as soon as it stops reading
/// the relay's writer stalls and everything queues up.
async fn slow_reader(state: &Arc<ServerState>, name: &str) -> Client {
    let (stream, server) = tokio::io::duplex(256);
    let (media_tx, _media_rx) = mpsc::channel(8);
    let (sid_tx, _sid_rx) = oneshot::channel();
    let handler = tokio::spawn(handle_connection(
        server,
        name.into(),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        media_tx,
        sid_tx,
        state.clone(),
        Some(TEST_BIND),
    ));
    let mut c = Client {
        stream,
        handler,
        buf: BytesMut::new(),
    };
    c.send(&ClientMessage::Authenticate {
        username: name.into(),
        protocol_version: PROTOCOL_VERSION,
        app_version: APP_VERSION.to_string(),
        identity_key: None,
        prekey_bundle: None,
        account: None,
    })
    .await;
    // The whole first burst, up to the list of the channel everybody starts in
    c.expect("General's list", |m| {
        matches!(m, ServerMessage::UserList { channel_id: 0, .. })
    })
    .await;
    c
}

/// Everybody joining at once, seen by someone whose writer is behind. At 256
/// messages this lost members without a word, measured at 1000 people on a small
/// server, and whoever misses a member never hands them their keys.
#[tokio::test]
async fn a_reader_behind_loses_nobody_in_a_burst_of_joins() {
    let state = admin_state();
    let mut c = slow_reader(&state, "behind").await;
    const JOINS: u32 = 5000;
    for i in 0..JOINS {
        broadcast_user_joined(
            &state,
            UserInfo {
                user_id: 1_000_000 + i,
                username: format!("joiner{i}"),
                // A room's: the lobby's are told only to its watchers since 25
                channel_id: 7,
                is_muted: false,
                is_deafened: false,
                is_screen_sharing: false,
                is_admin: false,
                shares_history: false,
                account: None,
                is_moderator: false,
                badges: Vec::new(),
            },
        )
        .await;
    }
    let mut next = 0;
    while next < JOINS {
        match c.next().await {
            Some(ServerMessage::UserJoined { user }) => {
                assert_eq!(user.user_id, 1_000_000 + next, "in order, none missing");
                next += 1;
            }
            Some(_) => {}
            None => panic!("the connection ended after {next} of {JOINS}"),
        }
    }
}

/// Past what a connection may have waiting, it ends. It is not left behind with a
/// state that is quietly wrong, and it does not hold the relay's memory.
#[tokio::test]
async fn a_client_that_stopped_reading_is_ended_not_left_behind() {
    let state = admin_state();
    let c = slow_reader(&state, "stopped").await;
    assert_eq!(state.sessions.len(), 1);
    let frame = vec![0u8; 60_000];
    for _ in 0..voipc_relay_control::MAX_QUEUED_BYTES / frame.len() + 1 {
        state.broadcast_raw_to_all(&frame).await;
    }
    tokio::time::timeout(Duration::from_secs(10), c.handler)
        .await
        .expect("the connection ends though nothing reads it")
        .unwrap();
    assert_eq!(state.sessions.len(), 0, "and is cleaned up");
}

async fn password_sign_in(
    state: &Arc<ServerState>,
    name: &str,
    password: &str,
) -> Result<voipc_crypto::account::SignedIn, String> {
    use voipc_crypto::account::{Method, SignIn};
    let (mut m, first) = SignIn::start(
        name,
        Method::Password {
            password: zeroize::Zeroizing::new(password.into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    drive(&mut open_raw(state, &first).await, &mut m).await?;
    m.finish()
}

/// 1.0 (A4): a forgotten password, set anew with the recovery key. The
/// relay hands out only what the key opens, checks the identity's
/// signature, and signs every device out.
#[tokio::test]
async fn the_recovery_key_sets_a_new_password_and_signs_every_device_out() {
    use voipc_crypto::account::{DeviceEnrol, DeviceKey, Method, SignIn};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "kim").await;
    let recovery = signed.recovery.clone().unwrap();
    let identity = signed.identity.public_key().serialize().to_vec();
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).unwrap()).await;
    assert!(matches!(
        c.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));

    // Another key opens nothing; the client stops there.
    let other = voipc_crypto::account::recovery_text(&[7u8; 32]);
    let e = reset_with(&state, "kim", &other, "a brand new password", None)
        .await
        .unwrap_err();
    assert!(e.contains("recovery key"), "{e}");
    // The relay hands out no password slot, and refuses another identity's signature.
    let mut raw = open_account(&state, "kim", AccountStart::Reset).await;
    let Some(ServerMessage::AuthStep(AuthStep::ResetChallenge {
        blobs,
        second_factor: false,
        ..
    })) = raw.next().await
    else {
        panic!("a challenge")
    };
    assert!(
        blobs
            .iter()
            .all(|b| b.k == "slot.recovery" || b.k == "item.identity")
            && blobs.len() == 2,
        "{blobs:?}"
    );
    let forged = voipc_crypto::account::reset_proof_bound(
        &voipc_crypto::generate_identity_key_pair(),
        &signed.relay_id,
        "kim",
        b"x",
        &[3; 32],
        &Binding::Tls(TEST_BIND),
    );
    raw.send(&ClientMessage::AuthContinue(AuthContinue::ResetBound {
        signature: forged,
        key_signature: vec![0; 64],
        login_key: vec![3; 32],
        pass_slot: vec![1; 101],
        totp: None,
        recovery_code: None,
        web: false,
    }))
    .await;
    let ServerMessage::AuthError { reason } = raw
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("not this account's"), "{reason}");

    reset_with(&state, "kim", &recovery, "a brand new password", None)
        .await
        .unwrap();
    c.expect("signed out", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    assert!(password_sign_in(&state, "kim", "correct horse battery")
        .await
        .err()
        .unwrap()
        .contains("Wrong"));
    let key = DeviceKey::from_parts(enrol.key.device_id, enrol.key.pkcs8().to_vec()).unwrap();
    let (mut m, first) = SignIn::start(
        "kim",
        Method::Device {
            key,
            relay_id: signed.relay_id,
            dek: signed.vault.dek(),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    assert!(
        drive(&mut open_raw(&state, &first).await, &mut m)
            .await
            .is_err(),
        "the remembered device is forgotten"
    );
    // The new password opens the same vault: the same identity, so nobody's pins break.
    let again = password_sign_in(&state, "kim", "a brand new password")
        .await
        .unwrap();
    assert_eq!(again.identity.public_key().serialize().to_vec(), identity);
}

/// W1-24 and W3: a reset is bound to its connection and carries the new password's login
/// key, never its secret. What a server between holds opens nothing here.
#[tokio::test]
async fn a_reset_holds_only_on_its_own_connection_and_names_its_key() {
    use voipc_crypto::account::{recovery_parse, reset_key_proof, reset_key_proof_bound};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, _, signed) = register_with(&state, "ria").await;
    let recovery = recovery_parse(signed.recovery.as_deref().unwrap()).unwrap();
    let key = [4u8; 32];
    let bound = |challenge: &[u8], b: Binding, signed_key: [u8; 32]| {
        ClientMessage::AuthContinue(AuthContinue::ResetBound {
            signature: Vec::new(),
            key_signature: reset_key_proof_bound(
                &recovery,
                &signed.relay_id,
                "ria",
                challenge,
                &signed_key,
                &b,
            ),
            login_key: key.to_vec(),
            pass_slot: vec![1; 101],
            totp: None,
            recovery_code: None,
            web: b.web(),
        })
    };
    let challenge = |m: Option<ServerMessage>| match m {
        Some(ServerMessage::AuthStep(AuthStep::ResetChallenge { challenge, .. })) => challenge,
        other => panic!("{other:?}"),
    };
    // Another connection's
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&bound(&ch, Binding::Tls([0x77; 32]), key)).await;
    let Some(ServerMessage::AuthError { reason }) = raw.next().await else {
        panic!("a forwarded reset went through")
    };
    assert!(reason.contains("not this account's"), "{reason}");
    // Another key in place of the one signed
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&bound(&ch, Binding::Tls(TEST_BIND), [5; 32]))
        .await;
    assert!(matches!(
        raw.next().await,
        Some(ServerMessage::AuthError { .. })
    ));
    // The unbound shape, with a right signature
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&ClientMessage::AuthContinue(AuthContinue::Reset {
        signature: Vec::new(),
        key_signature: reset_key_proof(&recovery, &signed.relay_id, "ria", &ch),
        auth_secret: SECRET.to_vec(),
        pass_slot: vec![1; 101],
        totp: None,
        recovery_code: None,
    }))
    .await;
    let Some(ServerMessage::AuthError { reason }) = raw.next().await else {
        panic!("an unbound reset went through")
    };
    assert!(reason.contains("unexpected"), "{reason}");
    // The control: bound to this connection, with the key it names
    let mut raw = open_account(&state, "ria", AccountStart::Reset).await;
    let ch = challenge(raw.next().await);
    raw.send(&bound(&ch, Binding::Tls(TEST_BIND), key)).await;
    assert!(matches!(
        raw.next().await,
        Some(ServerMessage::AuthStep(AuthStep::ResetDone))
    ));
    let relay = state.accounts.as_ref().unwrap();
    let id = relay
        .store()
        .user_by_username("ria")
        .await
        .unwrap()
        .unwrap()
        .id;
    assert_eq!(relay.accounts.hostkey(id).await.unwrap(), Some(key));
}

/// S-006: the vault's DEK, which a remembered device keeps, opens the
/// identity, so it can make the old reset proof. An account with a reset
/// key refuses that proof: only the recovery key resets its password.
#[tokio::test]
async fn a_device_that_holds_the_vault_key_cannot_reset_the_password() {
    use voipc_crypto::account::{reset_proof_bound, Vault};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, _, signed) = register_with(&state, "ida").await;
    let mut raw = open_account(&state, "ida", AccountStart::Reset).await;
    let Some(ServerMessage::AuthStep(AuthStep::ResetChallenge {
        relay_id,
        challenge,
        blobs,
        ..
    })) = raw.next().await
    else {
        panic!("a challenge")
    };
    let opened = Vault::from_dek(relay_id, "ida", signed.vault.dek())
        .open_item(&blobs, "item.identity")
        .unwrap()
        .payload;
    assert_eq!(opened, signed.identity.serialize().to_vec());
    raw.send(&ClientMessage::AuthContinue(AuthContinue::ResetBound {
        signature: reset_proof_bound(
            &signed.identity,
            &relay_id,
            "ida",
            &challenge,
            &[3; 32],
            &Binding::Tls(TEST_BIND),
        ),
        key_signature: vec![0; 64],
        login_key: vec![3; 32],
        pass_slot: vec![1; 101],
        totp: None,
        recovery_code: None,
        web: false,
    }))
    .await;
    let ServerMessage::AuthError { reason } = raw
        .expect("refusal", |m| matches!(m, ServerMessage::AuthError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("not this account's"), "{reason}");
    let recovery = signed.recovery.clone().unwrap();
    reset_with(&state, "ida", &recovery, "a brand new password", None)
        .await
        .unwrap();
}

/// W3, as the browser lane found it: a session that signed in with a remembered device does
/// not know whether the password is a login key. It asks; an account with a key steps up with
/// it, one without proves the old way, and both change their password and recovery key.
#[tokio::test]
async fn a_device_signed_in_session_proves_the_password_either_way() {
    use voipc_crypto::account::{derive, stretch, DeviceEnrol, DeviceKey, Method, SignIn};
    use voipc_crypto::account_session::AccountSession;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    for legacy in [false, true] {
        let name = if legacy { "lea" } else { "kai" };
        let (mut c, _, signed) = register_with(&state, name).await;
        let relay = state.accounts.as_ref().unwrap();
        let id = relay
            .store()
            .user_by_username(name)
            .await
            .unwrap()
            .unwrap()
            .id;
        let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
        c.send(&ask).await;
        let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
            unreachable!()
        };
        c.send(&enrol.on_reply(&r).unwrap()).await;
        c.expect("added", |m| reply(m).is_some()).await;
        drop(c);
        if legacy {
            // As before 1.12: the password's secret under Argon2
            let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
            let secret = derive("correct horse battery", &signed.relay_id, name).auth_secret;
            relay
                .accounts
                .password_set_as_host(&ctx, id, &l4f_accounts::util::b64u(&secret))
                .await
                .unwrap();
            // A set password forgets every device: remember this one again
            let mut c = password_sign_in_open(&state, name).await;
            let (enrol2, ask) = DeviceEnrol::start(signed.relay_id);
            c.send(&ask).await;
            let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await
            else {
                unreachable!()
            };
            c.send(&enrol2.on_reply(&r).unwrap()).await;
            c.expect("added", |m| reply(m).is_some()).await;
            drop(c);
            assert!(relay.accounts.hostkey(id).await.unwrap().is_none());
            enrol_device_signs_in(&state, name, &signed, enrol2.key, legacy).await;
        } else {
            enrol_device_signs_in(&state, name, &signed, enrol.key, legacy).await;
        }
    }

    async fn enrol_device_signs_in(
        state: &Arc<ServerState>,
        name: &str,
        signed: &voipc_crypto::account::SignedIn,
        key: DeviceKey,
        legacy: bool,
    ) {
        let key = DeviceKey::from_parts(key.device_id, key.pkcs8().to_vec()).unwrap();
        let (mut m, first) = SignIn::start(
            name,
            Method::Device {
                key,
                relay_id: signed.relay_id,
                dek: signed.vault.dek(),
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let mut c = open_raw(state, &first).await;
        let info = drive(&mut c, &mut m).await.unwrap();
        let by_device = m.finish().unwrap();
        assert!(
            !by_device.keyed && by_device.login_key.is_none(),
            "it cannot know"
        );
        let (mut session, _) = AccountSession::start(
            by_device,
            &info,
            Default::default(),
            false,
            false,
            PROTOCOL_VERSION,
        );
        let old = stretch("correct horse battery", &signed.relay_id, name);
        let new = stretch("another good password", &signed.relay_id, name);
        let a = session.password_change(&old, &new, None, None);
        let (r, page, _) = through(&mut c, &mut session, a).await;
        assert!(
            matches!(r, AccountReply::PasswordChanged),
            "{name}: {r:?} {page}"
        );
        // The recovery key needs the password again: a step-up is one request
        let (a, _) = session.recovery_key_new(Some(&new), None, None);
        let (r, page, _) = through(&mut c, &mut session, a).await;
        assert!(
            matches!(r, AccountReply::RecoveryKeyChanged),
            "{name}: {r:?} {page}"
        );
        // An account not keyed yet moved behind the request that proved it the old way (the
        // recovery key's): its answer comes next
        if legacy {
            let ServerMessage::Account(r) = c.expect("the move", |m| reply(m).is_some()).await
            else {
                unreachable!()
            };
            assert!(matches!(r, AccountReply::LoginKeySaved), "{name}: {r:?}");
            session.on_reply(&r);
        }
        // The new password signs in by its key, either way
        let again = password_sign_in(state, name, "another good password")
            .await
            .unwrap();
        assert!(again.keyed, "{name}");
        let id = state
            .accounts
            .as_ref()
            .unwrap()
            .store()
            .user_by_username(name)
            .await
            .unwrap()
            .unwrap()
            .id;
        assert!(
            state
                .accounts
                .as_ref()
                .unwrap()
                .accounts
                .hostkey(id)
                .await
                .unwrap()
                .is_some(),
            "{name}: legacy {legacy}"
        );
    }

    /// The password sign-in's connection, kept open.
    async fn password_sign_in_open(state: &Arc<ServerState>, name: &str) -> Client {
        let (mut m, first) = SignIn::start(
            name,
            Method::Password {
                password: zeroize::Zeroizing::new("correct horse battery".into()),
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let mut c = open_raw(state, &first).await;
        drive(&mut c, &mut m).await.unwrap();
        c
    }
}

/// ACC-2: the relay wants a password proven shortly before codes go on, and a remembered
/// device's key is none. The setup's dialog takes the password with the code.
#[tokio::test]
async fn a_remembered_device_turns_codes_on_with_the_password() {
    use voipc_crypto::account::{stretch, DeviceEnrol, Method, SignIn};
    use voipc_crypto::account_session::AccountSession;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "kai").await;
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).unwrap()).await;
    c.expect("added", |m| reply(m).is_some()).await;
    drop(c);

    let (mut m, first) = SignIn::start(
        "kai",
        Method::Device {
            key: enrol.key,
            relay_id: signed.relay_id,
            dek: signed.vault.dek(),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    let info = drive(&mut c, &mut m).await.unwrap();
    let (mut session, _) = AccountSession::start(
        m.finish().unwrap(),
        &info,
        Default::default(),
        false,
        false,
        PROTOCOL_VERSION,
    );
    c.send(&ClientMessage::Account(AccountRequest::TotpSetup))
        .await;
    let ServerMessage::Account(AccountReply::TotpSetup { secret, sealed, .. }) =
        c.expect("TotpSetup", |m| reply(m).is_some()).await
    else {
        panic!("TotpSetup")
    };
    let secret = l4f_accounts::totp::base32_decode(&secret).unwrap();
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30)
    );
    // Neither the device's key nor a wrong password will do, and the page hears it as the setup's
    for (typed, said) in [
        (None, "Sign in with your password again to turn codes on."),
        (Some("not the password"), "Wrong password."),
    ] {
        let master = typed.map(|p| stretch(p, &signed.relay_id, "kai"));
        let a = session.totp_enable(sealed.clone(), code.clone(), master.as_deref());
        let (_, page, _) = through(&mut c, &mut session, a).await;
        assert_eq!(page["Error"]["request"], "TotpEnable", "{page}");
        assert_eq!(page["Error"]["reason"], said);
    }
    // The same setup, and the same code, with the password
    let master = stretch("correct horse battery", &signed.relay_id, "kai");
    let a = session.totp_enable(sealed, code, Some(&master));
    let (r, page, _) = through(&mut c, &mut session, a).await;
    assert!(
        matches!(r, AccountReply::TotpEnabled { ref recovery_codes } if recovery_codes.len() == 10),
        "{r:?} {page}"
    );
    // MOV-1: codes going on dropped every device key, this one's too. The session has the
    // device remembered again, and the new key signs in by itself
    let mut kept = None;
    while kept.is_none() {
        let ServerMessage::Account(r) = c.expect("remembered again", |m| reply(m).is_some()).await
        else {
            unreachable!()
        };
        let a = session.on_reply(&r);
        for m in &a.send {
            c.send(m).await;
        }
        kept = a.remember;
    }
    drop(c);
    let kept = kept.unwrap();
    let key =
        voipc_crypto::account::DeviceKey::from_parts(kept.device_id, kept.device_key.to_vec());
    let (mut m, first) = SignIn::start(
        "kai",
        Method::Device {
            key: key.unwrap(),
            relay_id: kept.relay_id,
            dek: *kept.dek,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    drive(&mut c, &mut m).await.unwrap();
}

/// S-006: a new recovery key, with the password, replaces the old one:
/// the old stops working, the new resets. It is how an account made
/// before 1.3 gets its reset key.
#[tokio::test]
async fn a_new_recovery_key_replaces_the_old_one() {
    use voipc_crypto::account::{recovery_text, reset_key, stretch, LoginKey, Vault};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "joe").await;
    let old = signed.recovery.clone().unwrap();
    let fresh = [9u8; 32];
    let vault = Vault::from_dek(signed.relay_id, "joe", signed.vault.dek());
    // The password goes as its login key's step-up (22), never in the request
    let ask = ClientMessage::Account(AccountRequest::RecoveryKeyNew {
        secret: Vec::new(),
        recovery_slot: vault.recovery_slot(&fresh).v,
        reset_key: reset_key(&fresh, &signed.relay_id, "joe").to_vec(),
        totp: None,
        recovery_code: None,
    });
    let key = |password: &str| LoginKey::from_master(&stretch(password, &signed.relay_id, "joe"));
    let refused =
        |m: ServerMessage| matches!(m, ServerMessage::Account(AccountReply::Error { .. }));
    c.send(&ask).await;
    assert!(
        refused(c.expect("refused", |m| reply(m).is_some()).await),
        "not without the password again, though the sign-in is recent"
    );
    assert!(refused(
        step_up_with(&mut c, &state, "joe", &key("not the password"), None).await
    ));
    c.send(&ask).await;
    assert!(refused(c.expect("refused", |m| reply(m).is_some()).await));
    let r = step_up_with(&mut c, &state, "joe", &key("correct horse battery"), None).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::SteppedUp)),
        "{r:?}"
    );
    c.send(&ask).await;
    assert!(matches!(
        c.expect("changed", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::RecoveryKeyChanged)
    ));
    // One step-up is one request
    c.send(&ask).await;
    assert!(refused(c.expect("refused", |m| reply(m).is_some()).await));
    assert!(
        reset_with(&state, "joe", &old, "a brand new password", None)
            .await
            .is_err()
    );
    reset_with(
        &state,
        "joe",
        &recovery_text(&fresh),
        "a brand new password",
        None,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_reset_of_an_account_with_codes_needs_a_code() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _, signed) = register_with(&state, "lou").await;
    let secret = totp_on(&mut c).await;
    let recovery = signed.recovery.clone().unwrap();
    assert_eq!(
        reset_with(&state, "lou", &recovery, "a brand new password", None)
            .await
            .unwrap_err(),
        "asked for a code"
    );
    assert!(reset_with(
        &state,
        "lou",
        &recovery,
        "a brand new password",
        Some("000000")
    )
    .await
    .is_err());
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    reset_with(
        &state,
        "lou",
        &recovery,
        "a brand new password",
        Some(&code),
    )
    .await
    .unwrap();
    assert_eq!(
        password_sign_in(&state, "lou", "a brand new password")
            .await
            .err()
            .as_deref(),
        Some("asked for a code"),
        "codes stay on"
    );
    assert!(password_sign_in(&state, "lou", "correct horse battery")
        .await
        .err()
        .unwrap()
        .contains("Wrong"));
}

/// 1.13 (protocol 24): a device remembered again by password drops the key its record
/// named, so the relay holds one key for it, not one per sign-in; the new key signs in, the
/// old does not. Only the account's own key goes: another account's forget removes nothing.
#[tokio::test]
async fn a_device_remembered_again_drops_the_key_it_held() {
    use voipc_crypto::account::{DeviceKey, Method, SignIn};
    use voipc_crypto::account_session::{AccountSession, Remembered};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    drop(register_with(&state, "dot").await);
    /// A password sign-in on this device that remembers it, handing over the record it held.
    async fn remember(state: &Arc<ServerState>, held: Option<&Remembered>) -> Remembered {
        let (mut m, first) = SignIn::start(
            "dot",
            Method::Password {
                password: zeroize::Zeroizing::new("correct horse battery".into()),
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let mut c = open_raw(state, &first).await;
        let info = drive(&mut c, &mut m).await.unwrap();
        let (mut s, _) = AccountSession::start(
            m.finish().unwrap(),
            &info,
            Default::default(),
            false,
            true,
            PROTOCOL_VERSION,
        );
        if let Some(h) = held {
            s.set_held_device(h.device_id.to_vec());
        }
        let (mut a, mut kept, mut forgotten) = (s.after_connect(), None, held.is_none());
        while kept.is_none() || !forgotten {
            for msg in std::mem::take(&mut a.send) {
                c.send(&msg).await;
            }
            let ServerMessage::Account(r) = c.expect("an answer", |m| reply(m).is_some()).await
            else {
                unreachable!()
            };
            assert!(
                !matches!(&r, AccountReply::Error { request, .. } if request.starts_with("Device")),
                "{r:?}"
            );
            forgotten |= matches!(r, AccountReply::DeviceForgotten);
            a = s.on_reply(&r);
            kept = kept.or(a.remember.take());
        }
        kept.unwrap()
    }
    let relay = state.accounts.as_ref().unwrap();
    let id = relay
        .store()
        .user_by_username("dot")
        .await
        .unwrap()
        .unwrap()
        .id;
    let keys = || async {
        let mut ids: Vec<Vec<u8>> = relay
            .accounts
            .devkeys(id)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.ext_id)
            .collect();
        ids.sort();
        ids
    };
    let first = remember(&state, None).await;
    let second = remember(&state, Some(&first)).await;
    assert_eq!(
        keys().await,
        vec![second.device_id.to_vec()],
        "one key, the new one"
    );
    let signs_in = |r: &Remembered| {
        let key = DeviceKey::from_parts(r.device_id, r.device_key.to_vec()).unwrap();
        let (mut m, start) = SignIn::start(
            "dot",
            Method::Device {
                key,
                relay_id: r.relay_id,
                dek: *r.dek,
            },
            PROTOCOL_VERSION,
            APP_VERSION,
        );
        m.bind(Binding::Tls(TEST_BIND));
        let state = state.clone();
        async move {
            drive(&mut open_raw(&state, &start).await, &mut m)
                .await
                .is_ok()
        }
    };
    assert!(signs_in(&second).await, "the new key signs in");
    assert!(!signs_in(&first).await, "the old one is gone");
    // Control: a sign-in that hands over no record leaves the old key, as before 24
    let third = remember(&state, None).await;
    let mut both = vec![second.device_id.to_vec(), third.device_id.to_vec()];
    both.sort();
    assert_eq!(keys().await, both);
    // Another account cannot drop dot's key
    let (mut eve, _, _) = register_with(&state, "eve").await;
    eve.send(&ClientMessage::Account(AccountRequest::DeviceForget {
        device_id: second.device_id.to_vec(),
    }))
    .await;
    let r = eve.expect("refused", |m| reply(m).is_some()).await;
    assert!(
        matches!(&r, ServerMessage::Account(AccountReply::Error { request, .. }) if request == "DeviceForget"),
        "{r:?}"
    );
    assert_eq!(keys().await, both, "nothing of dot's went");
}

#[tokio::test]
async fn a_password_change_keeps_this_connection_and_forgets_the_device_keys() {
    use voipc_crypto::account::stretch;
    use voipc_crypto::account::{DeviceEnrol, DeviceKey, Method, SignIn};
    use voipc_crypto::account_session::AccountSession;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info, signed) = register_with(&state, "max").await;
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).unwrap()).await;
    assert!(matches!(
        c.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));
    let (relay_id, dek) = (signed.relay_id, signed.vault.dek());
    let (mut session, _) = AccountSession::start(
        signed,
        &info,
        Default::default(),
        false,
        true,
        PROTOCOL_VERSION,
    );
    let old = stretch("correct horse battery", &relay_id, "max");
    let new = stretch("another good password", &relay_id, "max");
    // Neither password's secret goes (22): the old key steps up, the new key goes in
    let wrong = session.password_change(&new, &new, None, None);
    assert!(
        matches!(
            &wrong.send[..],
            [ClientMessage::Account(AccountRequest::KeyChallenge)]
        ),
        "{:?}",
        wrong.send
    );
    let (_, page, _) = through(&mut c, &mut session, wrong).await;
    assert_eq!(
        page["Error"]["request"], "PasswordChange",
        "the old password must be right, and the page hears it as its own: {page}"
    );
    let right = session.password_change(&old, &new, None, None);
    let (changed, _, again) = through(&mut c, &mut session, right).await;
    assert!(
        matches!(changed, AccountReply::PasswordChanged),
        "{changed:?}"
    );
    // Every device key went with the old password, this one's too: the
    // session asks to remember this device again.
    assert!(again
        .send
        .iter()
        .any(|m| matches!(m, ClientMessage::Account(AccountRequest::DeviceChallenge))));
    // This connection's token was swapped with l4f's, so it stays.
    crate::accounts::revalidate(&state).await;
    c.send(&ClientMessage::Account(AccountRequest::VaultPut {
        k: "item.still".into(),
        v: b"here".to_vec(),
        expect: 0,
    }))
    .await;
    assert!(matches!(
        c.expect("stored", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultStored { .. })
    ));
    let key = DeviceKey::from_parts(enrol.key.device_id, enrol.key.pkcs8().to_vec()).unwrap();
    let (mut m, first) = SignIn::start(
        "max",
        Method::Device { key, relay_id, dek },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let forgotten = drive(&mut open_raw(&state, &first).await, &mut m)
        .await
        .expect_err("the old device key is forgotten");
    // Not "not made on this connection": the app opens the password form on these words
    assert!(forgotten.contains("not remembered"), "{forgotten}");
    assert!(password_sign_in(&state, "max", "correct horse battery")
        .await
        .err()
        .unwrap()
        .contains("Wrong"));
    let again = password_sign_in(&state, "max", "another good password")
        .await
        .expect("the new password opens the vault");
    assert_eq!(again.vault.dek(), dek, "the same vault: the DEK stays");
}

/// A password change that l4f refuses after the slot was written puts the
/// old slot back, so the vault still opens with the password that signs in.
#[tokio::test]
async fn a_failed_password_change_puts_the_old_slot_back() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_c, info, _) = register_with(&state, "ned").await;
    let relay = state.accounts.clone().unwrap();
    let id = l4f_accounts::model::AccountId(info.id);
    let slot = |v: &[VaultBlob]| v.iter().find(|b| b.k == "slot.pass").unwrap().v.clone();
    let before = relay.vault(id).await.unwrap();
    let failed = crate::accounts::replace_pass_slot(&relay, id, &before, &[1u8; 101], || async {
        Err(l4f_accounts::service::Error::Invalid("refused"))
    })
    .await;
    assert_eq!(failed.unwrap_err(), "refused");
    assert_eq!(slot(&relay.vault(id).await.unwrap()), slot(&before));
    password_sign_in(&state, "ned", "correct horse battery")
        .await
        .expect("the old password still opens the vault");
}

/// H1-03: new epochs per writer and conversation are capped per hour; an
/// epoch already there can still take more wraps.
#[tokio::test]
async fn new_epochs_are_capped_per_hour() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut eve, e) = register(&state, "eve").await;
    let (_bob, b) = register(&state, "bob").await;
    let conv = voipc_protocol::conv::dm_conv(&e.id, &b.id);
    let now = l4f_accounts::util::now();
    for epoch in 0..60 {
        crate::accounts::raw(&relay, &format!(
                "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{conv}', x'{}', {epoch}, x'{}', x'00', {now})",
                hex::encode(e.id), hex::encode(b.id)
            )).await.unwrap();
    }
    let refused = epoch_put(&mut eve, &conv, 1000, &[e.id, b.id]).await;
    assert!(
        matches!(refused, ServerMessage::Account(AccountReply::Error { ref reason, .. }) if reason.contains("Too many new keys")),
        "{refused:?}"
    );
    let known = epoch_put(&mut eve, &conv, 5, &[e.id, b.id]).await;
    assert!(
        matches!(
            known,
            ServerMessage::Account(AccountReply::EpochStored { .. })
        ),
        "{known:?}"
    );
}

/// H1-04: one member minting epochs no longer pushes another writer's key
/// out of what a reader fetches.
#[tokio::test]
async fn one_writer_cannot_crowd_another_out_of_the_wraps() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut alice, a) = register(&state, "alice").await;
    let (mut bob, b) = register(&state, "bob").await;
    let (_eve, e) = register(&state, "eve").await;
    let conv = "c:00112233445566778899aabbccddeeff";
    for id in [a.id, b.id, e.id] {
        crate::accounts::raw(
            &relay,
            &format!(
                "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('{conv}', x'{}', 0)",
                hex::encode(id)
            ),
        )
        .await
        .unwrap();
    }
    let _ = &mut alice;
    crate::accounts::raw(&relay, &format!(
        "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{conv}', x'{}', 1, x'{}', x'00', 1)",
        hex::encode(a.id), hex::encode(b.id)
    )).await.unwrap();
    let later = l4f_accounts::util::now() + 10;
    for epoch in 0..400 {
        crate::accounts::raw(&relay, &format!(
                "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at) VALUES ('{conv}', x'{}', {epoch}, x'{}', x'00', {later})",
                hex::encode(e.id), hex::encode(b.id)
            )).await.unwrap();
    }
    bob.send(&ClientMessage::Account(AccountRequest::WrapsFetch {
        conv: conv.into(),
    }))
    .await;
    let ServerMessage::Account(AccountReply::Wraps { wraps, .. }) = bob
        .expect("Wraps", |m| {
            matches!(m, ServerMessage::Account(AccountReply::Wraps { .. }))
        })
        .await
    else {
        unreachable!()
    };
    assert!(
        wraps.iter().any(|w| w.owner == a.id),
        "alice's key was pushed out"
    );
    assert!(wraps.len() <= 400);
}

/// H1-02: a sign-in waiting for its client holds no permit, so sign-ins
/// that stall (or are made to) cannot lock everybody else out.
#[tokio::test]
async fn stalled_sign_ins_hold_no_permit() {
    use voipc_crypto::account::{Method, SignIn};
    use zeroize::Zeroizing;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let pw = || Zeroizing::new("correct horse battery".to_string());
    let (mut m, first) = SignIn::start(
        "kim",
        Method::Register {
            password: pw(),
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    drive(&mut open_raw(&state, &first).await, &mut m)
        .await
        .unwrap();

    // More stalled sign-ins from this address than it has permits
    let mut stalled = Vec::new();
    for _ in 0..4 + 2 {
        let mut c = open_account(&state, "kim", AccountStart::Login).await;
        assert!(matches!(
            c.next().await,
            Some(ServerMessage::AuthStep(AuthStep::KeyChallenge { .. }))
        ));
        stalled.push(c);
    }
    let (mut m, first) = SignIn::start(
        "kim",
        Method::Password { password: pw() },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    drive(&mut open_raw(&state, &first).await, &mut m)
        .await
        .expect("signs in beside the stalled ones");
}

#[tokio::test]
async fn the_clients_sign_in_machine_signs_up_remembers_the_device_and_signs_in_both_ways() {
    use voipc_crypto::account::{DeviceEnrol, Method, SignIn};
    use zeroize::Zeroizing;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let pw = || Zeroizing::new("correct horse battery".to_string());

    let (mut m, first) = SignIn::start(
        "jules",
        Method::Register {
            password: pw(),
            invite: None,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(&state, &first).await;
    drive(&mut c, &mut m).await.unwrap();
    let signed = m.finish().unwrap();
    assert!(
        signed.recovery.is_some(),
        "a new account gets its recovery key"
    );
    let identity = signed.identity.public_key().serialize().to_vec();

    // Remember this device.
    let (enrol, ask) = DeviceEnrol::start(signed.relay_id);
    c.send(&ask).await;
    let ServerMessage::Account(r) = c.expect("challenge", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    c.send(&enrol.on_reply(&r).expect("a challenge to sign"))
        .await;
    assert!(matches!(
        c.expect("added", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::DeviceAdded)
    ));
    let dek = signed.vault.dek();

    // A new device: the password opens the same vault and the same identity.
    let (mut m, first) = SignIn::start(
        "jules",
        Method::Password { password: pw() },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c2 = open_raw(&state, &first).await;
    drive(&mut c2, &mut m).await.unwrap();
    assert_eq!(
        m.finish()
            .unwrap()
            .identity
            .public_key()
            .serialize()
            .to_vec(),
        identity
    );

    // The remembered device: no password.
    let key = voipc_crypto::account::DeviceKey::from_parts(
        enrol.key.device_id,
        enrol.key.pkcs8().to_vec(),
    )
    .unwrap();
    let (mut m, first) = SignIn::start(
        "jules",
        Method::Device {
            key,
            relay_id: signed.relay_id,
            dek,
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c3 = open_raw(&state, &first).await;
    drive(&mut c3, &mut m).await.unwrap();
    assert_eq!(
        m.finish()
            .unwrap()
            .identity
            .public_key()
            .serialize()
            .to_vec(),
        identity
    );

    // A wrong password does not open the vault the relay would never hand out anyway.
    let (mut m, first) = SignIn::start(
        "jules",
        Method::Password {
            password: Zeroizing::new("wrong wrong wrong".into()),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c4 = open_raw(&state, &first).await;
    assert!(drive(&mut c4, &mut m).await.unwrap_err().contains("Wrong"));
}

/// Pins past the sign-in frame: their own namespace, their own bound, and neither fills up
/// the other, though l4f adds up all of an account's blobs.
#[tokio::test]
async fn a_pin_page_lies_outside_the_sign_in_frame_and_has_its_own_bound() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, info) = register(&state, "kim").await;
    let relay = state.accounts.clone().unwrap();
    let id = l4f_accounts::model::AccountId(info.id);
    // A client's own pace is a page or two at a time, and each has a test of its own
    for mut s in state.sessions.iter_mut() {
        s.account_rate = voipc_relay_rate::RateLimiter::new(1e9, 1e9);
        s.global_rate = voipc_relay_rate::RateLimiter::new(1e9, 1e9);
    }
    let put = async |c: &mut Client, k: &str, v: Vec<u8>, expect: i64| {
        c.send(&ClientMessage::Account(AccountRequest::VaultPut {
            k: k.into(),
            v,
            expect,
        }))
        .await;
        reply(&c.expect("an answer", |m| reply(m).is_some()).await)
            .unwrap()
            .clone()
    };
    let full = vec![7u8; 48 * 1024];
    for n in 0..56 {
        let out = put(&mut c, &format!("pins.{n}"), full.clone(), 0).await;
        assert!(
            matches!(out, AccountReply::VaultStored { version: 1, .. }),
            "{n}: {out:?}"
        );
    }
    // 2.7 MB of them, and the vault is written as before, to its own 56 KiB
    let out = put(&mut c, "item.big", vec![1; 48 * 1024], 0).await;
    assert!(matches!(out, AccountReply::VaultStored { .. }), "{out:?}");
    let out = put(&mut c, "item.more", vec![1; 9 * 1024], 0).await;
    assert!(
        matches!(&out, AccountReply::Error { reason, .. } if reason.contains("full")),
        "{out:?}"
    );
    // And a page is rewritten on top of a full vault
    let out = put(&mut c, "pins.3", full.clone(), 1).await;
    assert!(
        matches!(out, AccountReply::VaultStored { version: 2, .. }),
        "{out:?}"
    );
    // No page by any other name
    for k in ["pins.56", "pins.01", "pins.x", "pins.", "pins.65536"] {
        let out = put(&mut c, k, vec![1], 0).await;
        assert!(matches!(out, AccountReply::Error { .. }), "{k}: {out:?}");
    }
    // A stale write gets what is there
    let out = put(&mut c, "pins.3", vec![1], 1).await;
    let AccountReply::VaultConflict { blob: Some(b), .. } = out else {
        panic!("{out:?}");
    };
    assert_eq!(b.version, 2);

    // Read one at a time, and never in what a sign-in sends
    c.send(&ClientMessage::Account(AccountRequest::VaultPage {
        k: "pins.3".into(),
    }))
    .await;
    let ServerMessage::Account(AccountReply::VaultPageFound { k, blob: Some(b) }) =
        c.expect("a page", |m| reply(m).is_some()).await
    else {
        panic!("a page")
    };
    assert_eq!((k.as_str(), b.v.len(), b.version), ("pins.3", 48 * 1024, 2));
    let vault = relay.vault(id).await.unwrap();
    assert!(
        vault.iter().all(|b| !b.k.starts_with("pins.")),
        "a page in the sign-in frame"
    );
    assert_eq!(
        relay
            .store()
            .blob_count(id, crate::accounts::PINS_NS)
            .await
            .unwrap(),
        56
    );

    c.send(&ClientMessage::Account(AccountRequest::VaultPage {
        k: "pins.99".into(),
    }))
    .await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { request, .. }) if request == "VaultPage"
    ));
}

/// A page nobody wrote is none, not an error: a device new to the account sees the difference
/// from what its index says.
#[tokio::test]
async fn a_pin_page_nobody_wrote_is_none_and_another_accounts_is_not_read() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut a, _) = register(&state, "kim").await;
    let (mut b, _) = register(&state, "lou").await;
    a.send(&ClientMessage::Account(AccountRequest::VaultPut {
        k: "pins.0".into(),
        v: b"kims".to_vec(),
        expect: 0,
    }))
    .await;
    a.expect("stored", |m| reply(m).is_some()).await;
    b.send(&ClientMessage::Account(AccountRequest::VaultPage {
        k: "pins.0".into(),
    }))
    .await;
    assert!(matches!(
        b.expect("none", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultPageFound { blob: None, .. })
    ));
}

#[tokio::test]
async fn vault_items_are_written_compare_and_set() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut c, _) = register(&state, "kim").await;
    let put = |k: &str, v: &[u8], expect: i64| {
        ClientMessage::Account(AccountRequest::VaultPut {
            k: k.into(),
            v: v.to_vec(),
            expect,
        })
    };
    c.send(&put("item.pins", b"one", 0)).await;
    let ServerMessage::Account(AccountReply::VaultStored { version, .. }) =
        c.expect("stored", |m| reply(m).is_some()).await
    else {
        panic!("a new item is stored")
    };
    assert_eq!(version, 1);
    // A second writer that did not see version 1 gets it back to merge with.
    c.send(&put("item.pins", b"two", 0)).await;
    let ServerMessage::Account(AccountReply::VaultConflict { blob: Some(b), .. }) =
        c.expect("conflict", |m| reply(m).is_some()).await
    else {
        panic!("a stale write is refused with what is there")
    };
    assert_eq!((b.v.as_slice(), b.version), (&b"one"[..], 1));
    c.send(&put("item.pins", b"two", 1)).await;
    assert!(matches!(
        c.expect("stored", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultStored { version: 2, .. })
    ));
    c.send(&put("Bad Name!", b"x", 0)).await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    // One item, and the whole vault, stay under the frame a sign-in sends them in.
    c.send(&put("item.big", &vec![0u8; 49 * 1024], 0)).await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    c.send(&put("item.a", &vec![0u8; 40 * 1024], 0)).await;
    assert!(matches!(
        c.expect("stored", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::VaultStored { .. })
    ));
    c.send(&put("item.b", &vec![0u8; 20 * 1024], 0)).await;
    assert!(matches!(
        c.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    // And it still fits the frame at sign-in.
    drop(c);
    let mut again = login(&state, "kim", &IDENTITY, false).await;
    let ServerMessage::AuthStep(AuthStep::Vault { blobs }) = again
        .expect("Vault", |m| matches!(m, ServerMessage::AuthStep(_)))
        .await
    else {
        unreachable!()
    };
    assert!(blobs.iter().any(|b| b.k == "item.a"));
    // A guest has no vault.
    let mut g = connect(&state, "lee#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    g.send(&put("item.pins", b"x", 0)).await;
    assert!(matches!(
        g.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
}

/// RV r-attackers:2721: an account's kept key (`item.kept`) is taken only as its identity
/// endorsed it, and goes to whoever asks for its log key, right before it: a sharer holds it by
/// the time it seals a newcomer's row of a gk chain's start.
#[tokio::test]
async fn a_kept_key_goes_right_before_the_log_keys_and_only_as_its_identity_endorsed_it() {
    use voipc_crypto::log::{kem_endorsed, KeptKeys, LogKey};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, _, alice_id) = register_with(&state, "alice").await;
    let (mut bob, b, bob_id) = register_with(&state, "bob").await;
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    let lk = LogKey::generate();
    bob.send(&ask(AccountRequest::LogKeyPublish {
        logkey: lk.public(),
        sig: lk.endorse(&bob_id.identity),
    }))
    .await;
    bob.expect("stored", |m| reply(m).is_some()).await;
    let kept = KeptKeys::generate();
    for (sig, ok) in [
        (kept.endorse(&alice_id.identity, &b.id), false),
        (kept.endorse(&bob_id.identity, &[9; 16]), false),
        (kept.endorse(&bob_id.identity, &b.id), true),
    ] {
        bob.send(&ask(AccountRequest::KeptKemPublish {
            kem: kept.kem_public(),
            sig,
        }))
        .await;
        let got = bob.expect("kept", |m| reply(m).is_some()).await;
        assert_eq!(
            matches!(got, ServerMessage::Account(AccountReply::KeptKemStored)),
            ok,
            "{got:?}"
        );
    }
    alice
        .send(&ask(AccountRequest::LogKeys {
            accounts: vec![b.id],
        }))
        .await;
    let ServerMessage::Account(AccountReply::KeptKems { keys }) =
        alice.expect("kems", |m| reply(m).is_some()).await
    else {
        panic!("not the kept keys first")
    };
    assert_eq!((keys.len(), keys[0].account), (1, b.id));
    let ServerMessage::Account(AccountReply::LogKeysFound { keys: found }) =
        alice.expect("keys", |m| reply(m).is_some()).await
    else {
        panic!("then the log keys")
    };
    assert!(kem_endorsed(
        &found[0].identity,
        &b.id,
        &keys[0].kem,
        &keys[0].sig
    ));
    assert_eq!(keys[0].kem, kept.kem_public());
}

/// RV g4 review (accounts.rs:3057): kept keys that could not be read fail the whole `LogKeys`,
/// which the app asks again. Answered with the log keys alone, a sharer asks once more, seals
/// a blank, and the newcomer's wait ends for good with no row.
#[tokio::test]
async fn kept_keys_that_cannot_be_read_fail_the_log_keys_answer() {
    use voipc_crypto::log::LogKey;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, _, _) = register_with(&state, "alice").await;
    let (mut bob, b, bob_id) = register_with(&state, "bob").await;
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    let lk = LogKey::generate();
    bob.send(&ask(AccountRequest::LogKeyPublish {
        logkey: lk.public(),
        sig: lk.endorse(&bob_id.identity),
    }))
    .await;
    bob.expect("stored", |m| reply(m).is_some()).await;
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        "DROP TABLE voipc_log_kems",
    )
    .await
    .unwrap();
    alice
        .send(&ask(AccountRequest::LogKeys {
            accounts: vec![b.id],
        }))
        .await;
    let got = alice.expect("an answer", |m| reply(m).is_some()).await;
    assert!(
        matches!(
            &got,
            ServerMessage::Account(AccountReply::Error { request, reason })
                if request == "LogKeys" && reason.contains("slow down")
        ),
        "{got:?}"
    );
}

#[tokio::test]
async fn a_dm_kept_for_somebody_offline_reaches_them_sealed_end_to_end() {
    use voipc_crypto::log::{
        dm_conv, endorsed, epoch_key, open_entry, seal_entry, unwrap, wrap, LogKey,
    };
    use voipc_protocol::messages::WrapIn;
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, alice_id) = register_with(&state, "alice").await;
    let (mut bob, b, bob_id) = register_with(&state, "bob").await;
    let (alice_lk, bob_lk) = (LogKey::generate(), LogKey::generate());
    let ask = |r: AccountRequest| ClientMessage::Account(r);
    for (c, lk, id) in [
        (&mut alice, &alice_lk, &alice_id),
        (&mut bob, &bob_lk, &bob_id),
    ] {
        c.send(&ask(AccountRequest::LogKeyPublish {
            logkey: lk.public(),
            sig: lk.endorse(&id.identity),
        }))
        .await;
        assert!(matches!(
            c.expect("stored", |m| reply(m).is_some()).await,
            ServerMessage::Account(AccountReply::LogKeyStored)
        ));
    }
    // Alice looks bob's log key up and checks it is his identity's.
    alice
        .send(&ask(AccountRequest::LogKeys {
            accounts: vec![b.id],
        }))
        .await;
    let ServerMessage::Account(AccountReply::LogKeysFound { keys }) =
        alice.expect("keys", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert_eq!(keys.len(), 1);
    assert!(
        endorsed(&keys[0].identity, &keys[0].logkey, &keys[0].sig),
        "bob's log key is endorsed by bob's identity"
    );
    let conv = dm_conv(&a.id, &b.id);
    let k = epoch_key();
    let wraps = vec![
        WrapIn {
            recipient: a.id,
            wrapped: wrap(&alice_lk.public(), &k, &conv, &a.id, 1, &a.id).unwrap(),
        },
        WrapIn {
            recipient: b.id,
            wrapped: wrap(&keys[0].logkey, &k, &conv, &a.id, 1, &b.id).unwrap(),
        },
    ];
    alice
        .send(&ask(AccountRequest::EpochPut {
            conv: conv.clone(),
            epoch: 1,
            wraps,
        }))
        .await;
    assert!(matches!(
        alice.expect("epoch", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::EpochStored { epoch: 1, .. })
    ));
    let env = voipc_crypto::envelope::envelope("m1", "while you were away", None);
    let ct = seal_entry(&k, &conv, &a.id, 1, &alice_lk, &env, 1_700_000_000_000);
    alice
        .send(&ask(AccountRequest::LogAppend {
            conv: conv.clone(),
            epoch: 1,
            ct,
            ttl_secs: None,
        }))
        .await;
    let ServerMessage::Account(AccountReply::LogAppended { seq, .. }) =
        alice.expect("appended", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    // A message whose timer is zero is never handed out.
    let gone = seal_entry(
        &k,
        &conv,
        &a.id,
        1,
        &alice_lk,
        &voipc_crypto::envelope::envelope("m0", "gone", Some(1)),
        1,
    );
    alice
        .send(&ask(AccountRequest::LogAppend {
            conv: conv.clone(),
            epoch: 1,
            ct: gone,
            ttl_secs: Some(0),
        }))
        .await;
    alice.expect("appended", |m| reply(m).is_some()).await;

    // Bob, later: the index names the conversation, the wrap and the entry open.
    bob.send(&ask(AccountRequest::LogIndex)).await;
    // (Past the news of alice's key for him, pushed when she filed it.)
    let ServerMessage::Account(AccountReply::LogConvs { convs }) = bob
        .expect("index", |m| {
            matches!(m, ServerMessage::Account(AccountReply::LogConvs { .. }))
        })
        .await
    else {
        panic!()
    };
    assert!(
        convs.iter().any(|(c, last)| *c == conv && *last >= seq),
        "{convs:?}"
    );
    bob.send(&ask(AccountRequest::WrapsFetch { conv: conv.clone() }))
        .await;
    let ServerMessage::Account(AccountReply::Wraps { wraps, .. }) =
        bob.expect("wraps", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert_eq!(wraps.len(), 1, "only the wrap for bob");
    let key = unwrap(
        &bob_lk,
        &wraps[0].wrapped,
        &conv,
        &wraps[0].owner,
        wraps[0].epoch,
        &b.id,
    )
    .unwrap();
    bob.send(&ask(AccountRequest::LogFetch {
        conv: conv.clone(),
        after: 0,
    }))
    .await;
    let ServerMessage::Account(AccountReply::LogPage { entries, more, .. }) =
        bob.expect("page", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert!(!more);
    assert_eq!(entries.len(), 1, "the zero-timer entry is not handed out");
    let (envelope, _) = open_entry(
        &key,
        &conv,
        &entries[0].sender,
        entries[0].epoch,
        &alice_lk.public(),
        &entries[0].ct,
    )
    .unwrap();
    assert_eq!(
        voipc_crypto::envelope::open_envelope(&envelope).text,
        "while you were away"
    );

    // Nobody else reads it, and wraps go to members only.
    let (mut carol, c, _) = register_with(&state, "carol").await;
    carol
        .send(&ask(AccountRequest::LogFetch {
            conv: conv.clone(),
            after: 0,
        }))
        .await;
    assert!(matches!(
        carol.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    let outsider = vec![WrapIn {
        recipient: c.id,
        wrapped: vec![0; 93],
    }];
    alice
        .send(&ask(AccountRequest::EpochPut {
            conv: conv.clone(),
            epoch: 2,
            wraps: outsider,
        }))
        .await;
    assert!(matches!(
        alice.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    let mut guest = connect(&state, "dan#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    guest
        .send(&ask(AccountRequest::LogFetch { conv, after: 0 }))
        .await;
    assert!(matches!(
        guest.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
}

#[tokio::test]
async fn a_relay_that_keeps_no_messages_refuses_them() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    // `cloud = false`, after the fact: the flag the operator sets.
    let mut relay = std::sync::Arc::try_unwrap(state)
        .ok()
        .expect("one owner")
        .accounts
        .take()
        .unwrap();
    std::sync::Arc::get_mut(&mut relay).unwrap().cloud = false;
    let mut s = ServerState::new(
        &ServerConfig::default(),
        ServerSettings::default(),
        Vec::new(),
        "t".into(),
    );
    s.accounts = Some(relay);
    let state = Arc::new(s);
    let (mut a, info) = register(&state, "erin").await;
    let conv = voipc_protocol::conv::dm_conv(&info.id, &[0xff; 16]);
    a.send(&ClientMessage::Account(AccountRequest::LogAppend {
        conv,
        epoch: 1,
        ct: vec![1; 40],
        ttl_secs: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        a.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!()
    };
    assert!(reason.contains("keeps no messages"), "{reason}");
}

#[tokio::test]
async fn a_dm_written_while_they_were_away_is_read_on_every_device_once() {
    use voipc_crypto::sync::{AccountSync, Event, Prefs};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, alice_signed) = register_with(&state, "alice").await;
    let (mut bob, b, bob_signed) = register_with(&state, "bob").await;
    let (mut sa, first) = AccountSync::start(&alice_signed, a.id, Default::default(), true);
    sa.set_protocol(PROTOCOL_VERSION);
    pump(&mut alice, &mut sa, first).await;
    let (mut sb, first) = AccountSync::start(&bob_signed, b.id, Default::default(), true);
    sb.set_protocol(PROTOCOL_VERSION);
    pump(&mut bob, &mut sb, first).await;
    drop(bob);

    // Off by default: nothing is kept until alice says so.
    let env = voipc_crypto::envelope::envelope("m1", "hi bob, while you were away", None);
    assert!(
        sa.send_dm(b.id, env.clone(), 1_700_000_000_000, None)
            .is_empty(),
        "opt-in"
    );
    let save = sa.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    pump(&mut alice, &mut sa, save).await;
    let out = sa.send_dm(b.id, env, 1_700_000_000_000, None);
    let events = pump(&mut alice, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );

    // Bob comes back: it is there, from alice, opened and proven.
    let (mut bob2, _, bob_signed2) = sign_in_password(&state, "bob").await;
    let (mut sb2, first) = AccountSync::start(&bob_signed2, b.id, Default::default(), true);
    sb2.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut bob2, &mut sb2, first).await;
    let got: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Message {
                envelope,
                from_me,
                peer,
                peer_name,
                ..
            } => Some((
                voipc_crypto::envelope::open_envelope(envelope).text,
                *from_me,
                *peer,
                peer_name.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        got,
        vec![(
            "hi bob, while you were away".to_string(),
            false,
            a.id,
            "alice".to_string()
        )]
    );
    // Read once: with this device's cursors it is not handed over again.
    let memory = sb2.memory();
    drop(bob2);
    let (mut bob3, _, bob_signed3) = sign_in_password(&state, "bob").await;
    let (mut sb3, first) = AccountSync::start(&bob_signed3, b.id, memory, true);
    sb3.set_protocol(PROTOCOL_VERSION);
    let again = pump(&mut bob3, &mut sb3, first).await;
    assert!(
        !again.iter().any(|e| matches!(e, Event::Message { .. })),
        "{again:?}"
    );
    // And alice's other device sees her own message as hers.
    drop(alice);
    let (mut alice2, _, alice_signed2) = sign_in_password(&state, "alice").await;
    let (mut sa2, first) = AccountSync::start(&alice_signed2, a.id, Default::default(), true);
    sa2.set_protocol(PROTOCOL_VERSION);
    let mine = pump(&mut alice2, &mut sa2, first).await;
    assert!(
        mine.iter()
            .any(|e| matches!(e, Event::Message { from_me: true, peer, .. } if *peer == b.id)),
        "{mine:?}"
    );
    assert!(
        sa2.prefs().cloud,
        "the choice followed her to the other device"
    );
}

/// Somebody online reads a kept message at once. It is what repairs a live
/// copy that missed them: they had just reloaded, or sit on no list the
/// writer sees.
#[tokio::test]
async fn a_message_kept_for_somebody_online_reaches_them_at_once() {
    use voipc_crypto::sync::{AccountSync, Event, Prefs};
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, alice_signed) = register_with(&state, "alice").await;
    let (mut bob, b, bob_signed) = register_with(&state, "bob").await;
    let (mut sa, first) = AccountSync::start(&alice_signed, a.id, Default::default(), true);
    sa.set_protocol(PROTOCOL_VERSION);
    pump(&mut alice, &mut sa, first).await;
    let (mut sb, first) = AccountSync::start(&bob_signed, b.id, Default::default(), true);
    sb.set_protocol(PROTOCOL_VERSION);
    pump(&mut bob, &mut sb, first).await;
    let save = sa.set_prefs(Prefs {
        cloud: true,
        asked: true,
    });
    pump(&mut alice, &mut sa, save).await;

    for text in ["one", "two"] {
        let env = voipc_crypto::envelope::envelope(text, text, None);
        let out = sa.send_dm(b.id, env, 1_700_000_000_000, None);
        pump(&mut alice, &mut sa, out).await;
        let events = pump(&mut bob, &mut sb, Vec::new()).await;
        let got: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                Event::Message { envelope, .. } => {
                    Some(voipc_crypto::envelope::open_envelope(envelope).text)
                }
                _ => None,
            })
            .collect();
        assert_eq!(got, vec![text.to_string()], "{events:?}");
    }
}

async fn fetch_raw(c: &mut Client, conv: &str, after: i64) -> (Vec<i64>, bool) {
    c.send(&ClientMessage::Account(AccountRequest::LogFetch {
        conv: conv.to_string(),
        after,
    }))
    .await;
    let ServerMessage::Account(AccountReply::LogPage { entries, more, .. }) = c
        .expect("page", |m| {
            matches!(m, ServerMessage::Account(AccountReply::LogPage { .. }))
        })
        .await
    else {
        panic!()
    };
    (entries.iter().map(|e| e.seq).collect(), more)
}

/// A browser reads back what it holds after every reload, not a year's log.
#[tokio::test]
async fn a_negative_fetch_starts_at_the_newest_entries_and_pages_on() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, _) = register_with(&state, "alice").await;
    let conv = voipc_protocol::conv::dm_conv(&a.id, &[0xee; 16]);
    let mut seqs = Vec::new();
    for _ in 0..5 {
        // Big enough that a page holds two
        let AccountReply::LogAppended { seq, .. } = append_raw(&mut alice, &conv, 16 * 1024).await
        else {
            panic!("appended")
        };
        seqs.push(seq);
    }
    let (first, more) = fetch_raw(&mut alice, &conv, -4).await;
    assert_eq!(first, seqs[1..3], "the oldest of the newest four, in order");
    assert!(more);
    let (rest, more) = fetch_raw(&mut alice, &conv, *first.last().unwrap()).await;
    assert_eq!(rest, seqs[3..5]);
    assert!(!more);
    // Fewer than asked for, or the most anybody could ask for: from the start
    for after in [-100, i64::MIN, 0] {
        assert_eq!(
            fetch_raw(&mut alice, &conv, after).await.0,
            seqs[..2],
            "{after}"
        );
    }
}

/// A kept copy carries the writer's account, and the live message goes out
/// under the alias: together they would tie the two for its reader.
#[tokio::test]
async fn nothing_is_kept_for_a_direct_message_written_under_a_pseudonym() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, _) = register_with(&state, "alice").await;
    let conv = voipc_protocol::conv::dm_conv(&a.id, &[0xee; 16]);
    assert!(matches!(
        append_raw(&mut alice, &conv, 8).await,
        AccountReply::LogAppended { .. }
    ));
    alice
        .send(&ClientMessage::CreateChannel {
            name: "masks".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: true,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: channel.channel_id,
            password: None,
        })
        .await;
    alice
        .expect("in the channel", |m| {
            matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == channel.channel_id)
        })
        .await;
    assert!(matches!(
        append_raw(&mut alice, &conv, 8).await,
        AccountReply::Error { request, reason } if request == "LogAppend" && reason.contains("pseudonym")
    ));
}

/// Reading a long log back must not refuse a message being written, nor the
/// other way round.
#[tokio::test]
async fn reading_the_log_has_its_own_budget() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut alice, a, _) = register_with(&state, "alice").await;
    let conv = voipc_protocol::conv::dm_conv(&a.id, &[0xee; 16]);
    let limiter = || voipc_relay_rate::RateLimiter::new(0.0, 0.0);
    for mut s in state.sessions.iter_mut() {
        s.account_rate = limiter();
    }
    assert!(
        matches!(append_raw(&mut alice, &conv, 8).await, AccountReply::Error { request, reason } if request == "LogAppend" && reason.contains("slow down"))
    );
    assert!(
        fetch_raw(&mut alice, &conv, 0).await.0.is_empty(),
        "still read"
    );
    for mut s in state.sessions.iter_mut() {
        s.account_rate = voipc_relay_rate::RateLimiter::new(30.0, 10.0);
        s.log_read_rate = limiter();
    }
    assert!(matches!(
        append_raw(&mut alice, &conv, 8).await,
        AccountReply::LogAppended { .. }
    ));
    alice
        .send(&ClientMessage::Account(AccountRequest::LogFetch {
            conv: conv.clone(),
            after: 0,
        }))
        .await;
    assert!(matches!(
        alice.expect("refused", |m| reply(m).is_some()).await,
        ServerMessage::Account(AccountReply::Error { request, reason }) if request == "LogFetch" && reason.contains("slow down")
    ));
}
