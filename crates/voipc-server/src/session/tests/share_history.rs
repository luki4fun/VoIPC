use super::*;
use l4f_accounts::scope;
use voipc_protocol::messages::AdminOp;
use voipc_protocol::types::{GroupInfo, SHARE_HISTORY};

fn uid_of(state: &ServerState, account: [u8; 16]) -> UserId {
    let sid = *state.account_sessions.get(&account).unwrap();
    state.sessions.get(&sid).unwrap().user_id
}

/// All they are sent before a ping comes back, so all they were sent by then.
async fn drained(c: &mut Client) -> Vec<ServerMessage> {
    let stamp: u64 = rand::random();
    c.send(&ClientMessage::Ping { timestamp: stamp }).await;
    let mut seen = Vec::new();
    loop {
        match c.next().await.expect("the connection stays") {
            ServerMessage::Pong { timestamp } if timestamp == stamp => return seen,
            m => seen.push(m),
        }
    }
}

fn flags(seen: &[ServerMessage], user: UserId) -> Vec<bool> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::UserHistorySharing { user_id, enabled } if *user_id == user => {
                Some(*enabled)
            }
            _ => None,
        })
        .collect()
}

fn asked(seen: &[ServerMessage]) -> bool {
    seen.iter()
        .any(|m| matches!(m, ServerMessage::ChannelHistoryRequested { .. }))
}

async fn reopen(state: &ServerState) {
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    let store = state.accounts.as_ref().unwrap().store().clone();
    crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
}

async fn scopes_of(state: &ServerState, name: &str) -> Vec<String> {
    let store = state.accounts.as_ref().unwrap().store();
    store.role_by_name(name).await.unwrap().unwrap().scopes
}

/// Fresh: `*` passes, as for any new scope, and nothing else holds it. Fails if the
/// early seed goes, or a later l4f re-syncs `user` at boot.
#[tokio::test]
async fn no_group_holds_share_history_out_of_the_box() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let store = state.accounts.as_ref().unwrap().store();
    let roles = store.roles().await.unwrap();
    let names: Vec<&str> = roles.iter().map(|r| r.name.as_str()).collect();
    assert!(
        names.contains(&"user") && names.contains(&"moderator"),
        "{names:?}"
    );
    for role in &roles {
        if role.name == "admin" {
            assert_eq!(role.scopes, ["*"]);
            continue;
        }
        assert!(
            !scope::allowed(&role.scopes, SHARE_HISTORY),
            "{}: {:?}",
            role.name,
            role.scopes
        );
    }
    assert!(scopes_of(&state, "user").await.is_empty());
    let (_bob, bi) = register(&state, "bob").await;
    assert!(bi.scopes.is_empty(), "{:?}", bi.scopes);
}

#[tokio::test]
async fn an_upgrade_gives_nobody_share_history() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.as_ref().unwrap();
    let store = relay.store();
    // As 1.9 left it: `user`, and the moderator at the old three, widened on this boot
    let moderator = store.role_by_name("moderator").await.unwrap().unwrap();
    let old: Vec<String> = ["voipc:ban", "voipc:channels", "voipc:kick"]
        .map(String::from)
        .to_vec();
    store.set_role_scopes(moderator.id, &old).await.unwrap();
    crate::accounts::raw(relay, "DELETE FROM voipc_meta WHERE k = 'moderator_1_10'")
        .await
        .unwrap();
    reopen(&state).await;
    let now = scopes_of(&state, "moderator").await;
    assert!(now.len() > 3, "the control: it widened: {now:?}");
    for role in store.roles().await.unwrap() {
        assert!(
            role.name == "admin" || !scope::allowed(&role.scopes, SHARE_HISTORY),
            "{}: {:?}",
            role.name,
            role.scopes
        );
    }
}

#[tokio::test]
async fn an_admin_who_gave_it_to_user_keeps_it_through_a_restart() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let store = state.accounts.as_ref().unwrap().store();
    let user = store.role_by_name("user").await.unwrap().unwrap();
    store
        .set_role_scopes(user.id, &[SHARE_HISTORY.to_string()])
        .await
        .unwrap();
    reopen(&state).await;
    assert_eq!(scopes_of(&state, "user").await, [SHARE_HISTORY]);
}

/// Without the exemption the scope would be withheld, and a group holding it would stop
/// counting: its code-less members thrown out of channels it gates, and their seats gone.
#[tokio::test]
async fn share_history_needs_no_codes() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "sharers", Some("Sharers"), &[SHARE_HISTORY]).await;
    group(&state, "both", Some("Both"), &[SHARE_HISTORY, "voipc:kick"]).await;
    let (mut bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "sharers", true).await;
    let sid = *state.account_sessions.get(&bi.id).unwrap();
    {
        let s = state.sessions.get(&sid).unwrap();
        let a = s.account.as_ref().unwrap();
        assert_eq!(a.scopes, [SHARE_HISTORY]);
        assert!(!a.needs_2fa, "no prompt, nothing asks for codes");
        assert_eq!(a.standing.groups, ["sharers", "user"].map(String::from));
        assert!(a.standing.my_badges.contains(&"Sharers".to_string()));
    }
    assert!(
        state.passes(sid, &["sharers".to_string()]),
        "the gate opens"
    );
    // Their device can be remembered
    bob.send(&ClientMessage::Account(AccountRequest::DeviceChallenge))
        .await;
    let r = bob
        .expect("the answer", |m| {
            matches!(
                m,
                ServerMessage::Account(
                    AccountReply::DeviceChallenge { .. } | AccountReply::Error { .. }
                )
            )
        })
        .await;
    assert!(
        matches!(
            r,
            ServerMessage::Account(AccountReply::DeviceChallenge { .. })
        ),
        "{r:?}"
    );
    // Their seat in what the group gates stays
    let relay = state.accounts.clone().unwrap();
    let seat = format!(
        "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{}', 1)",
        hex::encode(bi.id)
    );
    crate::accounts::raw(&relay, &seat).await.unwrap();
    relay
        .prune_gated(&[("c:aa".into(), vec!["sharers".into()])])
        .await;
    assert_eq!(
        crate::accounts::raw(
            &relay,
            "SELECT COUNT(*) FROM voipc_members WHERE conv = 'c:aa'"
        )
        .await
        .unwrap(),
        1
    );

    // The control: with kick beside it, the group waits for codes, and only the
    // sharing applies
    let (_cat, ci) = register(&state, "cat").await;
    give(&state, ci.id, "both", true).await;
    let sid = *state.account_sessions.get(&ci.id).unwrap();
    let s = state.sessions.get(&sid).unwrap();
    let a = s.account.as_ref().unwrap();
    assert_eq!(a.scopes, [SHARE_HISTORY]);
    assert!(a.needs_2fa);
    assert!(!a.standing.groups.contains(&"both".to_string()));
    assert!(!s.can(crate::accounts::Powers::KICK));
}

/// If an admin ticks it on `user`, a whole server must not become unkickable.
#[tokio::test]
async fn giving_share_history_to_user_makes_no_one_a_moderator() {
    let (state, _db) = relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        s.settings.new_member_wait_mins = 60;
    })
    .await;
    let store = state.accounts.as_ref().unwrap().store();
    let user = store.role_by_name("user").await.unwrap().unwrap();
    store
        .set_role_scopes(user.id, &[SHARE_HISTORY.to_string()])
        .await
        .unwrap();
    let (_ann, ai) = register(&state, "ann").await;
    assert_eq!(ai.scopes, [SHARE_HISTORY]);
    let sid = *state.account_sessions.get(&ai.id).unwrap();
    {
        let s = state.sessions.get(&sid).unwrap();
        assert!(!s.is_moderator && !s.is_admin);
        assert!(s.silence.text(), "and they wait as anyone new");
    }
    crate::accounts::refresh_chat_mods(&state).await;
    assert!(state.chat_mods.read().await.is_empty());
}

/// The flag follows the right here: anything else changes nothing and tells nobody.
#[tokio::test]
async fn the_flag_takes_the_privilege() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "sharers", None, &[SHARE_HISTORY]).await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut watcher = connect(&state, "watcher#1234", lo).await;
    let (mut boss, bi, _) = admin_account(&state, "boss").await;
    let (mut hal, hi) = register(&state, "hal").await;
    give(&state, hi.id, "sharers", true).await;
    let (mut bob, oi) = register(&state, "bob").await;
    let mut gus = connect(&state, "gus#1234", lo).await;
    let channel_id = text_channel_with_two(&mut watcher, &mut bob, "lounge").await;
    for c in [&mut gus, &mut hal, &mut boss] {
        c.send(&ClientMessage::JoinChannel {
            channel_id,
            password: None,
        })
        .await;
        drained(c).await;
    }
    drained(&mut watcher).await;
    let on = ClientMessage::SetHistorySharing { enabled: true };
    let (o, h, b) = (
        uid_of(&state, oi.id),
        uid_of(&state, hi.id),
        uid_of(&state, bi.id),
    );
    let g = *state.username_to_session.get("gus#1234").unwrap();

    // No privilege, and a guest: a `true` changes nothing and tells nobody
    for (c, who) in [(&mut bob, o), (&mut gus, g)] {
        c.send(&on).await;
        assert!(flags(&drained(c).await, who).is_empty());
        assert!(!state.sessions.get(&who).unwrap().shares_history);
        assert!(flags(&drained(&mut watcher).await, who).is_empty());
        watcher
            .send(&ClientMessage::RequestChannelHistory {
                channel_id,
                target_user_id: who,
            })
            .await;
        drained(&mut watcher).await;
        assert!(!asked(&drained(c).await), "not asked");
    }

    // A holder and `*`: yes
    for (c, who) in [(&mut hal, h), (&mut boss, b)] {
        c.send(&on).await;
        assert_eq!(flags(&drained(c).await, who), [true]);
        assert!(state.sessions.get(&who).unwrap().shares_history);
        assert_eq!(flags(&drained(&mut watcher).await, who), [true]);
        watcher
            .send(&ClientMessage::RequestChannelHistory {
                channel_id,
                target_user_id: who,
            })
            .await;
        drained(&mut watcher).await;
        assert!(asked(&drained(c).await), "asked");
    }
}

/// The flag cannot go stale: GroupSave reaches it at once, the shell at the next check.
#[tokio::test]
async fn taking_the_privilege_clears_the_flag_and_tells_everyone() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "sharers", None, &[SHARE_HISTORY]).await;
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let mut watcher = connect(&state, "watcher#1234", lo).await;
    let (mut hal, hi) = register(&state, "hal").await;
    give(&state, hi.id, "sharers", true).await;
    let channel_id = text_channel_with_two(&mut watcher, &mut hal, "lounge").await;
    let h = uid_of(&state, hi.id);
    let on = ClientMessage::SetHistorySharing { enabled: true };
    hal.send(&on).await;
    assert_eq!(flags(&drained(&mut hal).await, h), [true]);
    assert_eq!(flags(&drained(&mut watcher).await, h), [true]);
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        &format!(
            "INSERT INTO voipc_writers (conv, owner, shares) VALUES ('c:aa', x'{}', TRUE) RETURNING id",
            hex::encode(hi.id)
        ),
    )
    .await
    .unwrap();

    // Taken in the editor. Nobody signs out for it
    let save = |scopes: &[&str]| AdminOp::GroupSave {
        create: false,
        group: GroupInfo {
            name: "sharers".into(),
            description: String::new(),
            badge: String::new(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            builtin: false,
        },
    };
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    ann.send(&admin_op(save(&[]), Some(code))).await;
    let r = ann.expect("saved", admin_answer).await;
    assert!(
        !matches!(r, ServerMessage::Account(AccountReply::Error { .. })),
        "{r:?}"
    );
    // Told once, after the answer: the holders' privileges are worked out in a task of
    // their own, not in the admin's frame
    for c in [&mut watcher, &mut hal] {
        c.expect("told it is off", |m| {
            matches!(m, ServerMessage::UserHistorySharing { user_id, enabled: false } if *user_id == h)
        })
        .await;
        assert_eq!(flags(&drained(c).await, h), Vec::<bool>::new(), "once");
    }
    assert!(!state.sessions.get(&h).unwrap().shares_history);
    assert_eq!(
        crate::accounts::raw(
            state.accounts.as_ref().unwrap(),
            "SELECT COUNT(*) FROM voipc_writers WHERE shares = TRUE"
        )
        .await
        .unwrap(),
        0,
        "nor at rest"
    );

    // Then a `true` is refused, and an ask stops
    hal.send(&on).await;
    assert!(flags(&drained(&mut hal).await, h).is_empty());
    watcher
        .send(&ClientMessage::RequestChannelHistory {
            channel_id,
            target_user_id: h,
        })
        .await;
    drained(&mut watcher).await;
    assert!(!asked(&drained(&mut hal).await));

    // The shell: given back, and flagged again only when asked
    let store = state.accounts.as_ref().unwrap().store();
    let role = store.role_by_name("sharers").await.unwrap().unwrap();
    store
        .set_role_scopes(role.id, &[SHARE_HISTORY.to_string()])
        .await
        .unwrap();
    crate::accounts::revalidate(&state).await;
    assert!(
        flags(&drained(&mut hal).await, h).is_empty(),
        "never by itself"
    );
    hal.send(&on).await;
    assert_eq!(flags(&drained(&mut hal).await, h), [true]);
    drained(&mut watcher).await;
    store.set_role_scopes(role.id, &[]).await.unwrap();
    crate::accounts::revalidate(&state).await;
    assert_eq!(flags(&drained(&mut watcher).await, h), [false]);
    assert!(!state.sessions.get(&h).unwrap().shares_history);
}

/// Nothing is handed over by someone who does not share, asked or not.
#[tokio::test]
async fn an_unasked_hand_off_is_dropped() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;
    let mut bob = connect(&state, "bob", lo).await;
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;
    let a = *state.username_to_session.get("alice").unwrap();
    let hand_off = ClientMessage::SendChannelHistory {
        channel_id,
        target_user_id: a,
        ciphertext: vec![1],
        message_type: 2,
    };
    let received = |seen: &[ServerMessage]| {
        seen.iter()
            .any(|m| matches!(m, ServerMessage::ChannelHistoryReceived { .. }))
    };
    bob.send(&hand_off).await;
    drained(&mut bob).await;
    assert!(!received(&drained(&mut alice).await));
    // The control: flagged, the same frame goes. No accounts here, so the switch alone
    bob.send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    drained(&mut bob).await;
    bob.send(&hand_off).await;
    alice
        .expect("handed over", |m| {
            matches!(m, ServerMessage::ChannelHistoryReceived { .. })
        })
        .await;
}
