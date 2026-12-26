//! The placeholder accounts a run makes for Discord members.

use super::*;

// ── Making accounts ──

/// The sign-up gate is closed and the account is there all the same: the bytes it
/// was written under are the ones a Discord sign-in looks up.
#[tokio::test]
async fn a_placeholder_signs_in_by_the_bytes_a_sign_in_looks_up() {
    for mode in [RegistrationMode::Invite, RegistrationMode::Closed] {
        let (state, _db, subject) = relay(mode).await;
        let (mut ann, secret) = invited_admin(&state, "ann").await;
        let run = begin(&mut ann, &secret).await;
        let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
        assert_eq!(done.made, 1, "{done:?}");
        let (_c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
        assert_eq!(signed.name, "dee");
        assert!(signed.recovery.is_some(), "a first sign-in");
        // Someone else's Discord: the door stays shut
        let refused = come(&state, &subject, 3003, &["eve"]).await.err();
        assert!(refused
            .unwrap()
            .contains("No account here uses that sign-in"));
    }
}

#[tokio::test]
async fn an_import_writes_no_log_membership() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    assert!(relay_of(&state)
        .placeholder_open(account(&state, "dee").await.id)
        .await
        .unwrap());
    for table in ["voipc_members", "voipc_pending"] {
        let n = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {table}");
        assert_eq!(count(&state, &n).await, 0, "{table}");
    }
}

#[tokio::test]
async fn a_second_run_changes_nothing_it_should_not() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let shown = |name: &str| ImportMember {
        shown_as: name.into(),
        ..member(1001, "dee", &[])
    };
    let done = members(&mut ann, run, vec![shown("Dee One")]).await;
    assert_eq!(done.made, 1, "{done:?}");
    let first = account(&state, "dee").await;
    let name_of = |id: [u8; 16]| {
        let state = state.clone();
        async move {
            relay_of(&state)
                .profiles(&[id])
                .await
                .unwrap()
                .remove(0)
                .name
        }
    };
    assert_eq!(name_of(first.id.0).await.as_deref(), Some("Dee One"));

    // Waiting: a nickname and a new Discord name
    let again = ImportMember {
        username: "renamed".into(),
        ..shown("Dee Two")
    };
    let done = members(&mut ann, run, vec![again.clone()]).await;
    assert_eq!((done.made, done.updated), (0, 1), "{done:?}");
    assert_eq!(account(&state, "dee").await.id, first.id, "same account");
    assert!(relay_of(&state)
        .store()
        .user_by_username("renamed")
        .await
        .unwrap()
        .is_none());
    assert_eq!(name_of(first.id.0).await.as_deref(), Some("Dee Two"));
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders"
        )
        .await,
        1
    );

    // Not on this Discord server any more, or only on another one moved here too: the row says
    // nothing of a name or a date, so both stay
    let joined = "SELECT CAST(COALESCE(MAX(joined_at), 0) AS BIGINT) FROM voipc_placeholders";
    let before = count(&state, joined).await;
    assert_ne!(before, 0);
    let left = ImportMember {
        joined_at: 0,
        ..member(1001, "dee", &[])
    };
    members(&mut ann, run, vec![left]).await;
    assert_eq!(name_of(first.id.0).await.as_deref(), Some("Dee Two"));
    assert_eq!(count(&state, joined).await, before);

    // Once opened it is theirs
    let (_c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    members(&mut ann, run, vec![shown("Dee Three")]).await;
    assert_eq!(name_of(first.id.0).await.as_deref(), Some("Dee Two"));
}

#[tokio::test]
async fn a_run_that_died_between_writes_heals() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let id = account(&state, "dee").await.id;
    let no_cred = "DELETE FROM acct_credentials WHERE kind = 'oauth:discord'";
    // The account, and neither the row nor the way in
    sql(&state, "DELETE FROM voipc_placeholders").await;
    sql(&state, no_cred).await;
    let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert!(done.failed.is_empty(), "{done:?}");
    assert_eq!(
        account(&state, "dee").await.id,
        id,
        "found again, not a new one"
    );
    assert!(relay_of(&state).placeholder_open(id).await.unwrap());
    // The account and the row, no way in
    sql(&state, no_cred).await;
    let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert!(done.failed.is_empty(), "{done:?}");
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
}

#[tokio::test]
async fn an_account_already_linked_counts_as_claimed_and_keeps_its_name() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let (_w, wendy, _) = register_with(&state, "wendy").await;
    let id = AccountId(wendy.id);
    link_directly(&state, id, "2002").await;
    roles(&mut ann, run, vec![role(11, "Crew", 2)]).await;
    let done = members(
        &mut ann,
        run,
        vec![ImportMember {
            shown_as: "Nick".into(),
            ..member(2002, "wendy_on_discord", &[11])
        }],
    )
    .await;
    assert_eq!((done.made, done.updated), (0, 1), "{done:?}");
    assert_eq!(account(&state, "wendy").await.id, id);
    assert!(
        !relay_of(&state).placeholder_open(id).await.unwrap(),
        "opened"
    );
    assert!(groups_of(&state, "wendy")
        .await
        .contains(&"crew".to_string()));
    assert_eq!(
        relay_of(&state).profiles(&[id.0]).await.unwrap()[0].name,
        None
    );
    // It is on the list like anyone, and can be answered
    let row = waiting(&mut ann).await;
    assert_eq!((row[0].name.as_str(), row[0].claimed), ("wendy", true));
}

#[tokio::test]
async fn someone_who_unlinked_is_not_linked_again() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    sql(
        &state,
        "DELETE FROM acct_credentials WHERE kind = 'oauth:discord'",
    )
    .await;
    let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!(done.unlinked, 1, "{done:?}");
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM acct_credentials WHERE kind = 'oauth:discord'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_nickname_that_would_pass_for_someone_is_dropped() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let rows = [
        ("@admin", 1u64, 1),
        ("bob#1234", 2, 1),
        ("ann", 3, 1),
        ("A nice name", 4, 0),
    ];
    for (shown, id, dropped) in rows {
        let done = members(
            &mut ann,
            run,
            vec![ImportMember {
                shown_as: shown.into(),
                ..member(5000 + id, &format!("person{id}"), &[])
            }],
        )
        .await;
        assert_eq!(done.nicknames_dropped, dropped, "{shown}");
        let who = account(&state, &format!("person{id}")).await;
        let name = relay_of(&state)
            .profiles(&[who.id.0])
            .await
            .unwrap()
            .remove(0)
            .name;
        assert_eq!(name.is_some(), dropped == 0, "{shown}");
    }
}

#[tokio::test]
async fn a_role_named_admin_or_moderator_never_joins_the_built_in_group() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let before = (
        a_group(&state, "admin").await,
        a_group(&state, "moderator").await,
    );
    let done = roles(
        &mut ann,
        run,
        vec![
            role(111_111, "Admin", discord::ADMINISTRATOR),
            role(222_222, "Moderator", discord::KICK_MEMBERS),
            role(333_333, "user", 0),
        ],
    )
    .await;
    assert!(done.skipped.is_empty(), "{:?}", done.skipped);
    members(
        &mut ann,
        run,
        vec![member(1001, "dee", &[111_111, 222_222, 333_333])],
    )
    .await;
    let after = (
        a_group(&state, "admin").await,
        a_group(&state, "moderator").await,
    );
    assert_eq!(after.0.scopes, before.0.scopes);
    assert_eq!(after.1.scopes, before.1.scopes);
    let mut held = groups_of(&state, "dee").await;
    held.sort();
    assert_eq!(
        held,
        ["admin-111111", "moderator-222222", "user", "user-333333"]
    );
    // The names came from Discord's, so the control is that they read as such
    assert_eq!(
        a_group(&state, "admin-111111").await.badge.as_deref(),
        Some("Admin")
    );
    assert!(a_group(&state, "admin-111111").await.scopes.is_empty());
    assert_eq!(
        a_group(&state, "admin-111111-power").await.scopes,
        discord::FINE_SCOPES
    );
    assert!(a_group(&state, "admin-111111-power").await.badge.is_none());
    assert!(!a_group(&state, "admin-111111-power")
        .await
        .scopes
        .iter()
        .any(|s| s == "*"));
}

#[tokio::test]
async fn at_most_200_rows() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let many = |n: u64| {
        (1..=n)
            .map(|i| member(5000 + i, "x", &[]))
            .collect::<Vec<_>>()
    };
    let r = op(
        &mut ann,
        AdminOp::ImportMembers {
            run,
            members: many(201),
        },
        None,
    )
    .await;
    assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
    let r = op(
        &mut ann,
        AdminOp::ImportBans {
            run,
            bans: (1..=201).map(|dc_id| ImportBan { dc_id }).collect(),
        },
        None,
    )
    .await;
    assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
    let r = op(
        &mut ann,
        AdminOp::ImportRoles {
            run,
            roles: (1..=201).map(|i| role(i, "x", 0)).collect(),
        },
        None,
    )
    .await;
    frame_refusal(&r);
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders"
        )
        .await,
        0,
        "refused whole"
    );
    // An id that does not fit the column, and one member with too many roles
    for bad in [
        member(u64::MAX, "x", &[]),
        member(0, "x", &[]),
        member(5, "x", &vec![1; 251]),
    ] {
        let r = op(
            &mut ann,
            AdminOp::ImportMembers {
                run,
                members: vec![bad],
            },
            None,
        )
        .await;
        frame_refusal(&r);
    }
    // The control: exactly at the limit
    let done = members(&mut ann, run, many(200)).await;
    assert_eq!(done.made, 200, "{done:?}");
}

#[tokio::test]
async fn the_guilds_everyone_role_makes_no_group() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let done = roles(
        &mut ann,
        run,
        vec![
            role(GUILD_ID, "@everyone", discord::MENTION_EVERYONE),
            role(11, "Crew", 0),
        ],
    )
    .await;
    assert_eq!(done.skipped, ["@everyone"]);
    assert_eq!(done.made, 1, "the control");
    assert!(relay_of(&state)
        .store()
        .role_by_name("everyone")
        .await
        .unwrap()
        .is_none());
}

/// The owner's order: the top of Discord's list comes first, below what was here.
#[tokio::test]
async fn imported_groups_keep_discords_order_below_the_ones_here() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let mut top = role(11, "Top", 0);
    top.position = 9;
    let mut low = role(12, "Low", 0);
    low.position = 2;
    roles(&mut ann, run, vec![low, top]).await;
    let order: Vec<String> = relay_of(&state)
        .groups_in_order()
        .await
        .unwrap()
        .into_iter()
        .map(|(r, _)| r.name)
        .collect();
    let at = |name: &str| order.iter().position(|n| n == name).unwrap();
    assert!(
        at("admin") < at("top") && at("moderator") < at("top"),
        "{order:?}"
    );
    assert!(at("user") < at("top"), "{order:?}");
    assert!(at("top") < at("low"), "{order:?}");
    let looks = relay_of(&state).group_styles().await.unwrap();
    let top = looks.iter().find(|s| s.badge == "Top").unwrap();
    assert_eq!(top.color, Some(0x11_22_33));
    assert!(top.section, "Discord's hoist");
}

/// W2-24: a run stopped between making a group and its ledger row. The next run got
/// "taken", made `<name>-<tail>` beside it, and no undo ever took the first.
#[tokio::test]
async fn a_group_a_stopped_run_made_is_taken_up_by_the_next() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let names = || async {
        let mut v: Vec<String> = relay_of(&state)
            .store()
            .roles()
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect();
        v.sort();
        v
    };
    let rows = || vec![role(11, "Mods", discord::KICK_MEMBERS), role(12, "Crew", 0)];
    assert_eq!(
        roles(&mut ann, run, rows()).await.made,
        3,
        "a twin for Mods"
    );
    let before = names().await;
    // Where it stopped: made, and not written down
    sql(&state, "DELETE FROM voipc_import_groups").await;
    // The control: one that differs is someone's own, and stays theirs
    sql(
        &state,
        "UPDATE acct_roles SET description = 'Ours' WHERE name = 'crew'",
    )
    .await;
    assert_eq!(roles(&mut ann, run, rows()).await.made, 3);
    let after = names().await;
    let new: Vec<_> = after.iter().filter(|n| !before.contains(n)).collect();
    assert_eq!(new.len(), 1, "{before:?} -> {after:?}");
    assert!(new[0].starts_with("crew-"), "{new:?}");
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_groups"
        )
        .await,
        3
    );
    // And an undo takes what the run made, the first group with it
    undo_all(&mut ann, run).await;
    let left = names().await;
    assert!(!left.iter().any(|n| n.starts_with("mods")), "{left:?}");
    assert!(left.contains(&"crew".to_string()), "{left:?}");
}

/// A member limit never comes of this: only a role that would not fit one list.
#[tokio::test]
async fn a_group_list_past_a_frame_skips_and_says_so() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let many = |from: u64, n: u64| {
        (from..from + n)
            .map(|i| {
                let mut r = role(i, &format!("role number {i}"), discord::ADMINISTRATOR);
                r.position = i as u32;
                r
            })
            .collect::<Vec<_>>()
    };
    let a = roles(&mut ann, run, many(1000, 100)).await;
    let b = roles(&mut ann, run, many(2000, 200)).await;
    assert!(a.skipped.is_empty(), "{:?}", a.skipped);
    assert!(!b.skipped.is_empty(), "the control: this was too many");
    // The list goes out, whole
    let list = op(&mut ann, AdminOp::Groups, None).await;
    let AccountReply::Admin(AdminReply::Groups { groups }) = list else {
        panic!("{list:?}")
    };
    assert!(groups.len() > 100);
    // The top of the frame made it, the bottom is what was left out
    assert!(
        groups.iter().any(|g| g.name == "rolenumber2199"),
        "top kept"
    );
    assert!(
        b.skipped.iter().any(|s| s == "role number 2000"),
        "{:?}",
        b.skipped
    );
    // A role that does not fit is no reason to refuse its people
    let done = members(&mut ann, run, vec![member(1001, "dee", &[2000, 2199])]).await;
    assert_eq!(done.made, 1, "{done:?}");
    assert!(groups_of(&state, "dee")
        .await
        .contains(&"rolenumber2199".to_string()));
}

#[tokio::test]
async fn the_moderator_widen_leaves_a_twin_alone() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "moderator-x", discord::KICK_MEMBERS)],
    )
    .await;
    let old: Vec<String> = ["voipc:ban", "voipc:channels", "voipc:kick"]
        .map(String::from)
        .to_vec();
    let store = relay_of(&state).store().clone();
    let twin = a_group(&state, "moderator-x-power").await;
    store.set_role_scopes(twin.id, &old).await.unwrap();
    let m = a_group(&state, "moderator").await;
    store.set_role_scopes(m.id, &old).await.unwrap();
    sql(&state, "DELETE FROM voipc_meta WHERE k = 'moderator_1_10'").await;
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    crate::accounts::Relay::open_with(&config.accounts, store.clone(), &[9u8; 32])
        .await
        .unwrap();
    assert!(
        a_group(&state, "moderator").await.scopes.len() > 3,
        "the control: it widened"
    );
    assert_eq!(a_group(&state, "moderator-x-power").await.scopes, old);
}

/// An admin may give a Discord-made group Share history, and nothing else: it stays a
/// plain group, handed out by the next import and kept through a claim, or the gates
/// that name it would throw people out. The owner's ruling.
#[tokio::test]
async fn a_share_only_group_sits_on_an_imported_group() {
    const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    let save = |scopes: &[&str]| AdminOp::GroupSave {
        create: false,
        group: GroupInfo {
            name: "crew".into(),
            description: String::new(),
            badge: String::new(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            builtin: false,
        },
    };
    // The control: anything else is refused, for the -power group to carry
    let r = op(&mut ann, save(&[SHARE, "voipc:kick"]), Some(code(&secret))).await;
    assert!(matches!(r, AccountReply::Error { .. }), "{r:?}");
    assert!(a_group(&state, "crew").await.scopes.is_empty());
    let r = op(&mut ann, save(&[SHARE]), Some(code(&secret))).await;
    assert!(!matches!(r, AccountReply::Error { .. }), "saved: {r:?}");
    assert_eq!(a_group(&state, "crew").await.scopes, [SHARE]);

    // The next import still hands it out, and a claim keeps it
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    assert!(groups_of(&state, "dee").await.contains(&"crew".to_string()));
    assert!(waiting(&mut ann).await.is_empty());
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    settled(&mut c).await;
    assert!(
        groups_of(&state, "dee").await.contains(&"crew".to_string()),
        "the claim leaves it"
    );
    assert!(
        waiting(&mut ann).await.is_empty(),
        "and it waits for nobody"
    );
    let user = account(&state, "dee").await;
    let sid = *state.account_sessions.get(&user.id.0).unwrap();
    let s = state.sessions.get(&sid).unwrap();
    let a = s.account.as_ref().unwrap();
    assert_eq!(a.scopes, [SHARE]);
    assert!(!s.is_moderator && a.standing.groups.contains(&"crew".to_string()));
}

/// Discord never says Share history, so an admin adding it to a held-back group
/// changes nothing that a next import should report.
#[tokio::test]
async fn share_history_on_a_held_back_group_is_not_power_changed() {
    const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    let twin = a_group(&state, "mods-power").await;
    relay_of(&state)
        .store()
        .set_role_scopes(twin.id, &["voipc:kick".to_string(), SHARE.to_string()])
        .await
        .unwrap();
    let done = roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    assert!(done.power_changed.is_empty(), "{:?}", done.power_changed);
    // The control: what Discord does say still shows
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
}

// ── What the review of the move found ──

#[tokio::test]
async fn a_look_alike_does_not_take_a_name_from_whoever_has_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    // Older ids first, as Discord's list comes
    let rows = vec![
        member(1001, "_alice", &[]),
        member(1002, ".alice", &[]),
        member(1003, "-alice", &[]),
        member(1004, "alice", &[]),
    ];
    members(&mut ann, run, rows).await;
    let id_of = |dc_id: u64| relay_of(&state).placeholder_id(dc_id);
    assert_eq!(account(&state, "alice").await.id, id_of(1004));
    assert_eq!(account(&state, "alice-1001").await.id, id_of(1001));
    assert_eq!(account(&state, "alice-1002").await.id, id_of(1002));
    assert_eq!(account(&state, "alice-1003").await.id, id_of(1003));
    // A dotted name is read as it reads, and these two stay first come
    let rows = vec![member(1005, "a.b", &[]), member(1006, "a_b", &[])];
    members(&mut ann, run, rows).await;
    assert_eq!(account(&state, "a_b").await.id, id_of(1005));
    assert_eq!(account(&state, "a_b-1006").await.id, id_of(1006));
}
