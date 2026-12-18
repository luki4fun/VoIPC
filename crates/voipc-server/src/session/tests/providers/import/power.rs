//! The power imported roles and groups carry, and who may grant it.

use super::*;

// ── Power ──

/// The plan's own test. Someone holding the Discord account of an admin gets the
/// name, the badge and the gates; nothing over anyone, codes or no codes, until the
/// owner says so.
#[tokio::test]
async fn a_hijacked_placeholder_gets_badge_and_gates_and_no_power() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Admins", discord::ADMINISTRATOR)],
    )
    .await;
    members(&mut ann, run, vec![member(1001, "boss", &[11])]).await;
    assert_eq!(waiting(&mut ann).await[0].name, "boss");

    let (mut c, _) = come(&state, &subject, 1001, &["boss"]).await.unwrap();
    settled(&mut c).await;
    let user = account(&state, "boss").await;
    let sid = *state.account_sessions.get(&user.id.0).unwrap();
    let power_of = |state: &ServerState| {
        let s = state.sessions.get(&sid).unwrap();
        let a = s.account.as_ref().unwrap();
        (
            a.scopes.clone(),
            a.standing.groups.clone(),
            s.can(Powers::KICK),
            s.is_moderator,
        )
    };
    let (scopes, standing, can_kick, is_mod) = power_of(&state);
    assert!(scopes.is_empty(), "{scopes:?}");
    assert!(standing.contains(&"admins".to_string()), "{standing:?}");
    assert!(!can_kick && !is_mod);
    assert!(state.passes(sid, &["admins".to_string()]), "the gate opens");
    let held = groups_of(&state, "boss").await;
    assert!(!held.iter().any(|g| g.ends_with("-power")), "{held:?}");
    // Codes change nothing: there is nothing for them to wake
    totp_on(&mut c).await;
    settled(&mut c).await;
    let (scopes, _, can_kick, _) = power_of(&state);
    assert!(scopes.is_empty() && !can_kick, "{scopes:?}");

    // The control: the owner's OK, and the same codes make it real
    let r = op(
        &mut ann,
        AdminOp::PowerAnswer {
            id: user.id.0,
            group: "admins-power".into(),
            grant: true,
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
    settled(&mut c).await;
    let (scopes, _, can_kick, _) = power_of(&state);
    assert_eq!(scopes.len(), discord::FINE_SCOPES.len(), "{scopes:?}");
    assert!(can_kick);
    assert!(waiting(&mut ann).await.is_empty(), "answered");
}

#[tokio::test]
async fn only_a_star_answers_and_it_takes_a_fresh_code() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let scopes = ["users:admin", "users:read", "roles:admin"];
    let (mut hr, _, hr_secret) = holder(&state, "hr-person", &scopes).await;

    // The first thing `ann` does with a code is begin: another session has none
    let (mut zed, _, zed_secret) = admin_account(&state, "zed").await;
    let run = begin(&mut ann, &secret).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let id = account(&state, "dee").await.id.0;
    let answer_it = |grant| AdminOp::PowerAnswer {
        id,
        group: "mods-power".into(),
        grant,
    };
    let r = op(&mut hr, answer_it(true), Some(code(&hr_secret))).await;
    assert!(refusal_of(&r).contains("Only an admin"), "{r:?}");
    assert_eq!(waiting(&mut ann).await.len(), 1, "still waits");
    let r = op(&mut zed, answer_it(true), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::StepUp)),
        "{r:?}"
    );
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    let r = op(&mut zed, answer_it(true), Some(code(&zed_secret))).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
    assert!(groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    let log = modlog(&mut zed).await;
    assert_eq!(log[0].action, "power_grant");
    assert_eq!(log[0].target, "dee");
    assert_eq!(log[0].detail, "mods-power");
    // No more to answer, and no group anyone can name
    let r = op(&mut zed, answer_it(true), None).await;
    assert!(refusal_of(&r).contains("not waiting"), "{r:?}");
    let r = op(
        &mut zed,
        AdminOp::PowerAnswer {
            id,
            group: "admin".into(),
            grant: true,
        },
        None,
    )
    .await;
    assert!(refusal_of(&r).contains("not waiting"), "{r:?}");
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"admin".to_string()));
}

#[tokio::test]
async fn a_no_takes_no_code_and_gives_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let (mut zed, _, _) = admin_account(&state, "zed").await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    let id = account(&state, "dee").await.id.0;
    let r = op(
        &mut zed,
        AdminOp::PowerAnswer {
            id,
            group: "mods-power".into(),
            grant: false,
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { ref rows, .. }) if rows.is_empty()),
        "{r:?}"
    );
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    assert_eq!(modlog(&mut zed).await[0].action, "power_drop");
}

#[tokio::test]
async fn an_answer_for_someone_unclaimed_is_refused() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    let id = account(&state, "dee").await.id.0;
    let row = waiting(&mut ann).await;
    assert!(!row[0].claimed, "greyed on the list");
    assert_eq!(row[0].group, "mods-power");
    assert_eq!(row[0].badge, "Mods");
    assert_eq!(row[0].scopes, ["voipc:kick"]);
    let grant = AdminOp::PowerAnswer {
        id,
        group: "mods-power".into(),
        grant: true,
    };
    let r = op(&mut ann, grant.clone(), None).await;
    assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    // The control: the same answer once someone has opened it
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let row = waiting(&mut ann).await;
    assert!(row[0].claimed);
    let r = op(&mut ann, grant, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
}

#[tokio::test]
async fn grant_refuses_power_on_an_unclaimed_placeholder_and_a_zero_scope_group_passes() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Mods", discord::KICK_MEMBERS), role(12, "Crew", 0)],
    )
    .await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    let id = account(&state, "dee").await.id.0;
    let grant = |group: &str| AdminOp::Grant {
        id,
        group: group.into(),
    };
    for power in ["mods-power", "admin", "moderator"] {
        let r = op(&mut ann, grant(power), None).await;
        assert_eq!(
            refusal_of(&r),
            "Nobody has opened this account yet.",
            "{power}"
        );
        assert!(!groups_of(&state, "dee").await.contains(&power.to_string()));
    }
    // A group with no privileges passes: no one gains anything
    let r = op(&mut ann, grant("crew"), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::User { .. })),
        "{r:?}"
    );
    // An opened account passes too, and it no longer waits for the owner's OK
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    assert_eq!(waiting(&mut ann).await.len(), 1);
    let r = op(&mut ann, grant("mods-power"), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::User { .. })),
        "{r:?}"
    );
    assert!(
        waiting(&mut ann).await.is_empty(),
        "given by hand, the list follows"
    );
}

#[tokio::test]
async fn an_imported_groups_privileges_stay_empty() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    let save = |name: &str, scopes: &[&str]| AdminOp::GroupSave {
        create: false,
        group: GroupInfo {
            name: name.into(),
            description: "x".into(),
            badge: String::new(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            builtin: false,
        },
    };
    for name in ["crew", " CREW "] {
        let r = op(&mut ann, save(name, &["voipc:kick"]), None).await;
        assert!(refusal_of(&r).contains("-power"), "{r:?}");
    }
    assert!(a_group(&state, "crew").await.scopes.is_empty());
    // Its text can change, and any other group's privileges can
    let r = op(&mut ann, save("crew", &[]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    group(&state, "mine", None, &[]).await;
    let r = op(&mut ann, save("mine", &["voipc:kick"]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    assert_eq!(a_group(&state, "mine").await.scopes, ["voipc:kick"]);
}

/// However it came to hold something, a group gets to nobody through an import.
#[tokio::test]
async fn a_plain_group_that_came_to_hold_power_is_given_to_nobody() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Crew", 0), role(12, "Fans", 0)],
    )
    .await;
    let crew = a_group(&state, "crew").await;
    let scopes = ["voipc:kick".to_string()];
    let store = relay_of(&state).store();
    store.set_role_scopes(crew.id, &scopes).await.unwrap();
    members(&mut ann, run, vec![member(1001, "dee", &[11, 12])]).await;
    let held = groups_of(&state, "dee").await;
    assert!(!held.contains(&"crew".to_string()), "{held:?}");
    assert!(held.contains(&"fans".to_string()), "the control: {held:?}");
}

#[tokio::test]
async fn a_rerun_never_widens_a_twin() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    let done = roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    assert!(
        done.power_changed.is_empty(),
        "the control: nothing changed"
    );
    assert_eq!((done.made, done.updated), (0, 1));
    let done = roles(
        &mut ann,
        run,
        vec![role(
            11,
            "Mods",
            discord::KICK_MEMBERS | discord::BAN_MEMBERS,
        )],
    )
    .await;
    assert_eq!(done.power_changed, ["mods-power"]);
    assert_eq!(a_group(&state, "mods-power").await.scopes, ["voipc:kick"]);
    // A role newly with power gets a twin, with nobody on it
    roles(&mut ann, run, vec![role(12, "Crew", 0)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[12])]).await;
    roles(&mut ann, run, vec![role(12, "Crew", discord::KICK_MEMBERS)]).await;
    assert_eq!(a_group(&state, "crew-power").await.scopes, ["voipc:kick"]);
    assert!(waiting(&mut ann).await.is_empty());
    // A badge follows, and a name stays: gates name groups by it
    let done = roles(
        &mut ann,
        run,
        vec![role(12, "Renamed", discord::KICK_MEMBERS)],
    )
    .await;
    assert_eq!(done.made, 0);
    assert_eq!(
        a_group(&state, "crew").await.badge.as_deref(),
        Some("Renamed")
    );
    assert!(relay_of(&state)
        .store()
        .role_by_name("renamed")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_rerun_mirrors_plain_groups_and_leaves_granted_power() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    group(&state, "mine", None, &[]).await;
    roles(
        &mut ann,
        run,
        vec![
            role(11, "Mods", discord::KICK_MEMBERS),
            role(12, "Vips", discord::BAN_MEMBERS),
            role(13, "Crew", 0),
        ],
    )
    .await;
    members(&mut ann, run, vec![member(1001, "dee", &[11, 12, 13])]).await;
    let (mut dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    settled(&mut dee).await;
    let id = account(&state, "dee").await.id;
    give(&state, id.0, "mine", true).await;
    let r = op(
        &mut ann,
        AdminOp::PowerAnswer {
            id: id.0,
            group: "mods-power".into(),
            grant: true,
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { ref rows, .. }) if rows.len() == 1),
        "{r:?}"
    );

    // On Discord they lost all three
    let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!(done.kept_power, 1, "{done:?}");
    let held = groups_of(&state, "dee").await;
    assert!(
        !held.contains(&"mods".to_string()) && !held.contains(&"crew".to_string()),
        "{held:?}"
    );
    assert!(
        held.contains(&"mods-power".to_string()),
        "what the owner gave stays"
    );
    assert!(
        held.contains(&"mine".to_string()),
        "what was given here is no business of this"
    );
    assert!(
        waiting(&mut ann).await.is_empty(),
        "nothing waits for a role they lost"
    );
    // The session lives on: no power was taken
    dee.send(&ClientMessage::Ping { timestamp: 9 }).await;
    dee.expect("still here", |m| {
        matches!(m, ServerMessage::Pong { timestamp: 9 })
    })
    .await;
    assert_eq!(
        relay_of(&state)
            .accounts
            .sessions(id, l4f_accounts::util::now())
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn every_answer_writes_its_row_first() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let id = account(&state, "dee").await.id.0;
    sql(&state, "ALTER TABLE voipc_modlog RENAME TO gone").await;
    for grant in [true, false] {
        let r = op(
            &mut ann,
            AdminOp::PowerAnswer {
                id,
                group: "mods-power".into(),
                grant,
            },
            None,
        )
        .await;
        assert!(refusal_of(&r).contains("could not be kept"), "{r:?}");
    }
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    sql(&state, "ALTER TABLE gone RENAME TO voipc_modlog").await;
    assert_eq!(waiting(&mut ann).await.len(), 1, "it still waits");
}

/// The answer comes, whatever becomes of the person it was about. Each of these
/// left the admin's panel waiting when their connection was on its way out.
#[tokio::test]
async fn a_change_to_someone_whose_connection_is_ending_still_answers() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    group(&state, "fans", None, &[]).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    let (_c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let id = account(&state, "dee").await.id.0;
    let sid = *state.account_sessions.get(&id).unwrap();
    // What its writer going away leaves: a sender nobody reads
    state.sessions.get_mut(&sid).unwrap().control_tx =
        voipc_relay_control::ControlTx::placeholder();
    let r = op(
        &mut ann,
        AdminOp::Grant {
            id,
            group: "fans".into(),
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::User { .. })),
        "{r:?}"
    );
    let r = op(
        &mut ann,
        AdminOp::Revoke {
            id,
            group: "fans".into(),
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::User { .. })),
        "{r:?}"
    );
    let r = op(
        &mut ann,
        AdminOp::PowerAnswer {
            id,
            group: "mods-power".into(),
            grant: true,
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
}

/// A database failing under a frame stops the driver at once, and nothing is lost.
#[tokio::test]
async fn a_frame_that_fails_answers() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    sql(&state, "ALTER TABLE voipc_placeholders RENAME TO gone").await;
    let r = op(
        &mut ann,
        AdminOp::ImportMembers {
            run,
            members: vec![member(1001, "dee", &[])],
        },
        None,
    )
    .await;
    assert!(frame_refusal(&r).contains("could not keep"), "{r:?}");
    sql(&state, "ALTER TABLE gone RENAME TO voipc_placeholders").await;
    assert_eq!(
        members(&mut ann, run, vec![member(1001, "dee", &[])])
            .await
            .made,
        1
    );
}

/// `admin reclaim`: the next to hold that Discord login may be someone else. Back to
/// waiting, and no OK before someone has opened it again.
#[tokio::test]
async fn a_reclaimed_placeholder_holds_no_power_until_a_new_ok() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    group(&state, "mine", None, &["voipc:ban"]).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    let (dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let user = account(&state, "dee").await;
    let grant = AdminOp::PowerAnswer {
        id: user.id.0,
        group: "mods-power".into(),
        grant: true,
    };
    let r = op(&mut ann, grant.clone(), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
    assert!(groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    drop(dee);

    let relay = relay_of(&state);
    let ctx = relay.ctx(LO, "test");
    relay.reclaim(&ctx, &user).await.unwrap();
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    let row = waiting(&mut ann).await;
    assert_eq!(row.len(), 1, "it waits again");
    assert!(!row[0].claimed, "and for whoever opens it next");
    let r = op(&mut ann, grant.clone(), None).await;
    assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
    let by_hand = AdminOp::Grant {
        id: user.id.0,
        group: "mods-power".into(),
    };
    let r = op(&mut ann, by_hand, None).await;
    assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    // The plain group stays: it carries no power
    assert!(groups_of(&state, "dee").await.contains(&"mods".to_string()));

    // Someone opens it: a new OK is what it takes
    let (_again, signed) = come(&state, &subject, 1001, &[]).await.unwrap();
    assert_eq!(
        signed.name, "dee",
        "no name asked: it stays, contacts' pins know it"
    );
    assert!(!groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));
    let r = op(&mut ann, grant, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
    assert!(groups_of(&state, "dee")
        .await
        .contains(&"mods-power".to_string()));

    // The control: an account the move does not know keeps its groups, as ever
    let (_w, _) = come(&state, &subject, 5005, &["wendy"]).await.unwrap();
    let w = account(&state, "wendy").await;
    give(&state, w.id.0, "mine", true).await;
    relay.reclaim(&ctx, &w).await.unwrap();
    assert!(groups_of(&state, "wendy")
        .await
        .contains(&"mine".to_string()));
}

/// Not only what came from Discord: whatever privileges the account held were given to
/// the person before.
#[tokio::test]
async fn a_reclaim_holds_every_group_with_privileges_and_no_plain_one() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    group(&state, "reports", Some("R"), &["voipc:reports"]).await;
    group(&state, "fans", None, &[]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let user = account(&state, "dee").await;
    for name in ["moderator", "reports", "fans"] {
        let r = op(
            &mut ann,
            AdminOp::Grant {
                id: user.id.0,
                group: name.into(),
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::User { .. })),
            "{r:?}"
        );
    }
    drop(dee);

    let relay = relay_of(&state);
    relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
    let held = groups_of(&state, "dee").await;
    assert!(held.contains(&"fans".to_string()), "{held:?}");
    assert!(!held.contains(&"moderator".to_string()), "{held:?}");
    assert!(!held.contains(&"reports".to_string()), "{held:?}");
    let rows = waiting(&mut ann).await;
    let mut names: Vec<&str> = rows.iter().map(|r| r.group.as_str()).collect();
    names.sort();
    assert_eq!(names, ["moderator", "reports"]);
    assert!(rows.iter().all(|r| !r.claimed), "{rows:?}");
    let shown = rows.iter().find(|r| r.group == "reports").unwrap();
    assert_eq!(shown.badge, "R", "no twin to take it from: its own");
    // The account's history says so
    let r = op(&mut ann, AdminOp::User { id: user.id.0 }, None).await;
    let AccountReply::Admin(AdminReply::User { audit, .. }) = &r else {
        panic!("{r:?}")
    };
    assert!(
        audit
            .iter()
            .any(|a| a.event == "role_revoke" && a.detail.starts_with("reports: waits")),
        "{audit:?}"
    );

    // Someone opens it: they hold neither until the OK, and then both
    let (_again, _) = come(&state, &subject, 1001, &[]).await.unwrap();
    let held = groups_of(&state, "dee").await;
    assert!(!held.contains(&"moderator".to_string()), "{held:?}");
    assert!(!held.contains(&"reports".to_string()), "{held:?}");
    for name in ["moderator", "reports"] {
        let r = op(
            &mut ann,
            AdminOp::PowerAnswer {
                id: user.id.0,
                group: name.into(),
                grant: true,
            },
            None,
        )
        .await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
            "{r:?}"
        );
        assert!(groups_of(&state, "dee").await.contains(&name.to_string()));
    }
}

/// The claim is the one door from nobody to somebody: however an unopened account came
/// to hold a group, whoever walks through holds no power until an admin says OK.
#[tokio::test]
async fn every_order_of_grant_save_claim_and_reclaim_leaves_a_new_opener_with_no_power() {
    #[derive(Clone, Copy, Debug)]
    enum Order {
        /// `plain`, by an admin
        GrantPlain,
        /// `plain` comes to hold something
        Gains,
        /// And no longer does
        Loses,
        /// `power`, by an admin, who is refused it on an account nobody opened
        GrantPower,
        /// `power`, from the shell, which refuses nothing
        ShellPower,
        Claim,
        Reclaim,
    }
    use Order::*;
    #[rustfmt::skip]
    let waits: [(&[Order], &str); 6] = [
        (&[ShellPower], "power"),
        (&[Claim, Reclaim, ShellPower], "power"),
        (&[GrantPlain, Gains], "plain"),
        (&[Claim, GrantPower, Reclaim], "power"),
        (&[Claim, GrantPlain, Reclaim, Gains], "plain"),
        (&[Claim, Reclaim, GrantPlain, Gains], "plain"),
    ];
    #[rustfmt::skip]
    let stays: [(&[Order], &str); 2] = [
        // Nothing to hold
        (&[GrantPlain, Gains, Loses], "plain"),
        // The person opened first: any group's save reaches them
        (&[Claim, GrantPlain, Gains], "plain"),
    ];
    let orders = waits
        .iter()
        .map(|(o, g)| (*o, *g, true))
        .chain(stays.iter().map(|(o, g)| (*o, *g, false)));
    for (order, name, held_back) in orders {
        let (state, _db, subject) = relay(RegistrationMode::Open).await;
        let (mut ann, _, run) = running(&state).await;
        group(&state, "plain", None, &[]).await;
        group(&state, "power", None, &["voipc:kick"]).await;
        members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        let id = account(&state, "dee").await.id;
        let save = |scopes: &[&str]| AdminOp::GroupSave {
            create: false,
            group: GroupInfo {
                name: "plain".into(),
                description: "x".into(),
                badge: String::new(),
                scopes: strings(scopes),
                builtin: false,
            },
        };
        let grant = |group: &str| AdminOp::Grant {
            id: id.0,
            group: group.into(),
        };
        let mut open = None;
        let mut named = false;
        for step in order {
            let r = match step {
                GrantPlain => Some(op(&mut ann, grant("plain"), None).await),
                Gains => Some(op(&mut ann, save(&["voipc:kick"]), None).await),
                Loses => Some(op(&mut ann, save(&[]), None).await),
                GrantPower => Some(op(&mut ann, grant("power"), None).await),
                ShellPower => {
                    let relay = relay_of(&state);
                    relay
                        .accounts
                        .grant_role_as_host(&relay.ctx(LO, "test"), id, "power")
                        .await
                        .unwrap();
                    None
                }
                Claim => {
                    let names: &[&str] = if named { &[] } else { &["dee"] };
                    let (c, _) = come(&state, &subject, 1001, names).await.unwrap();
                    open = Some(c);
                    named = true;
                    None
                }
                Reclaim => {
                    open = None;
                    let user = account(&state, "dee").await;
                    let relay = relay_of(&state);
                    relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
                    None
                }
            };
            if let Some(r) = r {
                assert!(
                    matches!(
                        r,
                        AccountReply::Admin(AdminReply::User { .. } | AdminReply::Groups { .. })
                    ),
                    "{order:?}, {step:?}: {r:?}"
                );
            }
        }
        let _new_opener = match open {
            Some(c) => c,
            None => {
                let names: &[&str] = if named { &[] } else { &["dee"] };
                come(&state, &subject, 1001, names).await.unwrap().0
            }
        };
        let held = groups_of(&state, "dee").await;
        let rows = waiting(&mut ann).await;
        let wanting = rows.iter().find(|r| r.group == name);
        if held_back {
            assert!(!held.contains(&name.to_string()), "{order:?}: {held:?}");
            let row = wanting.unwrap_or_else(|| panic!("{order:?}: {rows:?}"));
            assert!(row.claimed, "{order:?}: to be answered at once");
            let r = op(
                &mut ann,
                AdminOp::PowerAnswer {
                    id: id.0,
                    group: name.into(),
                    grant: true,
                },
                None,
            )
            .await;
            assert!(
                matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
                "{order:?}: {r:?}"
            );
        } else {
            assert!(held.contains(&name.to_string()), "{order:?}: {held:?}");
            assert!(wanting.is_none(), "{order:?}: {rows:?}");
        }
    }
}

/// Reclaiming the only `*` would leave nobody to say OK, and leaving it would hand `*`
/// to whoever holds that Discord login next.
#[tokio::test]
async fn the_last_admin_is_refused_a_reclaim_and_nothing_changes() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    drop(dee);
    let user = account(&state, "dee").await;
    let them = account(&state, "ann").await.id;
    let relay = relay_of(&state);
    let ctx = relay.ctx(LO, "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, user.id, "admin")
        .await
        .unwrap();
    relay
        .accounts
        .grant_role_as_host(&ctx, user.id, "moderator")
        .await
        .unwrap();
    relay
        .accounts
        .revoke_role_as_host(&ctx, them, "admin")
        .await
        .unwrap();
    let waits = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting";

    let err = relay.reclaim(&ctx, &user).await.unwrap_err();
    assert!(
        err.contains("admin holds the last admin group here"),
        "{err}"
    );
    assert!(err.contains("give it to another account first"), "{err}");
    assert!(relay.identity(user.id).await.unwrap().is_some());
    assert!(!relay.vault(user.id).await.unwrap().is_empty());
    let held = groups_of(&state, "dee").await;
    assert!(held.contains(&"admin".to_string()), "{held:?}");
    assert!(held.contains(&"moderator".to_string()), "{held:?}");
    assert_eq!(count(&state, waits).await, 0);

    // The control: with a second `*` it goes through, and both wait
    relay
        .accounts
        .grant_role_as_host(&ctx, them, "admin")
        .await
        .unwrap();
    relay.reclaim(&ctx, &user).await.unwrap();
    assert!(relay.identity(user.id).await.unwrap().is_none());
    let held = groups_of(&state, "dee").await;
    assert!(!held.contains(&"admin".to_string()), "{held:?}");
    assert!(!held.contains(&"moderator".to_string()), "{held:?}");
    assert_eq!(count(&state, waits).await, 2);
}

/// Only the shell can do this: `*` given to an account nobody opened, and no other. The
/// claim is refused, and the log says what to do; nothing of it is left behind.
#[tokio::test]
async fn a_claim_meeting_the_last_admin_is_refused_and_nothing_changes() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let user = account(&state, "dee").await;
    let them = account(&state, "ann").await.id;
    let relay = relay_of(&state);
    let ctx = relay.ctx(LO, "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, user.id, "admin")
        .await
        .unwrap();
    relay
        .accounts
        .revoke_role_as_host(&ctx, them, "admin")
        .await
        .unwrap();
    let waits = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_power_waiting";

    assert!(come(&state, &subject, 1001, &["dee"]).await.is_err());
    assert!(relay.identity(user.id).await.unwrap().is_none());
    assert!(relay.vault(user.id).await.unwrap().is_empty());
    assert!(relay.placeholder_open(user.id).await.unwrap());
    let held = groups_of(&state, "dee").await;
    assert!(held.contains(&"admin".to_string()), "{held:?}");
    assert_eq!(count(&state, waits).await, 0);

    // The control: with another `*` the claim goes through, and `*` waits for an OK
    relay
        .accounts
        .grant_role_as_host(&ctx, them, "admin")
        .await
        .unwrap();
    let (_dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let held = groups_of(&state, "dee").await;
    assert!(!held.contains(&"admin".to_string()), "{held:?}");
    assert_eq!(count(&state, waits).await, 1);
}

// ── What the review of the move found ──

/// As a channel, a category and an emote: what the owner removed here stays removed,
/// on the next run and with its members. Starting over is an undo.
#[tokio::test]
async fn a_group_a_gate_names_cannot_be_deleted_under_another_spelling() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Crew", 0), role(12, "Fans", 0)],
    )
    .await;
    let mut gated = a_channel(601, "gated");
    gated.see = ImportGate::Roles(vec![11]);
    assert!(channels(&mut ann, run, vec![gated]).await.is_empty());
    assert_eq!(gate_of(&state, 601).await.groups, strings(&["crew"]));

    let delete = |name: &str| AdminOp::GroupDelete { name: name.into() };
    for name in ["crew", " CREW ", "Crew"] {
        let r = op(&mut ann, delete(name), None).await;
        assert!(
            matches!(&r, AccountReply::Error { reason, .. }
                if reason.starts_with("#gated lets in")),
            "{name:?}: {r:?}"
        );
    }
    let store = relay_of(&state).store();
    assert!(store.role_by_name("crew").await.unwrap().is_some());
    // The control: a group no gate names goes, however it is written
    let r = op(&mut ann, delete(" FANS "), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    assert!(store.role_by_name("fans").await.unwrap().is_none());
}

/// Whoever may not make a step hears one refusal, whatever they name: anything else
/// says which accounts nobody has opened and which groups exist.
#[tokio::test]
async fn a_step_asks_for_power_before_it_answers() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Mods", discord::KICK_MEMBERS), role(12, "Crew", 0)],
    )
    .await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    let unopened = account(&state, "dee").await.id.0;
    let (mut pat, _) = register(&state, "pat").await;
    let (_oli, opened) = register(&state, "oli").await;
    let grant = |id: [u8; 16], group: &str| AdminOp::Grant {
        id,
        group: group.into(),
    };
    let revoke = |group: &str| AdminOp::Revoke {
        id: opened.id,
        group: group.into(),
    };
    let save = |name: &str| AdminOp::GroupSave {
        create: false,
        group: GroupInfo {
            name: name.into(),
            description: String::new(),
            badge: String::new(),
            scopes: strings(&["voipc:kick"]),
            builtin: false,
        },
    };
    for step in [
        grant(unopened, "admin"),
        grant(opened.id, "admin"),
        grant(opened.id, "crew"),
        grant(opened.id, "no-such"),
        revoke("crew"),
        revoke("no-such"),
        save("crew"),
        save("no-such"),
        AdminOp::Reset2fa { id: opened.id },
    ] {
        let asked = format!("{step:?}");
        let r = op(&mut pat, step, None).await;
        assert_eq!(refusal_of(&r), "You are not allowed to do that.", "{asked}");
    }
    // The controls: who holds the power still hears what the step found
    let (mut uma, ..) = holder(&state, "uma", &["users:admin"]).await;
    let r = op(&mut uma, grant(unopened, "admin"), None).await;
    assert_eq!(refusal_of(&r), "Nobody has opened this account yet.");
    let (mut roly, ..) = holder(&state, "roly", &["roles:admin"]).await;
    let r = op(&mut roly, save("crew"), None).await;
    assert!(refusal_of(&r).contains("came from Discord"), "{r:?}");
}

/// A group a gate names is not deleted, and the refusal does not open what the gate
/// closed: only someone who can see the channel hears which one.
#[tokio::test]
async fn a_group_delete_names_a_channel_only_to_who_can_see_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    let mut gated = a_channel(601, "gated");
    gated.see = ImportGate::Roles(vec![11]);
    assert!(channels(&mut ann, run, vec![gated]).await.is_empty());
    let delete = |name: &str| AdminOp::GroupDelete { name: name.into() };

    // Their own codes are no way in
    let (mut pat, _) = register(&state, "pat").await;
    let secret = totp_on(&mut pat).await;
    settled(&mut pat).await;
    for name in ["crew", "no-such"] {
        let r = op(&mut pat, delete(name), Some(code(&secret))).await;
        assert_eq!(refusal_of(&r), "You are not allowed to do that.", "{name}");
    }

    // Who manages groups from outside the gate hears that one exists, not which
    let (mut roly, ri, secret) = holder(&state, "roly", &["roles:admin"]).await;
    let r = op(&mut roly, delete("crew"), Some(code(&secret))).await;
    let reason = refusal_of(&r);
    assert!(reason.contains("cannot see"), "{reason}");
    assert!(!reason.contains("gated"), "{reason}");
    let store = relay_of(&state).store();
    assert!(store.role_by_name("crew").await.unwrap().is_some());

    // One they can see is named ahead of it, whichever the map gives first
    let open = create(&mut ann, "open", false).await;
    let set_speakers = async |list: &[&str]| {
        let mut channels = state.channels.write().await;
        channels.get_mut(&open).unwrap().gate.speakers = strings(list);
    };
    set_speakers(&["crew"]).await;
    let r = op(&mut roly, delete("crew"), None).await;
    assert!(refusal_of(&r).starts_with("#open lets in"), "{r:?}");
    set_speakers(&[]).await;

    // The controls: inside the gate, and `*`
    give(&state, ri.id, "crew", true).await;
    let r = op(&mut roly, delete("crew"), None).await;
    assert!(refusal_of(&r).starts_with("#gated lets in"), "{r:?}");
    let r = op(&mut ann, delete("crew"), None).await;
    assert!(refusal_of(&r).starts_with("#gated lets in"), "{r:?}");
    assert!(store.role_by_name("crew").await.unwrap().is_some());
}

#[tokio::test]
async fn a_group_deleted_here_stays_deleted_and_is_named() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = running(&state).await;
    let the_roles = || {
        vec![
            role(11, "Fans", 0),
            role(12, "Mods", discord::KICK_MEMBERS),
            role(13, "Crew", 0),
        ]
    };
    roles(&mut ann, run, the_roles()).await;
    let delete = |name: &str| AdminOp::GroupDelete { name: name.into() };
    for name in ["fans", " MODS-POWER "] {
        let r = op(&mut ann, delete(name), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
            "{r:?}"
        );
    }
    let done = roles(&mut ann, run, the_roles()).await;
    assert_eq!(done.made, 0, "not one made again");
    assert_eq!(done.skipped, ["Fans", "Mods"]);
    assert_eq!(done.updated, 2, "mods, crew: the controls");
    let store = relay_of(&state).store();
    assert!(store.role_by_name("fans").await.unwrap().is_none());
    assert!(store.role_by_name("mods-power").await.unwrap().is_none());
    assert_eq!(a_group(&state, "crew").await.badge.as_deref(), Some("Crew"));

    // Nor with its members, on the list for an OK or off it
    let rows = vec![member(1001, "dee", &[11, 12, 13])];
    members(&mut ann, run, rows).await;
    let held = groups_of(&state, "dee").await;
    assert!(!held.contains(&"fans".to_string()), "{held:?}");
    assert!(held.contains(&"mods".to_string()), "{held:?}");
    assert!(held.contains(&"crew".to_string()), "{held:?}");
    assert!(waiting(&mut ann).await.is_empty());
    // One nobody asked about is not marked: a group made by hand has no row
    group(&state, "byhand", None, &[]).await;
    let r = op(&mut ann, delete("byhand"), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items WHERE kind IN (4, 5)"
        )
        .await,
        2
    );

    // An undo takes the marks with the run, and the next run starts over
    end(&mut ann, run).await;
    undo_all(&mut ann, run).await;
    tidied(&state).await;
    let run = begin(&mut ann, &secret).await;
    let done = roles(&mut ann, run, the_roles()).await;
    assert_eq!(done.skipped, Vec::<String>::new());
    assert_eq!(done.made, 4);
}

/// A group an undo kept stays in the ledger under a run that is gone. Removing it now
/// must not leave a mark that run could never clear: no new run could begin.
#[tokio::test]
async fn deleting_a_group_an_undo_kept_does_not_stop_the_next_run() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let mut m = moved(&state, &subject).await;
    let gate = ChannelGate {
        groups: strings(&["crew"]),
        speakers: vec![],
    };
    let r = op(&mut m.ann, save_op(None, "byhand", true, Some(gate)), None).await;
    saved(&r);
    let all = undo_all(&mut m.ann, m.run).await;
    assert_eq!(all.groups_kept, ["crew"]);
    tidied(&state).await;
    let byhand = state
        .channels
        .read()
        .await
        .values()
        .find(|c| c.info.name == "byhand")
        .map(|c| c.info.channel_id)
        .unwrap();
    let open = ChannelGate::default();
    let step = AdminOp::GateSet {
        channel_id: byhand,
        gate: open,
    };
    op(&mut m.ann, step, None).await;
    let r = op(
        &mut m.ann,
        AdminOp::GroupDelete {
            name: "crew".into(),
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    let secret = m.secret.clone();
    let run = begin(&mut m.ann, &secret).await;
    assert_ne!(run, m.run);
    let done = roles(&mut m.ann, run, vec![role(11, "Crew", 0)]).await;
    assert_eq!(done.made, 1, "starting over brings it back");
}

/// The other order: a later run took that group up, and it goes while that run stands.
/// It is that run's now: it stays deleted until that run is undone.
#[tokio::test]
async fn a_group_a_later_run_took_up_stays_deleted() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let mut m = moved(&state, &subject).await;
    let gate = ChannelGate {
        groups: strings(&["crew"]),
        speakers: vec![],
    };
    let r = op(&mut m.ann, save_op(None, "byhand", true, Some(gate)), None).await;
    saved(&r);
    let all = undo_all(&mut m.ann, m.run).await;
    assert_eq!(all.groups_kept, ["crew"]);
    tidied(&state).await;
    let secret = m.secret.clone();

    let took_up = begin(&mut m.ann, &secret).await;
    let done = roles(&mut m.ann, took_up, vec![role(11, "Crew", 0)]).await;
    assert_eq!((done.made, done.updated), (0, 1));
    end(&mut m.ann, took_up).await;
    let byhand = state
        .channels
        .read()
        .await
        .values()
        .find(|c| c.info.name == "byhand")
        .map(|c| c.info.channel_id)
        .unwrap();
    let step = AdminOp::GateSet {
        channel_id: byhand,
        gate: ChannelGate::default(),
    };
    op(&mut m.ann, step, None).await;
    let delete = AdminOp::GroupDelete {
        name: "crew".into(),
    };
    let r = op(&mut m.ann, delete, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );

    let delta = begin(&mut m.ann, &secret).await;
    let done = roles(&mut m.ann, delta, vec![role(11, "Crew", 0)]).await;
    assert_eq!(done.made, 0, "not made again");
    assert_eq!(done.skipped, ["Crew"]);
    members(&mut m.ann, delta, vec![member(1002, "eve", &[11])]).await;
    let store = relay_of(&state).store();
    assert!(store.role_by_name("crew").await.unwrap().is_none());
    let held = groups_of(&state, "eve").await;
    assert!(!held.contains(&"crew".to_string()), "{held:?}");

    // Undoing what took it up clears the mark, and a new run may begin and start over
    end(&mut m.ann, delta).await;
    undo_all(&mut m.ann, delta).await;
    undo_all(&mut m.ann, took_up).await;
    tidied(&state).await;
    let run = begin(&mut m.ann, &secret).await;
    let done = roles(&mut m.ann, run, vec![role(11, "Crew", 0)]).await;
    assert_eq!(done.made, 1, "starting over brings it back");
}
