use super::*;

async fn holders(c: &mut Client) -> (Vec<UserId>, bool) {
    let ServerMessage::MentionPower { user_ids, on } = c
        .expect("the holders", |m| {
            matches!(m, ServerMessage::MentionPower { .. })
        })
        .await
    else {
        unreachable!()
    };
    (user_ids, on)
}

async fn badges(c: &mut Client) -> Vec<String> {
    let ServerMessage::MyBadges { badges } = c
        .expect("our badges", |m| {
            matches!(m, ServerMessage::MyBadges { .. })
        })
        .await
    else {
        unreachable!()
    };
    badges
}

fn uid_of(state: &ServerState, account: [u8; 16]) -> UserId {
    let sid = *state.account_sessions.get(&account).unwrap();
    state.sessions.get(&sid).unwrap().user_id
}

#[tokio::test]
async fn holders_are_told_on_change_and_to_whoever_arrives() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "callers", None, &["voipc:mention_all"]).await;
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    let (mut bob, _) = register(&state, "bob").await;
    give(&state, ki.id, "callers", true).await;
    let kim_id = uid_of(&state, ki.id);
    assert_eq!(holders(&mut bob).await, (vec![kim_id], true));

    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut late = connect(&state, "late#1234", lo).await;
    assert_eq!(
        holders(&mut late).await,
        (vec![kim_id], true),
        "a guest hears too"
    );

    // Bob may have heard it twice, as a change and on connecting: it adds nothing
    give(&state, ki.id, "callers", false).await;
    while holders(&mut bob).await.1 {}
}

#[test]
fn calling_on_everybody_is_no_role_for_an_address_ban_either() {
    let only = ["voipc:mention_all".to_string()];
    assert!(!crate::accounts::holds_power(&only));
    assert!(!crate::accounts::holds_power(&[]));
    assert!(crate::accounts::holds_power(&["voipc:kick".to_string()]));
    assert!(crate::accounts::holds_power(&[
        "voipc:mention_all".to_string(),
        "voipc:profiles".to_string()
    ]));
}

#[tokio::test]
async fn calling_on_everybody_spares_nobody_from_a_kick() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "callers", None, &["voipc:mention_all"]).await;
    group(&state, "kickers", None, &["voipc:kick"]).await;
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    let sid = *state.account_sessions.get(&ki.id).unwrap();
    give(&state, ki.id, "callers", true).await;
    assert!(!state.sessions.get(&sid).unwrap().is_moderator);
    give(&state, ki.id, "kickers", true).await;
    assert!(state.sessions.get(&sid).unwrap().is_moderator);
}

#[tokio::test]
async fn every_own_badge_reaches_the_account_though_a_row_shows_three() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    for (name, badge) in [("a1", "A"), ("b2", "B"), ("c3", "C"), ("d4", "D")] {
        group(&state, name, Some(badge), &[]).await;
    }
    let (mut bob, bi) = register(&state, "bob").await;
    for g in ["a1", "b2", "c3", "d4"] {
        give(&state, bi.id, g, true).await;
    }
    // One at a time, and one of them may also have been told on connecting
    while badges(&mut bob).await != ["A", "B", "C", "D"] {}
    let sid = *state.account_sessions.get(&bi.id).unwrap();
    let shown = state
        .sessions
        .get(&sid)
        .unwrap()
        .account
        .as_ref()
        .unwrap()
        .standing
        .badges
        .clone();
    assert_eq!(shown, ["A", "B", "C"]);
}

#[test]
fn the_names_it_means_cannot_be_taken() {
    let cfg = crate::accounts::l4f_config(&crate::config::AccountsConfig::default(), [0; 16]);
    for name in ["everyone", "here"] {
        assert!(cfg.reserved_usernames.iter().any(|r| r == name), "{name}");
    }
}
