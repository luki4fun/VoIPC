//! Groups, gates and the admin pages (1.7): who holds which privilege.

use super::*;

/// Each privilege does its own thing and no other (1.7).
#[tokio::test]
async fn each_privilege_grants_its_own_step_only() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut kicker = connect(&state, "kicker", lo).await; // user 1
    let mut lister = connect(&state, "lister", lo).await; // user 2
    let mut target = connect(&state, "target", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7))).await; // 3
    let _emotes = connect(&state, "emoter", lo).await; // user 4
    grant(&state, 1, &["voipc:kick"]);
    grant(&state, 2, &["voipc:bans"]);
    grant(&state, 4, &["voipc:emotes"]);
    let admin_reply = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
        )
    };

    // Kicking is not banning, and not the ban list
    kicker
        .send(&ClientMessage::AdminBan {
            user_id: 3,
            reason: String::new(),
            duration_secs: 60,
            account: false,
        })
        .await;
    assert!(matches!(
        kicker.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    kicker.send(&ClientMessage::AdminListBans).await;
    assert!(matches!(
        kicker.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    kicker.send(&ClientMessage::AdminUnban { id: 1 }).await;
    assert!(matches!(
        kicker.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    // ... and spares whoever holds any privilege, even another one
    kicker
        .send(&ClientMessage::AdminKick {
            user_id: 4,
            reason: String::new(),
        })
        .await;
    let ServerMessage::AdminError { reason } = kicker.expect("refused", admin_reply).await else {
        panic!("refused")
    };
    assert!(reason.contains("only an admin"), "{reason}");
    assert!(state.sessions.contains_key(&4));

    // The ban list is not a kick
    lister
        .send(&ClientMessage::AdminKick {
            user_id: 3,
            reason: String::new(),
        })
        .await;
    assert!(matches!(
        lister.expect("refused", admin_reply).await,
        ServerMessage::AdminError { .. }
    ));
    lister.send(&ClientMessage::AdminListBans).await;
    assert!(matches!(
        lister.expect("the list", admin_reply).await,
        ServerMessage::AdminBansPaged { .. }
    ));

    // A kick holder kicks a member
    kicker
        .send(&ClientMessage::AdminKick {
            user_id: 3,
            reason: "out".into(),
        })
        .await;
    target
        .expect("Disconnected", |m| {
            matches!(m, ServerMessage::Disconnected { .. })
        })
        .await;
}

// ── Groups, gates and the admin pages (1.7) ──────────────────────────────

/// A gate that takes someone's speech stops their share and tells them: their
/// app would otherwise go on capturing for nobody. What they watch goes on.
#[tokio::test]
async fn a_sharer_who_loses_speech_is_told() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "leads", Some("lead"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, ci) = register(&state, "cat").await;
    give(&state, bi.id, "leads", true).await;
    give(&state, ci.id, "leads", true).await;
    let deck = create(&mut ann, "deck", false).await;
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: Vec::new(),
                speakers: vec!["leads".into()],
            },
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    let share = ClientMessage::StartScreenShare {
        source: "portal".into(),
        resolution: 720,
        codec: VideoCodec::Vp9,
        same_clock: false,
    };
    for c in [&mut bob, &mut cat] {
        c.send(&ClientMessage::JoinChannel {
            channel_id: deck,
            password: None,
        })
        .await;
        c.expect(
            "UserList",
            |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == deck),
        )
        .await;
        c.send(&share).await;
        c.expect("ScreenShareStarted", |m| {
            matches!(m, ServerMessage::ScreenShareStarted { .. })
        })
        .await;
    }
    let bob_sid = *state.account_sessions.get(&bi.id).unwrap();
    let cat_uid = state
        .sessions
        .get(state.account_sessions.get(&ci.id).unwrap().value())
        .unwrap()
        .user_id;
    bob.send(&ClientMessage::WatchScreenShare {
        sharer_user_id: cat_uid,
        decodes: 0,
    })
    .await;
    bob.expect("watching cat", |m| {
        matches!(m, ServerMessage::WatchingScreenShare { .. })
    })
    .await;
    assert!(state.sessions.get(&bob_sid).unwrap().is_screen_sharing);

    give(&state, bi.id, "leads", false).await;
    bob.expect("ScreenShareError", |m| {
        matches!(m, ServerMessage::ScreenShareError { .. })
    })
    .await;
    let s = state.sessions.get(&bob_sid).unwrap();
    assert!(!s.is_screen_sharing);
    assert_eq!(s.watching_screenshare, Some(cat_uid));
}

#[tokio::test]
async fn a_gate_hides_its_channel_and_lets_only_its_speakers_speak() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    group(&state, "leads", Some("lead"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, _) = register(&state, "cat").await;
    let mut dan = connect(&state, "dan#1234", "203.0.113.4".parse().unwrap()).await;
    give(&state, bi.id, "crew", true).await;
    let deck = create(&mut ann, "deck", false).await;

    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: vec!["crew".into()],
                speakers: vec!["leads".into()],
            },
        },
        None,
    ))
    .await;
    let r = ann.expect("Gate", admin_answer).await;
    assert!(
        matches!(&r, ServerMessage::Account(AccountReply::Admin(AdminReply::Gate { gate, groups, .. }))
            if gate.groups == ["crew"] && groups.iter().any(|g| g == "leads")),
        "{r:?}"
    );
    // Outside the crew it goes, for an account and a guest alike
    let gone = |m: &ServerMessage| matches!(m, ServerMessage::ChannelDeleted { channel_id } if *channel_id == deck);
    cat.expect("ChannelDeleted", gone).await;
    dan.expect("ChannelDeleted", gone).await;
    cat.send(&ClientMessage::JoinChannel {
        channel_id: deck,
        password: None,
    })
    .await;
    let ServerMessage::ChannelError { reason } = cat
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("does not exist"), "{reason}");
    cat.send(&ClientMessage::RequestChannelUsers { channel_id: deck })
        .await;
    cat.expect("an empty preview", |m| {
        matches!(m, ServerMessage::ChannelUsers { channel_id, users } if *channel_id == deck && users.is_empty())
    })
    .await;
    cat.send(&ClientMessage::RequestChannelList).await;
    let ServerMessage::ChannelList { channels } = cat
        .expect("ChannelList", |m| {
            matches!(m, ServerMessage::ChannelList { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(channels.iter().all(|c| c.channel_id != deck));

    // In the crew: in, but only to listen
    bob.send(&ClientMessage::JoinChannel {
        channel_id: deck,
        password: None,
    })
    .await;
    bob.expect(
        "ListenOnly",
        |m| matches!(m, ServerMessage::ListenOnly { channel_id, on: true } if *channel_id == deck),
    )
    .await;
    ann.expect(
        "UserJoined",
        |m| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == deck),
    )
    .await;
    // An outsider is not even told the count moved
    cat.send(&ClientMessage::Ping { timestamp: 99 }).await;
    loop {
        match cat.next().await.unwrap() {
            ServerMessage::Pong { timestamp: 99 } => break,
            ServerMessage::UserJoined { user } => assert_ne!(user.channel_id, deck),
            _ => {}
        }
    }
    let bob_sid = *state.account_sessions.get(&bi.id).unwrap();
    let bob_uid = state.sessions.get(&bob_sid).unwrap().user_id;
    let err = state
        .post_rules(bob_sid, bob_uid, deck, crate::state::PostStamp::Kept)
        .await
        .unwrap_err();
    assert!(err.contains("only read"), "{err}");

    // A lead speaks, and the room sees the badge
    give(&state, bi.id, "leads", true).await;
    bob.expect(
        "ListenOnly off",
        |m| matches!(m, ServerMessage::ListenOnly { channel_id, on: false } if *channel_id == deck),
    )
    .await;
    assert!(state
        .post_rules(bob_sid, bob_uid, deck, crate::state::PostStamp::Live)
        .await
        .is_ok());
    ann.expect(
        "UserUpdated",
        |m| matches!(m, ServerMessage::UserUpdated { user } if user.badges == ["lead"]),
    )
    .await;

    // Out of the crew, out of the channel, and still signed in
    give(&state, bi.id, "crew", false).await;
    bob.expect("ChannelDeleted", gone).await;
    assert!(!state.channels.read().await[&deck]
        .members
        .contains(&bob_uid));
    assert!(
        state.sessions.contains_key(&bob_sid),
        "a group without privileges signs nobody out"
    );
}

#[tokio::test]
async fn admin_steps_that_hand_out_power_ask_for_a_fresh_code() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, _) = register(&state, "cat").await;
    let save = |name: &str, badge: &str, scopes: &[&str]| AdminOp::GroupSave {
        create: true,
        group: GroupInfo {
            name: name.into(),
            description: String::new(),
            badge: badge.into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            builtin: false,
        },
    };
    let error = |m: &ServerMessage| matches!(m, ServerMessage::Account(AccountReply::Error { .. }));

    ann.send(&admin_op(save("vip", "VIP", &["voipc:kick"]), None))
        .await;
    assert!(matches!(
        ann.expect("StepUp", admin_answer).await,
        ServerMessage::Account(AccountReply::Admin(AdminReply::StepUp))
    ));
    ann.send(&admin_op(
        save("vip", "VIP", &["voipc:kick"]),
        Some("000000".into()),
    ))
    .await;
    assert!(error(&ann.expect("a wrong code", admin_answer).await));
    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    ann.send(&admin_op(save("vip", "VIP", &["voipc:kick"]), Some(code)))
        .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Groups { groups })) =
        ann.expect("Groups", admin_answer).await
    else {
        panic!("the group is made")
    };
    assert!(groups
        .iter()
        .any(|g| g.name == "vip" && g.scopes == ["voipc:kick"] && g.badge == "VIP"));
    // The code holds for ten minutes
    ann.send(&admin_op(save("fans", "fan", &[]), None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Groups { groups })) =
        ann.expect("Groups", admin_answer).await
    else {
        panic!("no second code")
    };
    assert!(groups.iter().any(|g| g.name == "fans"));

    ann.send(&admin_op(
        AdminOp::Users {
            search: "bo".into(),
            offset: 0,
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Users { users, total, .. })) =
        ann.expect("Users", admin_answer).await
    else {
        panic!("Users")
    };
    assert_eq!((total, users[0].name.as_str()), (1, "bob"));

    // A group without privileges counts at once, badge and all
    ann.send(&admin_op(
        AdminOp::Grant {
            id: bi.id,
            group: "fans".into(),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::User { groups, .. })) =
        ann.expect("User", admin_answer).await
    else {
        panic!("User")
    };
    assert!(groups.contains(&"fans".to_string()));
    let bob_sid = *state.account_sessions.get(&bi.id).unwrap();
    let badges = |state: &ServerState| {
        state
            .sessions
            .get(&bob_sid)
            .unwrap()
            .account
            .as_ref()
            .unwrap()
            .standing
            .badges
            .clone()
    };
    assert_eq!(badges(&state), ["fan"]);
    // One with privileges waits for codes, and does not show yet
    ann.send(&admin_op(
        AdminOp::Grant {
            id: bi.id,
            group: "vip".into(),
        },
        None,
    ))
    .await;
    ann.expect("User", admin_answer).await;
    bob.expect(
        "Info",
        |m| matches!(m, ServerMessage::Account(AccountReply::Info(i)) if i.needs_2fa),
    )
    .await;
    assert_eq!(badges(&state), ["fan"]);
    ann.send(&admin_op(AdminOp::User { id: bi.id }, None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::User { audit, .. })) =
        ann.expect("User", admin_answer).await
    else {
        panic!("User")
    };
    assert!(
        audit
            .iter()
            .any(|e| e.event == "role_grant" && e.actor.as_deref() == Some("ann")),
        "{audit:?}"
    );
    // A month of sign-ins, each a row of the same table, takes nothing out of it
    let store = state.accounts.as_ref().unwrap().store();
    for _ in 0..120 {
        store
            .audit(
                Some(l4f_accounts::model::AccountId(bi.id)),
                None,
                "login_ok",
                "devkey",
                "",
            )
            .await
            .unwrap();
    }
    ann.send(&admin_op(AdminOp::User { id: bi.id }, None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::User { audit: later, .. })) =
        ann.expect("User", admin_answer).await
    else {
        panic!("User")
    };
    let events = |rows: &[voipc_protocol::types::AuditRow]| {
        rows.iter().map(|e| e.event.clone()).collect::<Vec<_>>()
    };
    assert_eq!(
        events(&later),
        events(&audit),
        "the same history, sign-ins or not"
    );
    ann.send(&admin_op(
        AdminOp::GroupMembers {
            name: "fans".into(),
            offset: 0,
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Members { users, total, .. })) =
        ann.expect("Members", admin_answer).await
    else {
        panic!("Members")
    };
    assert_eq!((total, users[0].name.as_str()), (1, "bob"));

    // A group a gate names stays
    let club = create(&mut ann, "club", false).await;
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: club,
            gate: ChannelGate {
                groups: vec!["fans".into()],
                speakers: vec![],
            },
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    ann.send(&admin_op(
        AdminOp::GroupDelete {
            name: "fans".into(),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        ann.expect("refused", admin_answer).await
    else {
        panic!("refused")
    };
    assert!(reason.contains("Change that channel first"), "{reason}");

    // Taking away privileges signs the account out
    ann.send(&admin_op(
        AdminOp::Revoke {
            id: bi.id,
            group: "vip".into(),
        },
        None,
    ))
    .await;
    bob.expect("Disconnected", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    ann.expect("User", admin_answer).await;

    // Nobody else reads the user list
    cat.send(&admin_op(
        AdminOp::Users {
            search: String::new(),
            offset: 0,
        },
        None,
    ))
    .await;
    assert!(error(&cat.expect("refused", admin_answer).await));

    // Invites: made, listed, revoked
    ann.send(&admin_op(
        AdminOp::InviteNew {
            name: None,
            days: 7,
        },
        None,
    ))
    .await;
    let r = ann.expect("InviteCode", admin_answer).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::InviteCode { code })) = r else {
        panic!("InviteCode: {r:?}")
    };
    assert!(!code.is_empty());
    ann.send(&admin_op(AdminOp::Invites, None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Invites { invites })) =
        ann.expect("Invites", admin_answer).await
    else {
        panic!("Invites")
    };
    assert_eq!(invites.len(), 1);
    assert_eq!(invites[0].created_by.as_deref(), Some("ann"));
    let id = invites[0].id.clone();
    ann.send(&admin_op(AdminOp::InviteRevoke { id: id.clone() }, None))
        .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Invites { invites })) =
        ann.expect("Invites", admin_answer).await
    else {
        panic!("Invites")
    };
    assert!(invites.iter().all(|i| i.id != id));
}

#[tokio::test]
async fn a_channel_editor_reaches_only_channels_it_may_see() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "staff", None, &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut eve, ei) = register(&state, "eve").await;
    let eve_sid = *state.account_sessions.get(&ei.id).unwrap();
    grant(&state, eve_sid, &["voipc:channels"]);
    let room = create(&mut ann, "staffroom", false).await;
    let gate = |groups: &[&str]| ChannelGate {
        groups: groups.iter().map(|g| g.to_string()).collect(),
        speakers: vec![],
    };
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&["staff"]),
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    // Too long or naming no real group, the same: those answers would say the channel is there
    let long: Vec<String> = (0..17).map(|i| format!("g{i}")).collect();
    let too_long = ChannelGate {
        groups: long,
        speakers: vec![],
    };
    for op in [
        AdminOp::GateGet { channel_id: room },
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&[]),
        },
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&["no-such-group"]),
        },
        AdminOp::GateSet {
            channel_id: room,
            gate: too_long.clone(),
        },
        AdminOp::GateSet {
            channel_id: 99_999,
            gate: gate(&["no-such-group"]),
        },
        AdminOp::GateSet {
            channel_id: 99_999,
            gate: too_long.clone(),
        },
    ] {
        eve.send(&admin_op(op, None)).await;
        let ServerMessage::Account(AccountReply::Error { reason, .. }) =
            eve.expect("refused", admin_answer).await
        else {
            panic!("refused")
        };
        assert!(reason.contains("does not exist"), "{reason}");
    }
    assert_eq!(state.channels.read().await[&room].gate.groups, ["staff"]);
    // The control: who passes hears why
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: room,
            gate: gate(&["no-such-group"]),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        ann.expect("refused", admin_answer).await
    else {
        panic!("refused")
    };
    assert_eq!(reason, "There is no group named no-such-group.");
    // Nor shuts itself out of one it may
    let open = create(&mut eve, "lobby2", false).await;
    eve.send(&admin_op(
        AdminOp::GateSet {
            channel_id: open,
            gate: gate(&["staff"]),
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        eve.expect("refused", admin_answer).await
    else {
        panic!("refused")
    };
    assert!(reason.contains("shut you out"), "{reason}");
}

#[tokio::test]
async fn a_persistent_channels_gate_outlives_a_restart() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    crate::state::test_support::put_in_channel(&state, 7, &[]).await;
    state.channels.write().await.get_mut(&7).unwrap().gate_key = "c:feedfeed".into();
    let set = |groups: Vec<String>| {
        admin_op(
            AdminOp::GateSet {
                channel_id: 7,
                gate: ChannelGate {
                    groups,
                    speakers: vec![],
                },
            },
            None,
        )
    };
    ann.send(&set(vec!["crew".into()])).await;
    ann.expect("Gate", admin_answer).await;
    let relay = state.accounts.clone().unwrap();
    assert_eq!(
        relay.gates().await.unwrap(),
        [(
            "c:feedfeed".to_string(),
            ChannelGate {
                groups: vec!["crew".into()],
                speakers: vec![]
            }
        )]
    );
    state.channels.write().await.get_mut(&7).unwrap().gate = ChannelGate::default();
    crate::gates::load(&state).await.unwrap();
    assert_eq!(state.channels.read().await[&7].gate.groups, ["crew"]);
    // An open gate keeps no row
    ann.send(&set(vec![])).await;
    ann.expect("Gate", admin_answer).await;
    assert!(relay.gates().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_gated_channels_log_keeps_only_who_passes() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    let (_cat, ci) = register(&state, "cat").await;
    give(&state, bi.id, "crew", true).await;
    let relay = state.accounts.clone().unwrap();
    for a in [bi.id, ci.id] {
        crate::accounts::raw(
            &relay,
            &format!(
                "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{}', 1)",
                hex::encode(a)
            ),
        )
        .await
        .unwrap();
    }
    relay
        .prune_gated(&[("c:aa".into(), vec!["crew".into()])])
        .await;
    let count = |sql: String| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, &sql).await.unwrap() }
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM voipc_members WHERE conv = 'c:aa'".into()).await,
        1
    );
    assert_eq!(
        count(format!(
            "SELECT COUNT(*) FROM voipc_members WHERE account = X'{}'",
            hex::encode(bi.id)
        ))
        .await,
        1,
        "the one in the crew stays"
    );
}

/// The same people sit in every gated log: a pass decides each account once, and keeps it to
/// each log's own groups (W2-1).
#[tokio::test]
async fn a_pass_decides_each_account_once_however_many_logs_it_sits_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    group(&state, "band", None, &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    let (_cat, ci) = register(&state, "cat").await;
    let (_dan, di) = register(&state, "dan").await;
    give(&state, bi.id, "crew", true).await;
    give(&state, ci.id, "band", true).await;
    let relay = state.accounts.clone().unwrap();
    for conv in ["c:aa", "c:bb", "c:cc"] {
        for a in [bi.id, ci.id, di.id] {
            seat_in_log(&relay, conv, a).await;
        }
    }
    let seated = async |conv: &str| {
        let mut who = Vec::new();
        for (name, id) in [("bob", bi.id), ("cat", ci.id), ("dan", di.id)] {
            let n = crate::accounts::raw(
                &relay,
                &format!(
                    "SELECT COUNT(*) FROM voipc_members WHERE conv = '{conv}' AND account = X'{}'",
                    hex::encode(id)
                ),
            )
            .await
            .unwrap();
            if n == 1 {
                who.push(name);
            }
        }
        who
    };
    let gated = |groups: &[&str]| groups.iter().map(|g| g.to_string()).collect::<Vec<_>>();
    relay
        .prune_gated(&[
            ("c:aa".into(), gated(&["crew"])),
            ("c:bb".into(), gated(&["band"])),
            ("c:cc".into(), gated(&["band", "crew"])),
        ])
        .await;
    assert_eq!(seated("c:aa").await, ["bob"]);
    assert_eq!(seated("c:bb").await, ["cat"]);
    assert_eq!(seated("c:cc").await, ["bob", "cat"]);
    // The next pass reads again
    give(&state, bi.id, "crew", false).await;
    relay
        .prune_gated(&[("c:cc".into(), gated(&["band", "crew"]))])
        .await;
    assert_eq!(seated("c:cc").await, ["cat"]);
}

async fn seat_in_log(relay: &crate::accounts::Relay, conv: &str, account: [u8; 16]) {
    crate::accounts::raw(
        relay,
        &format!(
            "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('{conv}', X'{}', 1)",
            hex::encode(account)
        ),
    )
    .await
    .unwrap();
}

/// A channel 7 with a kept log and a gate.
async fn gated_log(state: &ServerState, conv: &str, groups: &[&str]) {
    crate::state::test_support::put_in_channel(state, 7, &[]).await;
    let mut channels = state.channels.write().await;
    let c = channels.get_mut(&7).unwrap();
    c.log_conv = conv.into();
    c.gate.groups = groups.iter().map(|g| g.to_string()).collect();
}

/// An admin's group change does not wait in its own frame for a pass over the whole relay,
/// and an ask while one runs is not lost.
#[tokio::test]
async fn a_pass_runs_beside_the_frame_that_asked_one_at_a_time() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (_cat, ci) = register(&state, "cat").await;
    let relay = state.accounts.clone().unwrap();
    gated_log(&state, "c:aa", &["crew"]).await;
    let seats = async || {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap()
    };
    async fn until_empty(relay: &crate::accounts::Relay) {
        for _ in 0..500 {
            let left = crate::accounts::raw(relay, "SELECT COUNT(*) FROM voipc_members")
                .await
                .unwrap();
            if left == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the pass never came");
    }
    seat_in_log(&relay, "c:aa", ci.id).await;
    // The channel map held: a pass cannot start, and whoever asked goes on all the same
    let held = state.channels.write().await;
    crate::gates::prune_soon(&state);
    tokio::task::yield_now().await;
    crate::gates::prune_soon(&state);
    assert_eq!(seats().await, 1);
    drop(held);
    until_empty(&relay).await;

    // And it ended, so a later ask runs too
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    seat_in_log(&relay, "c:aa", ci.id).await;
    crate::gates::prune_soon(&state);
    until_empty(&relay).await;
}

/// A group taken from the shell while they are away, and they are back before the hourly
/// pass: a seat is all a read of the log asks for, so it goes as they sign in.
#[tokio::test]
async fn someone_back_before_the_pass_is_out_of_a_gate_they_lost_away() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "crew", true).await;
    let relay = state.accounts.clone().unwrap();
    gated_log(&state, "c:aa", &["crew"]).await;
    seat_in_log(&relay, "c:aa", bi.id).await;
    let seats = async || {
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap()
    };
    let away = async |c: Client| {
        drop(c);
        for _ in 0..500 {
            if !state.account_sessions.contains_key(&bi.id) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("still connected");
    };
    away(bob).await;

    // Still in the group: the seat stays
    let mut c = login(&state, "bob", &IDENTITY, false).await;
    c.expect("Authenticated", |m| {
        matches!(m, ServerMessage::Authenticated { .. })
    })
    .await;
    assert_eq!(seats().await, 1);
    away(c).await;

    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .revoke_role_as_host(&ctx, AccountId(bi.id), "crew")
        .await
        .unwrap();
    assert_eq!(seats().await, 1, "nothing has looked yet");
    let mut c = login(&state, "bob", &IDENTITY, false).await;
    c.expect("Authenticated", |m| {
        matches!(m, ServerMessage::Authenticated { .. })
    })
    .await;
    assert_eq!(seats().await, 0);
}

/// Eviction goes by the channels someone is in. A seat in the log of one they are not in
/// goes with the same change.
#[tokio::test]
async fn a_lost_group_takes_the_seat_of_a_channel_they_were_not_in() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "crew", true).await;
    let relay = state.accounts.clone().unwrap();
    gated_log(&state, "c:aa", &["crew"]).await;
    seat_in_log(&relay, "c:aa", bi.id).await;
    give(&state, bi.id, "crew", false).await;
    assert_eq!(
        crate::accounts::raw(&relay, "SELECT COUNT(*) FROM voipc_members")
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn a_group_given_from_the_shell_reaches_the_connection_at_the_next_check() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", Some("crew"), &[]).await;
    let (_bob, bi) = register(&state, "bob").await;
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(IpAddr::V4(Ipv4Addr::LOCALHOST), "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, AccountId(bi.id), "crew")
        .await
        .unwrap();
    let sid = *state.account_sessions.get(&bi.id).unwrap();
    let groups = |state: &ServerState| {
        state
            .sessions
            .get(&sid)
            .unwrap()
            .account
            .as_ref()
            .unwrap()
            .standing
            .groups
            .clone()
    };
    assert!(!groups(&state).contains(&"crew".to_string()));
    // No scope moved: only the standing tells the check something changed
    crate::accounts::revalidate(&state).await;
    assert!(groups(&state).contains(&"crew".to_string()));
}

/// The slower of two reads of an account's scopes must not undo the newer one: a
/// grant at the moment codes go on came out with no privilege at all, until the next
/// pass of `revalidate`.
#[tokio::test]
async fn a_slower_read_of_an_accounts_scopes_does_not_undo_a_newer_one() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "keepers", None, &["roles:admin"]).await;
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    let relay = state.accounts.clone().unwrap();
    let sid = *state.account_sessions.get(&ki.id).unwrap();
    let scopes_now = || {
        state
            .sessions
            .get(&sid)
            .and_then(|s| s.account.as_ref().map(|a| a.scopes.clone()))
            .unwrap()
    };
    let kim_user = relay
        .store()
        .user_by_id(AccountId(ki.id))
        .await
        .unwrap()
        .unwrap();

    // Started first, and it read before the grant
    let slow = crate::accounts::scope_read(&state, sid);
    let stale = relay.accounts.effective_scopes(&kim_user).await.unwrap();
    assert!(!stale.contains(&"roles:admin".to_string()));

    give(&state, ki.id, "keepers", true).await;
    assert!(
        scopes_now().contains(&"roles:admin".to_string()),
        "the grant"
    );

    // Finishes last
    crate::accounts::apply_scopes(&state, &relay, sid, kim_user.clone(), stale.clone(), slow)
        .await
        .unwrap();
    assert!(
        scopes_now().contains(&"roles:admin".to_string()),
        "the older answer is dropped"
    );

    // A read that wrote nothing cancels nothing: `revalidate` starts one for every
    // session on its round, and most find nothing to do
    let quiet = crate::accounts::scope_read(&state, sid);
    let _ = crate::accounts::scope_read(&state, sid);
    crate::accounts::apply_scopes(&state, &relay, sid, kim_user.clone(), scopes_now(), quiet)
        .await
        .unwrap();
    assert!(scopes_now().contains(&"roles:admin".to_string()));

    // The latest read does count, whatever it says
    let last = crate::accounts::scope_read(&state, sid);
    crate::accounts::apply_scopes(&state, &relay, sid, kim_user, stale, last)
        .await
        .unwrap();
    assert!(!scopes_now().contains(&"roles:admin".to_string()));
}

/// Someone put out has no privileges from that moment, whatever their connection still had
/// to do, and a late read of the database gives none back.
#[tokio::test]
async fn an_admin_put_out_can_hand_out_nothing_any_more() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (_ann, ai, _) = admin_account(&state, "ann").await;
    let (_bob, bi) = register(&state, "bob").await;
    let sid = *state.account_sessions.get(&ai.id).unwrap();
    state.mark_stepped_up(sid);
    let late = crate::accounts::scope_read(&state, sid);
    let user = relay
        .store()
        .user_by_id(AccountId(ai.id))
        .await
        .unwrap()
        .unwrap();
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    let grant_bob = || AccountRequest::Admin {
        op: AdminOp::Grant {
            id: bi.id,
            group: "admin".into(),
        },
        code: None,
    };

    // The demotion is in the database and has not reached the session yet
    relay
        .accounts
        .logout(
            &state
                .sessions
                .get(&sid)
                .unwrap()
                .account
                .as_ref()
                .unwrap()
                .token
                .clone(),
        )
        .await
        .unwrap();
    assert!(state.is_admin(sid), "the session still says so");
    crate::accounts::handle_request(&state, sid, grant_bob(), &tx)
        .await
        .unwrap();
    let answer = decode_server_msg(&rx.recv().await.unwrap()[4..]).unwrap();
    assert!(
        matches!(&answer, ServerMessage::Account(AccountReply::Error { .. })),
        "{answer:?}"
    );

    // Taken off the map's guard first: the loop would clean the session up meanwhile
    {
        let mut s = state.sessions.get_mut(&sid).unwrap();
        s.strip_powers();
        assert!(!s.is_admin && !s.is_moderator && s.powers == Default::default());
    }
    crate::accounts::apply_scopes(&state, &relay, sid, user, vec!["*".into()], late)
        .await
        .unwrap();
    assert!(!state.is_admin(sid), "a late read gave the powers back");
    assert!(!relay
        .store()
        .user_scopes(AccountId(bi.id))
        .await
        .unwrap()
        .contains(&"*".to_string()));
}

/// Told to go, a connection's loop does nothing more of what it was sent.
#[tokio::test]
async fn nothing_sent_is_done_once_the_connection_was_told_to_go() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut ann = connect(&state, "ann", lo).await; // user 1
    settled(&mut ann).await;
    state.sessions.get_mut(&1).unwrap().closing = true;
    ann.send(&ClientMessage::CreateChannel {
        name: "late".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: false,
        text: false,
    })
    .await;
    ann.assert_closed().await;
    assert_eq!(state.channels.read().await.len(), 1, "the lobby alone");
}

/// Two editors at once: the second is asked of the gate as the first one left it, and not of
/// the one it read before.
#[tokio::test]
async fn a_gate_changed_meanwhile_is_the_one_an_editor_must_pass() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "staff", None, &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (_eve, ei) = register(&state, "eve").await;
    let eve = *state.account_sessions.get(&ei.id).unwrap();
    grant(&state, eve, &["voipc:channels"]);
    let room = create(&mut ann, "staffroom", false).await;

    let turn = state.gate_turn.lock().await;
    let set = tokio::spawn({
        let state = state.clone();
        async move {
            let gate = ChannelGate {
                groups: vec![],
                speakers: vec!["staff".into()],
            };
            crate::gates::set(&state, eve, room, gate).await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!set.is_finished(), "one gate at a time");
    state
        .channels
        .write()
        .await
        .get_mut(&room)
        .unwrap()
        .gate
        .groups = vec!["staff".into()];
    drop(turn);
    assert_eq!(set.await.unwrap(), Err("channel does not exist".into()));
    let gate = state.channels.read().await[&room].gate.clone();
    assert_eq!((gate.groups, gate.speakers), (vec!["staff".into()], vec![]));
}
