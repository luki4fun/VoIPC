//! Claiming a placeholder by signing in through Discord.

use super::*;

// ── Claiming ──

#[tokio::test]
async fn the_first_sign_in_may_rename_and_only_a_placeholder_is_asked() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "Dee.Dee", &[])]).await;
    let (asked, _, suggestion, problem) = at_the_name(&state, &subject, 1001).await;
    assert_eq!(suggestion, "dee_dee", "what the import called them");
    assert_eq!(problem, "");
    drop(asked);
    // The real thing, with a new name, through the client's machine
    let (_c, signed) = come(&state, &subject, 1001, &["deeper"]).await.unwrap();
    assert_eq!(signed.name, "deeper");
    let user = account(&state, "deeper").await;
    assert!(relay_of(&state)
        .store()
        .user_by_username("dee_dee")
        .await
        .unwrap()
        .is_none());
    assert_eq!(relay_of(&state).placeholder_id(1001), user.id);
    // A later sign-in is asked no such thing
    let again = sign_in_again(&state, &subject, 1001).await;
    assert!(again.is_ok(), "{:?}", again.err());

    // Nor is someone making a new account asked twice: `names` runs out on a second
    let (_c, s) = come(&state, &subject, 7007, &["newcomer"]).await.unwrap();
    assert_eq!(s.name, "newcomer");
}

/// A later sign-in, by hand: no name step comes before the keys.
async fn sign_in_again(
    state: &Arc<ServerState>,
    subject: &Mutex<String>,
    dc_id: u64,
) -> Result<(), String> {
    *subject.lock().unwrap() = dc_id.to_string();
    let (url, code, ticket) = open_page(state).await;
    browser(state, &url, &code).await;
    let first = provider_ask(
        AccountStart::ProviderResume { ticket },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    let mut c = open_raw(state, &first).await;
    match c.next().await {
        Some(ServerMessage::AuthStep(AuthStep::ProviderSigned { claim: false, .. })) => Ok(()),
        other => Err(format!("{other:?}")),
    }
}

#[tokio::test]
async fn a_rename_keeps_the_rules() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (mut c, mut m, _, _) = at_the_name(&state, &subject, 1001).await;
    let ClientMessage::AuthContinue(AuthContinue::ProviderSignup { altcha, ts, .. }) =
        m.provider_signup("deeper").unwrap()
    else {
        unreachable!()
    };
    // Taken, reserved, the wrong shape: each says so, and asks again
    // (a name of the move's alike whether there is such an account or not)
    for (name, says) in [
        ("ann", "taken"),
        ("adm1n", "reserved"),
        ("a b", "Only a-z"),
        ("dc-1002", "moved from Discord"),
    ] {
        c.send(&ClientMessage::AuthContinue(AuthContinue::ProviderSignup {
            name: name.into(),
            altcha: altcha.clone(),
            ts: ts.clone(),
        }))
        .await;
        let Some(ServerMessage::AuthStep(AuthStep::ProviderSignup {
            suggestion,
            problem,
            ..
        })) = c.next().await
        else {
            panic!("{name} was not refused")
        };
        assert_eq!(suggestion, "dee");
        assert!(problem.contains(says), "{name}: {problem}");
    }
    // The next try goes through. No puzzle is checked: this spends no sign-up
    c.send(&ClientMessage::AuthContinue(AuthContinue::ProviderSignup {
        name: "deeper".into(),
        altcha: String::new(),
        ts: String::new(),
    }))
    .await;
    assert!(matches!(
        c.next().await,
        Some(ServerMessage::AuthStep(AuthStep::ProviderSigned { claim: true, ref name, .. })) if name == "deeper"
    ));
    let log = relay_of(&state)
        .store()
        .audit_of(account(&state, "deeper").await.id, 10)
        .await
        .unwrap();
    assert!(log.iter().any(|e| e.event == "rename"), "{}", log.len());
}

/// The case that bricks an account: a vault bound to a name that is not its name.
#[tokio::test]
async fn a_claim_after_a_rename_elsewhere_is_refused() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    // One device has the old name in its vault, and sits at "First time here"
    let (mut a, mut ma, _, _) = at_the_name(&state, &subject, 1001).await;
    a.send(&ma.provider_signup("dee").unwrap()).await;
    let msg = a.next().await.unwrap();
    ma.on_message(&msg).unwrap();
    // Another renames
    let (mut b, mut mb, _, _) = at_the_name(&state, &subject, 1001).await;
    b.send(&mb.provider_signup("deeper").unwrap()).await;
    let msg = b.next().await.unwrap();
    mb.on_message(&msg).unwrap();

    ma.provider_claim_key().unwrap();
    let Step::Send(claim) = ma.provider_claim().unwrap().remove(0) else {
        panic!("no claim")
    };
    a.send(&claim).await;
    let Some(ServerMessage::AuthError { reason }) = a.next().await else {
        panic!("a vault under the old name went through")
    };
    assert!(reason.contains("name changed"), "{reason}");
    let user = account(&state, "deeper").await;
    assert!(
        relay_of(&state).vault(user.id).await.unwrap().is_empty(),
        "not stored"
    );
    assert!(relay_of(&state).identity(user.id).await.unwrap().is_none());

    // The control: under the name it has, it goes through, and opens with its key
    let key = mb.provider_claim_key().unwrap();
    let steps = mb.provider_claim().unwrap();
    for s in steps {
        match s {
            Step::Send(out) => b.send(&out).await,
            Step::Keys => {
                let ik = mb.identity().unwrap().public_key().serialize().to_vec();
                let bundle = PreKeyBundleData {
                    identity_key: ik,
                    ..bundle()
                };
                b.send(&mb.keys(bundle)).await;
            }
            _ => {}
        }
    }
    b.expect("in", |m| {
        matches!(
            m,
            ServerMessage::Authenticated {
                account: Some(_),
                ..
            }
        )
    })
    .await;
    let key = voipc_crypto::account::recovery_parse(&key).unwrap();
    drop(b);
    tokio::time::sleep(Duration::from_millis(100)).await;
    *subject.lock().unwrap() = "1001".into();
    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let (_c, again) = sign_in(&state, ticket, Choice::Recovery(key))
        .await
        .unwrap();
    assert_eq!(again.name, "deeper");
}

#[tokio::test]
async fn no_rename_once_opened() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (mut a, mut ma, _, _) = at_the_name(&state, &subject, 1001).await;
    let (_b, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    a.send(&ma.provider_signup("deeper").unwrap()).await;
    let Some(ServerMessage::AuthError { reason }) = a.next().await else {
        panic!("renamed something opened")
    };
    assert!(reason.contains("opened just now"), "{reason}");
    account(&state, "dee").await;
}

#[tokio::test]
async fn a_reclaimed_placeholder_keeps_its_name_and_is_not_swept() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    drop(c);
    let relay = relay_of(&state);
    let user = account(&state, "dee").await;
    relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
    sql(
        &state,
        &format!(
            "UPDATE voipc_placeholders SET imported_at = imported_at - {}",
            100 * DAY
        ),
    )
    .await;
    assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 0);
    account(&state, "dee").await;
    // `names` is empty: being asked would end this
    let (_c, signed) = come(&state, &subject, 1001, &[]).await.unwrap();
    assert_eq!(signed.name, "dee");
}

#[tokio::test]
async fn a_claim_sets_claimed_with_the_identity() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let claimed =
        "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders WHERE claimed_at IS NOT NULL";
    assert_eq!(count(&state, claimed).await, 0);
    let (_c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    assert_eq!(count(&state, claimed).await, 1);
    let relay = relay_of(&state);
    let id = account(&state, "dee").await.id;
    assert_eq!(
        relay.identity(id).await.unwrap().unwrap(),
        signed.identity.public_key().serialize().to_vec()
    );
    assert!(!relay.placeholder_open(id).await.unwrap());
}

#[tokio::test]
async fn a_banned_row_cannot_sign_in_link_or_sign_up() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let done = bans(&mut ann, run, &[1001]).await;
    assert_eq!(done, (1, 0, vec![]));
    let banned = account(&state, "dc-1001").await;
    assert_eq!(banned.status, l4f_accounts::model::UserStatus::Disabled);
    let refused = come(&state, &subject, 1001, &["evader"])
        .await
        .err()
        .unwrap();
    assert_eq!(refused, "That account cannot sign in here.");
    assert!(relay_of(&state)
        .store()
        .user_by_username("evader")
        .await
        .unwrap()
        .is_none());

    // Linking it to an account they make otherwise: refused
    let (mut c, _, _) = register_with(&state, "evader").await;
    password_again(&mut c, &state, "evader").await;
    c.send(&ClientMessage::Account(AccountRequest::ProviderStart {
        kind: ProviderKind::Discord,
        link: true,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    let ServerMessage::Account(AccountReply::ProviderBrowser { url, code }) =
        c.expect("page", |m| reply(m).is_some()).await
    else {
        panic!("no page")
    };
    browser(&state, &url, &code).await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        c.expect("refused", |m| reply(m).is_some()).await
    else {
        panic!("linked a banned Discord account")
    };
    assert!(reason.contains("linked to another account"), "{reason}");
}

#[tokio::test]
async fn a_ban_takes_a_waiting_row_and_never_someone_who_opened_one() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    let waiting_one = ImportMember {
        shown_as: "Nick".into(),
        ..member(1001, "waits", &[11])
    };
    members(
        &mut ann,
        run,
        vec![waiting_one, member(1002, "opened", &[])],
    )
    .await;
    come(&state, &subject, 1002, &["opened"]).await.unwrap();
    let (_w, wendy, _) = register_with(&state, "wendy").await;
    link_directly(&state, AccountId(wendy.id), "1003").await;
    assert_eq!(waiting(&mut ann).await.len(), 1, "the control");

    let (made, converted, claimed) = bans(&mut ann, run, &[1001, 1002, 1003, 1004]).await;
    assert_eq!((made, converted), (1, 1));
    assert_eq!(claimed, ["opened", "wendy"]);
    let waits = account(&state, "dc-1001").await;
    assert_eq!(waits.status, l4f_accounts::model::UserStatus::Disabled);
    assert_eq!(
        relay_of(&state).profiles(&[waits.id.0]).await.unwrap()[0].name,
        None
    );
    assert!(
        waiting(&mut ann).await.is_empty(),
        "a banned row waits for nothing"
    );
    for name in ["opened", "wendy"] {
        let u = account(&state, name).await;
        assert_eq!(u.status, l4f_accounts::model::UserStatus::Active, "{name}");
    }
    // A second run changes nothing, and squats on no name
    let again = bans(&mut ann, run, &[1001, 1004]).await;
    assert_eq!(again, (0, 0, vec![]));
    assert_eq!(
        account(&state, "dc-1004").await.status,
        l4f_accounts::model::UserStatus::Disabled
    );

    // A member list naming a banned row changes nothing either
    let done = members(&mut ann, run, vec![member(1004, "back", &[11])]).await;
    assert_eq!(done.failed, ["back"]);
    assert!(!groups_of(&state, "dc-1004")
        .await
        .contains(&"mods".to_string()));
}

/// W2-23: a run stopped between marking a waiting row banned and renaming it. The
/// next run saw it banned and skipped the rename, so it squatted on the real name.
#[tokio::test]
async fn a_ban_stopped_before_its_rename_is_renamed_by_the_next_run() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let waiting_one = ImportMember {
        shown_as: "Nick".into(),
        ..member(1001, "waits", &[])
    };
    members(&mut ann, run, vec![waiting_one]).await;
    let id = account(&state, "waits").await.id;
    // Where it stopped: marked, and nothing after
    sql(
        &state,
        "UPDATE voipc_placeholders SET banned = TRUE WHERE dc_id = 1001",
    )
    .await;
    let (made, converted, _) = bans(&mut ann, run, &[1001]).await;
    assert_eq!((made, converted), (0, 0), "marked already");
    let user = account(&state, "dc-1001").await;
    assert_eq!(user.id, id);
    assert_eq!(
        relay_of(&state).profiles(&[id.0]).await.unwrap()[0].name,
        None,
        "and the nickname gone"
    );
    assert!(relay_of(&state)
        .store()
        .user_by_username("waits")
        .await
        .unwrap()
        .is_none());
    // Named, it is left alone from then on
    assert_eq!(bans(&mut ann, run, &[1001]).await, (0, 0, vec![]));
    assert_eq!(account(&state, "dc-1001").await.id, id);
}

#[tokio::test]
async fn a_lifted_ban_stays_lifted_and_someones_own_exit_does_not_stop_one() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let exclude = |id: u64, own: bool| {
        format!(
            "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES ({id}, {}, {}, 1)",
            own as i32, own as i32
        )
    };
    sql(&state, &exclude(1001, false)).await;
    sql(&state, &exclude(1002, true)).await;
    let (made, _, _) = bans(&mut ann, run, &[1001, 1002]).await;
    assert_eq!(made, 1);
    assert!(relay_of(&state)
        .store()
        .user_by_username("dc-1001")
        .await
        .unwrap()
        .is_none());
    account(&state, "dc-1002").await;
}

#[tokio::test]
async fn whoever_is_left_out_gets_no_account_and_their_neighbour_does() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    sql(
        &state,
        "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES (1001, 0, 0, 1), (1002, 1, 1, 1)",
    )
    .await;
    let done = members(
        &mut ann,
        run,
        vec![
            member(1001, "held", &[]),
            member(1002, "out", &[]),
            member(1003, "neighbour", &[]),
        ],
    )
    .await;
    assert_eq!((done.left_out, done.made), (2, 1), "{done:?}");
    for name in ["held", "out"] {
        assert!(relay_of(&state)
            .store()
            .user_by_username(name)
            .await
            .unwrap()
            .is_none());
    }
    account(&state, "neighbour").await;
}

// ── What the review of the move found ──

/// The Banned filter is `*`'s: being on it must not name anyone.
#[tokio::test]
async fn a_row_that_turned_out_banned_keeps_none_of_their_names() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let mallory = ImportMember {
        shown_as: "Nick".into(),
        ..member(1001, "mallory", &[])
    };
    members(&mut ann, run, vec![mallory]).await;
    let was = relay_of(&state).placeholder_id(1001);
    assert_eq!(bans(&mut ann, run, &[1001]).await, (0, 1, vec![]));
    assert!(relay_of(&state)
        .store()
        .user_by_username("mallory")
        .await
        .unwrap()
        .is_none());
    let now = account(&state, "dc-1001").await;
    assert_eq!(now.id, was);
    assert_eq!(now.display_name, "dc-1001");
    assert_eq!(now.status, l4f_accounts::model::UserStatus::Disabled);
    let held = relay_of(&state)
        .store()
        .credential(&Kind::Discord.credential_kind(), b"1001")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held.name, "dc-1001");
    // Sent again, it is settled
    assert_eq!(bans(&mut ann, run, &[1001]).await, (0, 0, vec![]));

    // Its name taken: the one nobody can tell in advance
    members(&mut ann, run, vec![member(1002, "morgan", &[])]).await;
    chose_before(&state, "dc-1002").await;
    assert_eq!(bans(&mut ann, run, &[1002]).await, (0, 1, vec![]));
    let keyed = relay_of(&state).placeholder_id(1002).0;
    let second = format!("dc-1002-{:02x}{:02x}", keyed[0], keyed[1]);
    let morgan = account(&state, &second).await;
    assert_eq!(morgan.id, relay_of(&state).placeholder_id(1002));
    assert_eq!(morgan.display_name, second);

    // Both taken: disabled all the same, and the owner is told
    members(&mut ann, run, vec![member(1003, "nell", &[])]).await;
    let keyed = relay_of(&state).placeholder_id(1003).0;
    chose_before(&state, "dc-1003").await;
    chose_before(&state, &format!("dc-1003-{:02x}{:02x}", keyed[0], keyed[1])).await;
    let r = op(
        &mut ann,
        AdminOp::ImportBans {
            run,
            bans: vec![ImportBan { dc_id: 1003 }],
        },
        None,
    )
    .await;
    let AccountReply::Admin(AdminReply::ImportBansDone {
        converted,
        names_kept,
        ..
    }) = r
    else {
        panic!("{r:?}")
    };
    assert_eq!((converted, names_kept), (1, vec!["nell".to_string()]));
    let nell = account(&state, "nell").await;
    assert_eq!(nell.status, l4f_accounts::model::UserStatus::Disabled);
}

/// Signed in with what a claim left: a device key, no password, no code.
async fn remembered(
    state: &Arc<ServerState>,
    mut c: Client,
    signed: &voipc_crypto::account::SignedIn,
    name: &str,
) -> Client {
    use voipc_crypto::account::DeviceEnrol;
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
    drop(c);
    let (mut m, first) = SignIn::start(
        name,
        Method::Device {
            key: enrol.key,
            relay_id: signed.relay_id,
            dek: signed.vault.dek(),
        },
        PROTOCOL_VERSION,
        APP_VERSION,
    );
    m.bind(Binding::Tls(TEST_BIND));
    let mut c = open_raw(state, &first).await;
    drive(&mut c, &mut m).await.unwrap();
    c
}

/// Asks to turn codes on, with the code right: what the relay says of that.
async fn codes_on(c: &mut Client) -> (AccountReply, String, String) {
    c.send(&ClientMessage::Account(AccountRequest::TotpSetup))
        .await;
    let ServerMessage::Account(AccountReply::TotpSetup { secret, sealed, .. }) =
        c.expect("TotpSetup", |m| reply(m).is_some()).await
    else {
        panic!("TotpSetup")
    };
    let key = l4f_accounts::totp::base32_decode(&secret).unwrap();
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&key, l4f_accounts::util::now() / 30)
    );
    c.send(&ClientMessage::Account(AccountRequest::TotpEnable {
        sealed: sealed.clone(),
        code: code.clone(),
    }))
    .await;
    let ServerMessage::Account(r) = c.expect("answer", |m| reply(m).is_some()).await else {
        unreachable!()
    };
    (r, code, sealed)
}

/// Someone back the next day on a remembered device: the owner's OK waits for their
/// codes, and the way to those must not ask for a password they do not have.
#[tokio::test]
async fn someone_who_came_from_discord_can_turn_codes_on_from_a_remembered_device() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![member(1001, "dan", &[11])]).await;
    let (c, signed) = come(&state, &subject, 1001, &["dan"]).await.unwrap();
    let mut c = remembered(&state, c, &signed, "dan").await;
    let dan = account(&state, "dan").await;
    let r = op(
        &mut ann,
        AdminOp::PowerAnswer {
            id: dan.id.0,
            group: "mods-power".into(),
            grant: true,
        },
        Some(code(&secret)),
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
    settled(&mut c).await;
    let power = |state: &ServerState| {
        let sid = sid_of(state, dan.id.0);
        let session = state.sessions.get(&sid).unwrap();
        session.can(Powers::KICK)
    };
    assert!(!power(&state), "it waits for codes");

    let (r, code_now, sealed) = codes_on(&mut c).await;
    let AccountReply::Error { request, reason } = r else {
        panic!("{r:?}")
    };
    assert_eq!(request, "TotpEnable");
    assert_eq!(
        reason,
        "Confirm it's you with a provider you have linked first."
    );
    assert!(!power(&state));

    prove_with_discord(&state, &mut c).await;
    c.send(&ClientMessage::Account(AccountRequest::TotpEnable {
        sealed,
        code: code_now,
    }))
    .await;
    let msg = c.expect("TotpEnabled", |m| reply(m).is_some()).await;
    assert!(
        matches!(
            msg,
            ServerMessage::Account(AccountReply::TotpEnabled { .. })
        ),
        "{msg:?}"
    );
    settled(&mut c).await;
    assert!(power(&state), "the owner's OK, in effect");
}

/// The control for the words: someone with a password has that way, and keeps its words.
#[tokio::test]
async fn someone_with_a_password_is_told_to_use_it_for_codes() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (c, _, signed) = register_with(&state, "wendy").await;
    let mut c = remembered(&state, c, &signed, "wendy").await;
    let (r, _, _) = codes_on(&mut c).await;
    let AccountReply::Error { reason, .. } = r else {
        panic!("{r:?}")
    };
    assert_eq!(reason, "Sign in with your password again to turn codes on.");
}
