use super::*;
use sha2::Digest;
use voipc_protocol::types::{ProfileInfo, MAX_PROFILE_PICTURE};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really";

async fn answer(c: &mut Client, request: AccountRequest) -> AccountReply {
    c.send(&ClientMessage::Account(request)).await;
    let ServerMessage::Account(r) = c
        .expect("the answer", |m| {
            matches!(
                m,
                ServerMessage::Account(AccountReply::ProfileDone)
                    | ServerMessage::Account(AccountReply::Error { .. })
            )
        })
        .await
    else {
        unreachable!()
    };
    r
}

async fn name_is(c: &mut Client, name: &str) -> AccountReply {
    answer(
        c,
        AccountRequest::ProfileSet {
            name: Some(name.into()),
        },
    )
    .await
}

async fn profiles(c: &mut Client) -> Vec<ProfileInfo> {
    let ServerMessage::Profiles { profiles } = c
        .expect("profiles", |m| matches!(m, ServerMessage::Profiles { .. }))
        .await
    else {
        unreachable!()
    };
    profiles
}

async fn asked(c: &mut Client, accounts: &[[u8; 16]]) -> Vec<ProfileInfo> {
    c.send(&ClientMessage::ProfilesGet {
        accounts: accounts.to_vec(),
    })
    .await;
    profiles(c).await
}

async fn picture(c: &mut Client, hash: [u8; 32]) -> Vec<u8> {
    c.send(&ClientMessage::ProfilePictureGet { hash }).await;
    let ServerMessage::ProfilePicture { image, .. } = c
        .expect("the picture", |m| {
            matches!(m, ServerMessage::ProfilePicture { .. })
        })
        .await
    else {
        unreachable!()
    };
    image
}

#[tokio::test]
async fn anyone_may_read_online_or_not_and_no_account_reads_as_no_profile() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai) = register(&state, "ann").await;
    assert!(matches!(
        name_is(&mut ann, "Ann Example").await,
        AccountReply::ProfileDone
    ));
    drop(ann);
    while state.account_sessions.contains_key(&ai.id) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let mut guest = connect(&state, "guest#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    let got = asked(&mut guest, &[ai.id, [7; 16]]).await;
    assert_eq!(got[0].name.as_deref(), Some("Ann Example"), "ann has left");
    assert_eq!(got[1].account, [7; 16]);
    assert_eq!(got[1].name, None);
}

#[tokio::test]
async fn too_many_at_once_are_not_read() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai) = register(&state, "ann").await;
    ann.send(&ClientMessage::ProfilesGet {
        accounts: vec![[1; 16]; 65],
    })
    .await;
    assert_eq!(asked(&mut ann, &[ai.id]).await.len(), 1);
}

#[tokio::test]
async fn a_name_cannot_pass_for_someone_elses() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_bob, _) = register(&state, "bobby").await;
    let (_bill, _) = register(&state, "bill").await;
    let (mut ann, ai) = register(&state, "ann").await;
    // This is about the names, not how many are tried
    let sid = *state.account_sessions.get(&ai.id).unwrap();
    state.sessions.get_mut(&sid).unwrap().state_change_rate =
        voipc_relay_rate::RateLimiter::new(100.0, 100.0);
    state.sessions.get_mut(&sid).unwrap().account_rate =
        voipc_relay_rate::RateLimiter::new(100.0, 100.0);
    for bad in [
        "@bobby",
        "bobby",
        "BOBBY",
        "bobby\u{2800}",
        "bobby\u{E0061}",
        "bobby#1234 \u{2800}",
        "bobby\u{1BCA0}",
        "b\u{34F}obby",
        "bobby\u{FE0F}",
        "\u{FF20}bobby",
        "\u{FE6B}bobby",
        "bobby\u{FF03}1234",
        "Bobby @bobby",
        "Support @alice",
        "\u{2800}",
        "b\u{043E}bby", // a Cyrillic o
        "bobby#1234",
        "Admin\u{202E}nimdA",
        "a\u{200B}b",
        &"x".repeat(33),
        // The move's names, whether anyone has one or not (W1-30)
        "dc-1003",
        "DC-5",
        "d\u{0441}-5",
        // Drawn alike, or with a mark after it
        "biII",
        "bobby.",
        "- bobby -",
        // Names people trust, which no account may have either
        "Admin",
        "M0derator",
        "Support!",
    ] {
        let r = name_is(&mut ann, bad).await;
        assert!(matches!(r, AccountReply::Error { .. }), "{bad:?}: {r:?}");
    }
    for fine in [
        "dc-fan",
        "\u{2764}\u{FE0F} Ann",
        "\u{1F469}\u{200D}\u{1F4BB} Ann",
        "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}",
        "ann",
        "ANN",
        "Ann.",
        "Administrative Ann",
        "Jürgen",
        "Ann Example",
        "Bob the builder",
        "日本語の名前",
    ] {
        let r = name_is(&mut ann, fine).await;
        assert!(matches!(r, AccountReply::ProfileDone), "{fine:?}: {r:?}");
    }
    name_is(&mut ann, "  ").await;
    assert_eq!(
        asked(&mut ann, &[ai.id]).await[0].name,
        None,
        "blank clears"
    );
}

#[tokio::test]
async fn saying_the_same_again_tells_nobody_and_changing_it_over_and_over_is_stopped() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai) = register(&state, "ann").await;
    name_is(&mut ann, "Same").await;
    let relay = state.accounts.clone().unwrap();
    let sid = *state.account_sessions.get(&ai.id).unwrap();
    // Its budget at nothing: a repeat needs none of it
    state.sessions.get_mut(&sid).unwrap().state_change_rate =
        voipc_relay_rate::RateLimiter::new(1.0, 0.0);
    assert!(matches!(
        name_is(&mut ann, "Same").await,
        AccountReply::ProfileDone
    ));
    assert!(matches!(
        name_is(&mut ann, "Other").await,
        AccountReply::ProfileDone
    ));
    assert!(matches!(
        name_is(&mut ann, "Third").await,
        AccountReply::Error { .. }
    ));
    assert_eq!(
        relay.profiles(&[ai.id]).await.unwrap()[0].name.as_deref(),
        Some("Other")
    );
}

#[test]
fn a_servers_name_may_not_read_as_an_address_in_any_of_its_words() {
    use crate::accounts::profile::server_name_ok as ok;
    for bad in [
        "ivy.l4f.cc",
        "10.0.0.1:9987",
        "10.0.0.1",
        "chat.example.org (official)",
        "voipc.example.com :443",
        "[::1]:9987",
        "the real ivy.l4f.cc",
    ] {
        assert!(ok(bad).is_err(), "{bad}");
    }
    for fine in ["Night Owls", "v1.2 Night Owls", "St. Pauli", "Dr. Who & co"] {
        assert!(ok(fine).is_ok(), "{fine}");
    }
}

#[test]
fn the_address_test_agrees_with_the_clients_on_one_list() {
    // The same list is in client/src/lib/profile-rules.test.ts
    let text = include_str!("../../../../../client/src/lib/address-shapes.json");
    let shapes: serde_json::Value = serde_json::from_str(text).unwrap();
    for (want, list) in [(false, "fine"), (true, "address")] {
        for name in shapes[list].as_array().unwrap() {
            let name = name.as_str().unwrap();
            assert_eq!(
                crate::accounts::profile::server_name_ok(name).is_err(),
                want,
                "{name}"
            );
        }
    }
}

/// Sets a name, and what the account itself heard before the answer.
async fn told_itself(c: &mut Client, name: &str) -> Option<String> {
    c.send(&ClientMessage::Account(AccountRequest::ProfileSet {
        name: Some(name.into()),
    }))
    .await;
    let mut told = None;
    loop {
        match c.next().await.expect("connected") {
            ServerMessage::Profiles { profiles } => told = profiles[0].name.clone(),
            ServerMessage::Account(AccountReply::ProfileDone) => return told,
            _ => {}
        }
    }
}

#[tokio::test]
async fn a_change_goes_to_everyone_and_ties_the_account_to_no_channel() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai) = register(&state, "ann").await;
    let (mut bob, _) = register(&state, "bob").await;
    while state.channels.read().await[&0].members.len() < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(matches!(
        name_is(&mut ann, "Annie").await,
        AccountReply::ProfileDone
    ));
    assert_eq!(profiles(&mut bob).await[0].name.as_deref(), Some("Annie"));

    // W3-21: someone in no channel of hers sees her row too (a public roster, her old
    // messages), and hears it as everyone does
    let mut dave = connect(&state, "dave#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    state
        .channels
        .write()
        .await
        .get_mut(&0)
        .unwrap()
        .members
        .remove(&dave_id(&state));
    assert_eq!(
        told_itself(&mut ann, "Annie 2").await.as_deref(),
        Some("Annie 2"),
        "its own other tabs and panels hear it all the same"
    );
    assert_eq!(
        profiles(&mut dave).await[0].name.as_deref(),
        Some("Annie 2")
    );
    assert_eq!(profiles(&mut bob).await[0].name.as_deref(), Some("Annie 2"));

    // A channel that hides its people, or names them by alias: the change goes to all
    // alike, so it puts a name to none of its rows
    for (hide, alias, name) in [(true, false, "Annie 3"), (false, true, "Annie 4")] {
        {
            let mut channels = state.channels.write().await;
            let general = channels.get_mut(&0).unwrap();
            general.info.hide_members = hide;
            general.info.anonymous = alias;
        }
        assert!(matches!(
            name_is(&mut ann, name).await,
            AccountReply::ProfileDone
        ));
        for c in [&mut bob, &mut dave] {
            let got = profiles(c).await;
            assert_eq!(
                (got[0].account, got[0].name.as_deref()),
                (ai.id, Some(name))
            );
        }
    }
}

/// The guest's user id, for taking it out of General by hand.
fn dave_id(state: &ServerState) -> u32 {
    let sid = *state.username_to_session.get("dave#1234").unwrap();
    state.sessions.get(&sid).unwrap().user_id
}

#[tokio::test]
async fn a_picture_is_a_small_png_or_webp_and_is_fetched_by_its_hash() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, ai) = register(&state, "ann").await;
    let set = |image: Option<Vec<u8>>| AccountRequest::ProfilePictureSet { image };

    for bad in [
        b"GIF89a.....".to_vec(),
        b"<svg onload=x>".to_vec(),
        Vec::new(),
        [PNG, &vec![0; MAX_PROFILE_PICTURE]].concat(),
    ] {
        let r = answer(&mut ann, set(Some(bad))).await;
        assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
    }
    let webp = b"RIFF\0\0\0\0WEBPrest".to_vec();
    assert!(matches!(
        answer(&mut ann, set(Some(webp))).await,
        AccountReply::ProfileDone
    ));
    assert!(matches!(
        answer(&mut ann, set(Some(PNG.to_vec()))).await,
        AccountReply::ProfileDone
    ));
    let hash = asked(&mut ann, &[ai.id]).await[0].picture.unwrap();
    assert_eq!(hash, <[u8; 32]>::from(sha2::Sha256::digest(PNG)));
    assert_eq!(picture(&mut ann, hash).await, PNG);
    assert!(
        picture(&mut ann, [3; 32]).await.is_empty(),
        "no such picture"
    );

    assert!(matches!(
        answer(&mut ann, set(None)).await,
        AccountReply::ProfileDone
    ));
    assert_eq!(asked(&mut ann, &[ai.id]).await[0].picture, None);
    assert!(picture(&mut ann, hash).await.is_empty(), "gone, not hidden");
}

async fn op(c: &mut Client, id: [u8; 16]) -> ServerMessage {
    c.send(&admin_op(
        AdminOp::ProfileReset {
            id,
            name: true,
            picture: true,
        },
        None,
    ))
    .await;
    c.expect("the answer", |m| {
        matches!(
            m,
            ServerMessage::Account(AccountReply::ProfileDone)
                | ServerMessage::Account(AccountReply::Error { .. })
        )
    })
    .await
}

fn code(secret: &[u8], ahead: i64) -> String {
    format!(
        "{:06}",
        l4f_accounts::totp::code_at(secret, l4f_accounts::util::now() / 30 + ahead)
    )
}

async fn server_op(c: &mut Client, op: AdminOp, code: Option<String>) -> ServerMessage {
    c.send(&admin_op(op, code)).await;
    c.expect("the answer", |m| {
        matches!(
            m,
            ServerMessage::Account(AccountReply::ProfileDone)
                | ServerMessage::Account(AccountReply::Admin(AdminReply::StepUp))
                | ServerMessage::Account(AccountReply::Error { .. })
        )
    })
    .await
}

async fn told(c: &mut Client) -> (String, String, Option<[u8; 32]>) {
    let ServerMessage::ServerProfile {
        name,
        description,
        icon,
    } = c
        .expect("the server profile", |m| {
            matches!(m, ServerMessage::ServerProfile { .. })
        })
        .await
    else {
        unreachable!()
    };
    (name, description, icon)
}

#[tokio::test]
async fn an_admin_names_the_server_with_a_fresh_code_and_everybody_hears() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let (mut bob, _) = register(&state, "bob").await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut guest = connect(&state, "guest#1234", lo).await;
    // Or its own first look at the profile would come after the change's
    settled(&mut guest).await;
    let set = || AdminOp::ServerProfileSet {
        name: "Night Owls".into(),
        description: "Second home.\nBe kind.".into(),
    };

    let r = server_op(&mut bob, set(), None).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::Error { .. })),
        "{r:?}"
    );
    let r = server_op(&mut ann, set(), None).await;
    assert!(
        matches!(
            r,
            ServerMessage::Account(AccountReply::Admin(AdminReply::StepUp))
        ),
        "{r:?}"
    );
    for bad in [
        "ivy.l4f.cc",
        "10.0.0.1:9987",
        "evil\u{202E}",
        &"x".repeat(33),
    ] {
        let op = AdminOp::ServerProfileSet {
            name: bad.into(),
            description: String::new(),
        };
        let r = server_op(&mut ann, op, Some(code(&secret, 1))).await;
        assert!(
            matches!(r, ServerMessage::Account(AccountReply::Error { .. })),
            "{bad:?}: {r:?}"
        );
    }
    let r = server_op(&mut ann, set(), Some(code(&secret, 1))).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::ProfileDone)),
        "{r:?}"
    );
    assert_eq!(told(&mut guest).await.0, "Night Owls");

    // Within the code's ten minutes: no second one
    let icon = PNG.to_vec();
    let r = server_op(&mut ann, AdminOp::ServerIconSet { image: Some(icon) }, None).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::ProfileDone)),
        "{r:?}"
    );
    let (_, _, hash) = told(&mut guest).await;
    let hash = hash.expect("an icon");
    assert_eq!(
        picture(&mut guest, hash).await,
        PNG,
        "fetched as a picture is"
    );

    let mut late = connect(&state, "late#1234", lo).await;
    let (name, description, icon) = told(&mut late).await;
    assert_eq!(name, "Night Owls");
    assert_eq!(description, "Second home.\nBe kind.");
    assert_eq!(icon, Some(hash));

    let r = server_op(&mut ann, AdminOp::ServerIconSet { image: None }, None).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::ProfileDone)),
        "{r:?}"
    );
    assert_eq!(told(&mut guest).await.2, None);
    assert!(picture(&mut guest, hash).await.is_empty(), "gone");
}

#[tokio::test]
async fn a_relay_without_accounts_names_itself_in_its_settings_held_to_the_same_rules() {
    let mut state = ServerState::new(
        &ServerConfig::default(),
        ServerSettings {
            server_name: Some("Night Owls".into()),
            server_description: Some("Be kind.".into()),
            ..Default::default()
        },
        Vec::new(),
        "test-admin-token".into(),
    );
    let ServerMessage::ServerProfile {
        name,
        description,
        icon,
    } = crate::accounts::profile::server_profile(&state).await
    else {
        unreachable!()
    };
    assert_eq!(
        (name.as_str(), description.as_str(), icon),
        ("Night Owls", "Be kind.", None)
    );

    state.settings.server_name = Some("ivy.l4f.cc".into());
    let ServerMessage::ServerProfile { name, .. } =
        crate::accounts::profile::server_profile(&state).await
    else {
        unreachable!()
    };
    assert_eq!(name, "", "a bad one reads as none");
}

#[tokio::test]
async fn a_reset_needs_the_privilege_spares_who_holds_more_and_is_written_down() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "wardens", None, &["voipc:profiles"]).await;
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    let (mut bob, bi) = register(&state, "bob").await;
    name_is(&mut bob, "Rude Name").await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    name_is(&mut ann, "The Owner").await;

    let refused =
        |m: &ServerMessage| matches!(m, ServerMessage::Account(AccountReply::Error { .. }));

    assert!(refused(&op(&mut kim, bi.id).await), "holds nothing yet");
    give(&state, ki.id, "wardens", true).await;
    assert!(!refused(&op(&mut kim, bi.id).await));
    assert_eq!(asked(&mut kim, &[bi.id]).await[0].name, None);
    assert!(refused(&op(&mut kim, ai.id).await), "the owner holds more");
    assert_eq!(
        asked(&mut kim, &[ai.id]).await[0].name.as_deref(),
        Some("The Owner")
    );

    // Clearing nothing is refused, and writes nothing
    let nothing = AdminOp::ProfileReset {
        id: bi.id,
        name: false,
        picture: false,
    };
    kim.send(&admin_op(nothing, None)).await;
    assert!(refused(&kim.expect("the answer", admin_answer).await));

    let relay = state.accounts.clone().unwrap();
    let audit = relay.store().audit_of(AccountId(bi.id), 50).await.unwrap();
    assert!(
        audit
            .iter()
            .any(|e| e.event == "profile_reset" && e.ip.is_empty()),
        "written down, without the mod's address"
    );
}

/// A warden with codes, and someone who chose a name and a picture.
async fn warden_and_rude(state: &Arc<ServerState>) -> (Client, Client, [u8; 16], [u8; 32]) {
    group(state, "wardens", None, &["voipc:profiles"]).await;
    let (mut kim, ki) = register(state, "kim").await;
    totp_on(&mut kim).await;
    give(state, ki.id, "wardens", true).await;
    let (mut bob, bi) = register(state, "bob").await;
    name_is(&mut bob, "Rude Name").await;
    let set = AccountRequest::ProfilePictureSet {
        image: Some(PNG.to_vec()),
    };
    assert!(matches!(
        answer(&mut bob, set).await,
        AccountReply::ProfileDone
    ));
    let hash = asked(&mut bob, &[bi.id]).await[0].picture.unwrap();
    (kim, bob, bi.id, hash)
}

fn says_nothing_about(told: &[ProfileInfo], account: [u8; 16]) {
    assert_eq!(told[0].account, account);
    assert_eq!(told[0].name, None);
    assert_eq!(told[0].picture, None);
}

#[tokio::test]
async fn a_reset_of_someone_gone_reaches_everyone_connected() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut kim, bob, id, hash) = warden_and_rude(&state).await;
    drop(bob);
    while state.account_sessions.contains_key(&id) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (mut cara, _) = register(&state, "cara").await;
    assert_eq!(
        asked(&mut cara, &[id]).await[0].name.as_deref(),
        Some("Rude Name"),
        "what her screen holds"
    );
    let mut guest = connect(&state, "guest#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    settled(&mut guest).await;

    assert!(matches!(
        op(&mut kim, id).await,
        ServerMessage::Account(AccountReply::ProfileDone)
    ));
    says_nothing_about(&profiles(&mut cara).await, id);
    says_nothing_about(&profiles(&mut guest).await, id);
    assert!(
        picture(&mut cara, hash).await.is_empty(),
        "gone, not hidden"
    );
}

#[tokio::test]
async fn a_reset_is_told_the_same_wherever_they_stand() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut kim, mut bob, id, _) = warden_and_rude(&state).await;
    let (mut cara, _) = register(&state, "cara").await;
    let mut guest = connect(&state, "guest#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    settled(&mut guest).await;
    state
        .channels
        .write()
        .await
        .get_mut(&0)
        .unwrap()
        .info
        .hide_members = true;
    settled(&mut bob).await;

    assert!(matches!(
        op(&mut kim, id).await,
        ServerMessage::Account(AccountReply::ProfileDone)
    ));
    for c in [&mut bob, &mut cara, &mut guest] {
        says_nothing_about(&profiles(c).await, id);
    }
}

#[tokio::test]
async fn a_refused_reset_tells_nobody() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut kim, _bob, _, _) = warden_and_rude(&state).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    name_is(&mut ann, "The Owner").await;
    let mut guest = connect(&state, "guest#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    settled(&mut guest).await;

    assert!(matches!(
        op(&mut kim, ai.id).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    assert_eq!(
        asked(&mut guest, &[[9; 16]]).await[0].account,
        [9; 16],
        "no push came first"
    );
}

#[tokio::test]
async fn a_reset_keeps_to_the_change_budget() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut kim, bob, id, _) = warden_and_rude(&state).await;
    drop(bob);
    // This is about the change budget, not the one on account requests around it
    for mut s in state.sessions.iter_mut() {
        s.account_rate = voipc_relay_rate::RateLimiter::new(1e9, 1e9);
    }
    let (mut passed, mut slowed) = (0, 0);
    for _ in 0..30 {
        match op(&mut kim, id).await {
            ServerMessage::Account(AccountReply::ProfileDone) => passed += 1,
            ServerMessage::Account(AccountReply::Error { reason, .. }) => {
                assert!(reason.contains("a lot of changes"), "{reason}");
                slowed += 1;
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(slowed > 0, "30 in a row, and a budget of 8");
    let rows = crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog",
    )
    .await
    .unwrap();
    assert_eq!(rows, passed, "a slowed one writes nothing");
}
