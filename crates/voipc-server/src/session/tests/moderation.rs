use super::*;
use crate::state::PostStamp;

fn uid_of(state: &ServerState, account: [u8; 16]) -> UserId {
    let sid = *state.account_sessions.get(&account).unwrap();
    state.sessions.get(&sid).unwrap().user_id
}

#[test]
fn only_what_acts_on_someone_is_power_over_others() {
    let holds = |s: &[&str]| {
        crate::accounts::holds_power(&s.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    };
    for helper in [
        &["voipc:reports"][..],
        &["voipc:modlog"],
        &["voipc:mention_all"],
        &["voipc:mention_all", "voipc:modlog", "voipc:reports"],
        &[],
    ] {
        assert!(!holds(helper), "{helper:?}");
    }
    for power in [
        &["voipc:restrict"][..],
        &["voipc:hide"],
        &["voipc:kick"],
        &["voipc:*"],
        &["*"],
        &["voipc:reports", "voipc:restrict"],
    ] {
        assert!(holds(power), "{power:?}");
    }
}

#[tokio::test]
async fn a_reports_only_holder_can_be_kicked_by_a_moderator_and_a_restrict_holder_cannot() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "kickers", None, &["voipc:kick"]).await;
    for (name, scope) in [
        ("takers", "voipc:reports"),
        ("readers", "voipc:modlog"),
        ("limiters", "voipc:restrict"),
        ("hiders", "voipc:hide"),
    ] {
        group(&state, name, None, &[scope]).await;
    }
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    give(&state, ki.id, "kickers", true).await;
    let refusal = |m: &ServerMessage| matches!(m, ServerMessage::AdminError { .. });

    for (name, in_group, spared) in [
        ("ted", "takers", false),
        ("rob", "readers", false),
        ("lea", "limiters", true),
        ("hal", "hiders", true),
    ] {
        let (mut who, wi) = register(&state, name).await;
        totp_on(&mut who).await;
        give(&state, wi.id, in_group, true).await;
        let sid = *state.account_sessions.get(&wi.id).unwrap();
        kim.send(&ClientMessage::AdminKick {
            user_id: uid_of(&state, wi.id),
            reason: String::new(),
        })
        .await;
        if spared {
            let ServerMessage::AdminError { reason } = kim.expect("refused", refusal).await else {
                unreachable!()
            };
            assert!(reason.contains("only an admin"), "{name}: {reason}");
            assert!(state.sessions.contains_key(&sid), "{name} stays");
        } else {
            who.expect("Disconnected", |m| {
                matches!(m, ServerMessage::Disconnected { .. })
            })
            .await;
        }
    }
}

/// Sharing what you hold acts on nobody. Each step a moderator takes works on a holder as
/// on someone with nothing, and what they hold beside it still counts.
#[tokio::test]
async fn share_history_spares_nobody() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
    group(&state, "kickers", None, &["voipc:kick"]).await;
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    give(&state, ki.id, "kickers", true).await;
    // No codes: it applies at once
    let (mut sam, si) = holder_no_codes(&state, "sam").await;
    let sid = *state.account_sessions.get(&si.id).unwrap();
    assert!(!state.sessions.get(&sid).unwrap().is_moderator);
    assert!(!crate::accounts::holds_power(&[SHARE.to_string()]));
    crate::accounts::refresh_chat_mods(&state).await;
    assert!(
        !state
            .chat_mods
            .read()
            .await
            .iter()
            .any(|m| m.account == si.id),
        "not on the list of those who hold power"
    );

    // A kick
    kim.send(&ClientMessage::AdminKick {
        user_id: uid_of(&state, si.id),
        reason: String::new(),
    })
    .await;
    sam.expect("Disconnected", gone).await;

    // The control: a hide holder is spared
    let (_hal, hi) = holder(&state, "hal", "voipc:hide").await;
    kim.send(&ClientMessage::AdminKick {
        user_id: uid_of(&state, hi.id),
        reason: String::new(),
    })
    .await;
    let ServerMessage::AdminError { reason } = kim
        .expect("refused", |m| matches!(m, ServerMessage::AdminError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("only an admin"), "{reason}");

    // A ban by name, and their posts come off with a ban's removal
    let (mut molly, _, secret) = holder_with_codes(&state, "molly", "voipc:bans").await;
    let (_ann, ai) = holder_no_codes(&state, "ann").await;
    kept(&state, "c:aa", ai.id, 1000).await;
    molly
        .send(&ClientMessage::AdminBanAccount {
            name: "ann".into(),
            reason: String::new(),
            duration_secs: 0,
        })
        .await;
    let bans = molly.expect("the list", the_bans).await;
    assert!(
        matches!(&bans, ServerMessage::AdminBansPaged { bans, .. } if bans.iter().any(|b| b.label == "ann")),
        "{bans:?}"
    );
    assert_eq!(removed(&mut molly, "ann", 3600, &secret).await, 1);

    // An address ban ends them, and keeps them out from there
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut ivy, ii) = holder_no_codes(&state, "ivy").await;
    boss.send(&ClientMessage::AdminBan {
        user_id: uid_of(&state, ii.id),
        reason: "spam".into(),
        duration_secs: 0,
        account: false,
    })
    .await;
    ivy.expect("Disconnected", gone).await;
}

/// `without_share`: what someone holds beside sharing is what "holds no more" reads.
#[tokio::test]
async fn sharing_does_not_put_someone_out_of_a_moderators_reach() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    const SHARE: &str = voipc_protocol::types::SHARE_HISTORY;
    group(&state, "minders", None, &["voipc:restrict", "voipc:hide"]).await;
    group(&state, "hide-and-share", None, &["voipc:hide", SHARE]).await;
    group(&state, "kick-and-share", None, &["voipc:kick", SHARE]).await;
    let (mut mia, mi) = register(&state, "mia").await;
    totp_on(&mut mia).await;
    give(&state, mi.id, "minders", true).await;
    let restrict = |user_id| ClientMessage::AdminRestrict {
        user_id,
        voice: false,
        text: true,
        duration_secs: 60,
        reason: String::new(),
    };

    let (mut lea, li) = register(&state, "lea").await;
    totp_on(&mut lea).await;
    give(&state, li.id, "hide-and-share", true).await;
    mia.send(&restrict(uid_of(&state, li.id))).await;
    mia.expect(
        "the row",
        |m| matches!(m, ServerMessage::Restrictions { list } if list.iter().any(|r| r.text)),
    )
    .await;

    // The control: more than she holds, sharing or not
    let (mut rob, ri) = register(&state, "rob").await;
    totp_on(&mut rob).await;
    give(&state, ri.id, "kick-and-share", true).await;
    mia.send(&restrict(uid_of(&state, ri.id))).await;
    let ServerMessage::AdminError { reason } = mia
        .expect("refused", |m| matches!(m, ServerMessage::AdminError { .. }))
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("at least as much"), "{reason}");

    // Clearing a name goes by the same reading
    group(&state, "wardens", None, &["voipc:profiles"]).await;
    let (mut wes, wi) = register(&state, "wes").await;
    totp_on(&mut wes).await;
    give(&state, wi.id, "wardens", true).await;
    let (_ted, ti) = holder_no_codes(&state, "ted").await;
    let reset = |id| {
        admin_op(
            AdminOp::ProfileReset {
                id,
                name: true,
                picture: false,
            },
            None,
        )
    };
    let told = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::Account(AccountReply::ProfileDone | AccountReply::Error { .. })
        )
    };
    wes.send(&reset(ti.id)).await;
    let r = wes.expect("the answer", told).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::ProfileDone)),
        "{r:?}"
    );
    wes.send(&reset(ri.id)).await;
    let r = wes.expect("the answer", told).await;
    assert!(
        matches!(r, ServerMessage::Account(AccountReply::Error { .. })),
        "the control: {r:?}"
    );
}

/// Someone in a group holding only Share history, with no codes.
async fn holder_no_codes(state: &Arc<ServerState>, name: &str) -> (Client, AccountInfo) {
    let group_name = format!("g-{name}");
    group(
        state,
        &group_name,
        None,
        &[voipc_protocol::types::SHARE_HISTORY],
    )
    .await;
    let (c, info) = register(state, name).await;
    give(state, info.id, &group_name, true).await;
    (c, info)
}

/// l4f refuses a scope nobody registered, and with it the whole group save: a
/// privilege missing from `APP_SCOPES` could be ticked and never saved.
#[tokio::test]
async fn the_privileges_can_be_handed_out_in_the_group_editor() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let save = |scopes: &[&str]| AdminOp::GroupSave {
        create: true,
        group: GroupInfo {
            name: "crew".into(),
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
    ann.send(&admin_op(save(&["voipc:nonsense"]), Some(code)))
        .await;
    assert!(
        matches!(
            ann.expect("refused", admin_answer).await,
            ServerMessage::Account(AccountReply::Error { .. })
        ),
        "control: an unregistered scope is refused"
    );

    // The code holds for ten minutes
    let all = [
        "voipc:hide",
        "voipc:modlog",
        "voipc:reports",
        "voipc:restrict",
    ];
    ann.send(&admin_op(save(&all), None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::Groups { groups })) =
        ann.expect("Groups", admin_answer).await
    else {
        panic!("the group is made")
    };
    assert!(groups.iter().any(|g| g.name == "crew" && g.scopes == all));
}

// ── The moderation log ──

/// One page of the log, as `c` may read it.
async fn log_rows(c: &mut Client, before: i64) -> (Vec<ModRow>, bool, u32) {
    c.send(&admin_op(AdminOp::ModLog { before }, None)).await;
    match c.expect("the log", admin_answer).await {
        ServerMessage::Account(AccountReply::Admin(AdminReply::ModLog {
            rows,
            more,
            keep_days,
            before: asked,
        })) => {
            assert_eq!(asked, before);
            (rows, more, keep_days)
        }
        other => panic!("{other:?}"),
    }
}

async fn rows_written(state: &ServerState) -> i64 {
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog",
    )
    .await
    .unwrap()
}

/// Someone holding `scope` for real: their group, their codes, their session's
/// scopes as the relay reads them.
async fn holder(state: &Arc<ServerState>, name: &str, scope: &str) -> (Client, AccountInfo) {
    let group_name = format!("g-{name}");
    group(state, &group_name, None, &[scope]).await;
    let (mut c, info) = register(state, name).await;
    totp_on(&mut c).await;
    give(state, info.id, &group_name, true).await;
    (c, info)
}

fn the_bans(m: &ServerMessage) -> bool {
    matches!(
        m,
        ServerMessage::AdminError { .. } | ServerMessage::AdminBansPaged { .. }
    )
}

fn gone(m: &ServerMessage) -> bool {
    matches!(m, ServerMessage::Disconnected { .. })
}

fn code(secret: &[u8]) -> String {
    format!(
        "{:06}",
        l4f_accounts::totp::code_at(secret, l4f_accounts::util::now() / 30 + 1)
    )
}

async fn join(c: &mut Client, channel_id: ChannelId) {
    c.send(&ClientMessage::JoinChannel {
        channel_id,
        password: None,
    })
    .await;
    let joined = text_joined(channel_id);
    c.expect("in the channel", |m| {
        joined(m) || matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == channel_id)
    })
    .await;
}

/// `*` and a server-wide kick reach anyone. Past that nobody reaches into a channel they
/// cannot see, or the answer says it is there and who is in it.
#[tokio::test]
async fn a_kick_past_a_gate_answers_as_for_no_channel() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut olga, _) = register(&state, "olga").await;
    let (mut pat, pi) = register(&state, "pat").await;
    let (mut kim, _) = register(&state, "kim").await;
    let (_sam, si) = register(&state, "sam").await;
    let (mut molly, mi) = holder(&state, "molly", "voipc:kick").await;
    let room = create(&mut olga, "room", false).await;
    give(&state, pi.id, "crew", true).await;
    join(&mut pat, room).await;
    state.channels.write().await.get_mut(&room).unwrap().gate = ChannelGate {
        groups: vec!["crew".into()],
        speakers: vec![],
    };
    let pat_uid = uid_of(&state, pi.id);
    let sam_uid = uid_of(&state, si.id);
    let written = rows_written(&state).await;
    let answer = async |c: &mut Client, channel_id: ChannelId, user_id: UserId| {
        c.send(&ClientMessage::KickUser {
            channel_id,
            user_id,
        })
        .await;
        let ServerMessage::ChannelError { reason } = c
            .expect("refused", |m| {
                matches!(m, ServerMessage::ChannelError { .. })
            })
            .await
        else {
            unreachable!()
        };
        reason
    };
    // Someone with no say, a holder of the privilege, and the creator who lost the group
    for (who, c) in [
        ("kim", &mut kim),
        ("molly", &mut molly),
        ("olga", &mut olga),
    ] {
        for channel_id in [room, 99_999] {
            for target in [pat_uid, sam_uid] {
                let reason = answer(c, channel_id, target).await;
                assert_eq!(
                    reason, "channel does not exist",
                    "{who} {channel_id} {target}"
                );
            }
        }
    }
    assert!(state.channels.read().await[&room]
        .members
        .contains(&pat_uid));
    assert_eq!(rows_written(&state).await, written, "nothing happened");

    // The control: in the group, the same kick lands, and is written down
    give(&state, mi.id, "crew", true).await;
    molly
        .send(&ClientMessage::KickUser {
            channel_id: room,
            user_id: pat_uid,
        })
        .await;
    pat.expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await;
    assert_eq!(rows_written(&state).await, written + 1);
}

#[tokio::test]
async fn moderation_actions_write_one_row_each() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (mut molly, _) = holder(&state, "molly", "voipc:kick").await;
    let (mut ivy, ii) = register(&state, "ivy").await;

    // A kick
    let (mut kim, ki) = register(&state, "kim").await;
    boss.send(&ClientMessage::AdminKick {
        user_id: uid_of(&state, ki.id),
        reason: "spam".into(),
    })
    .await;
    kim.expect("Disconnected", gone).await;
    assert_eq!(rows_written(&state).await, 1);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    let r = &rows[0];
    assert_eq!(
        (
            r.action.as_str(),
            r.actor.as_str(),
            r.target.as_str(),
            r.reason.as_str()
        ),
        ("kick", "boss", "kim", "spam")
    );
    assert!(!r.advisory && r.channel.is_none());
    assert_eq!(
        crate::accounts::raw(
            &relay,
            &format!(
                "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog WHERE action = 'kick' AND target = x'{}' AND actor IS NOT NULL",
                hex::encode(ki.id)
            ),
        )
        .await
        .unwrap(),
        1,
        "the account is in the row, the actor's too"
    );

    // A ban of address and account is two bans and one row
    let (mut lea, li) = register(&state, "lea").await;
    boss.send(&ClientMessage::AdminBan {
        user_id: uid_of(&state, li.id),
        reason: "abuse".into(),
        duration_secs: 3600,
        account: true,
    })
    .await;
    lea.expect("Disconnected", gone).await;
    let ServerMessage::AdminBansPaged { bans, .. } = boss.expect("the list", the_bans).await else {
        panic!("refused")
    };
    assert_eq!(bans.len(), 2, "control: both were banned");
    assert_eq!(rows_written(&state).await, 2);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].target.as_str(),
            rows[0].reason.as_str(),
            rows[0].detail.as_str()
        ),
        ("ban", "lea", "abuse", "address and account, 1 hour")
    );

    // Lifted as they were made, by the account's button (GAP-6: with that one gone the
    // address went on keeping lea out, and nothing said so). One row, naming what the list
    // named. Everyone without a privilege went with the address, ivy too.
    ivy.expect("Disconnected", gone).await;
    boss.send(&ClientMessage::AdminUnban { id: bans[0].id })
        .await;
    let ServerMessage::AdminBansPaged { bans, .. } = boss.expect("the list", the_bans).await else {
        panic!("refused")
    };
    assert!(bans.is_empty(), "lea is still kept out: {bans:?}");
    assert_eq!(rows_written(&state).await, 3);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (rows[0].action.as_str(), rows[0].target.as_str()),
        ("unban", "lea")
    );
    assert_eq!(rows[0].detail, "address and account");

    // An unban of nothing is no row
    boss.send(&ClientMessage::AdminUnban { id: 9_999 }).await;
    boss.expect("the list", the_bans).await;
    assert_eq!(rows_written(&state).await, 3);

    // A ban by name, online or not
    boss.send(&ClientMessage::AdminBanAccount {
        name: "Ivy".into(),
        reason: "later".into(),
        duration_secs: 0,
    })
    .await;
    boss.expect("the list", the_bans).await;
    assert_eq!(rows_written(&state).await, 4);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].target.as_str(),
            rows[0].detail.as_str()
        ),
        ("ban", "ivy", "account, permanent")
    );

    // A moderator's kick from a channel, named by the channel it was in
    let (mut olga, _) = register(&state, "olga").await;
    let (mut pat, pi) = register(&state, "pat").await;
    let room = create(&mut olga, "room", false).await;
    join(&mut pat, room).await;
    let pat_uid = uid_of(&state, pi.id);
    molly
        .send(&ClientMessage::KickUser {
            channel_id: room,
            user_id: pat_uid,
        })
        .await;
    pat.expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await;
    assert_eq!(rows_written(&state).await, 5);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].actor.as_str(),
            rows[0].target.as_str(),
            rows[0].channel.as_deref()
        ),
        ("channel_kick", "molly", "pat", Some("room"))
    );

    // Negative controls: a creator's kick is no privilege, and a kick that
    // did not happen is nothing to write down
    join(&mut pat, room).await;
    olga.send(&ClientMessage::KickUser {
        channel_id: room,
        user_id: pat_uid,
    })
    .await;
    pat.expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await;
    assert_eq!(rows_written(&state).await, 5, "a creator's kick");
    let hers = create(&mut molly, "hers", false).await;
    join(&mut pat, hers).await;
    molly
        .send(&ClientMessage::KickUser {
            channel_id: hers,
            user_id: pat_uid,
        })
        .await;
    pat.expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await;
    assert_eq!(
        rows_written(&state).await,
        5,
        "a creator who holds the privilege"
    );
    molly
        .send(&ClientMessage::KickUser {
            channel_id: room,
            user_id: pat_uid,
        })
        .await;
    molly
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    assert_eq!(rows_written(&state).await, 5, "they had left");
    molly
        .send(&ClientMessage::AdminKick {
            user_id: pat_uid,
            reason: String::new(),
        })
        .await;
    pat.expect("Disconnected", gone).await;
    assert_eq!(rows_written(&state).await, 6, "a server-wide kick is a row");

    // A profile reset, beside the account's own history
    boss.send(&admin_op(
        AdminOp::ProfileReset {
            id: ii.id,
            name: true,
            picture: false,
        },
        None,
    ))
    .await;
    boss.expect("done", |m| {
        matches!(m, ServerMessage::Account(AccountReply::ProfileDone))
    })
    .await;
    assert_eq!(rows_written(&state).await, 7);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].target.as_str(),
            rows[0].detail.as_str()
        ),
        ("profile_reset", "ivy", "name")
    );

    // A channel deleted, with what was kept in it. No fresh code, no row.
    let save = AdminOp::ChannelSave {
        id: None,
        name: "news".into(),
        description: String::new(),
        text: true,
        auto_join: false,
        category: None,
        gate: None,
    };
    boss.send(&admin_op(save, None)).await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::ChannelDone {
        channel_id: Some(news),
    })) = boss.expect("made", admin_answer).await
    else {
        panic!("made")
    };
    boss.send(&admin_op(AdminOp::ChannelDelete { id: news }, None))
        .await;
    assert!(matches!(
        boss.expect("asks", admin_answer).await,
        ServerMessage::Account(AccountReply::Admin(AdminReply::StepUp))
    ));
    assert_eq!(rows_written(&state).await, 7, "not done yet");
    boss.send(&admin_op(
        AdminOp::ChannelDelete { id: news },
        Some(code(&secret)),
    ))
    .await;
    boss.expect("done", admin_answer).await;
    assert_eq!(rows_written(&state).await, 8);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (rows[0].action.as_str(), rows[0].channel.as_deref()),
        ("channel_delete", Some("news"))
    );
}

/// No row, no step: nothing a moderator does goes unwritten because the log
/// could not be written.
#[tokio::test]
async fn no_row_no_step() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (mut kim, ki) = register(&state, "kim").await;
    let (_ivy, ii) = register(&state, "ivy").await;
    let (mut pat, pi) = register(&state, "pat").await;
    let room = create(&mut kim, "room", false).await;
    join(&mut pat, room).await;
    relay
        .profile_name_put(AccountId(ii.id), Some("Ivy Vine"))
        .await
        .unwrap();
    boss.send(&admin_op(
        AdminOp::ChannelSave {
            id: None,
            name: "news".into(),
            description: String::new(),
            text: true,
            auto_join: false,
            category: None,
            gate: None,
        },
        None,
    ))
    .await;
    let ServerMessage::Account(AccountReply::Admin(AdminReply::ChannelDone {
        channel_id: Some(news),
    })) = boss.expect("made", admin_answer).await
    else {
        panic!("made")
    };
    crate::accounts::raw(&relay, "DROP TABLE voipc_modlog")
        .await
        .unwrap();
    let (kim_uid, pat_uid) = (uid_of(&state, ki.id), uid_of(&state, pi.id));
    let refused = |m: &ServerMessage| matches!(m, ServerMessage::AdminError { .. });

    boss.send(&ClientMessage::AdminKick {
        user_id: kim_uid,
        reason: String::new(),
    })
    .await;
    boss.expect("refused", refused).await;
    boss.send(&ClientMessage::AdminBan {
        user_id: kim_uid,
        reason: String::new(),
        duration_secs: 0,
        account: true,
    })
    .await;
    boss.expect("refused", refused).await;
    boss.send(&ClientMessage::AdminBanAccount {
        name: "ivy".into(),
        reason: String::new(),
        duration_secs: 0,
    })
    .await;
    boss.expect("refused", refused).await;
    assert!(state.sessions.contains_key(&kim_uid), "kim stays");
    assert!(crate::bans::list(&state).is_empty(), "nobody is banned");

    boss.send(&admin_op(
        AdminOp::ProfileReset {
            id: ii.id,
            name: true,
            picture: false,
        },
        None,
    ))
    .await;
    assert!(matches!(
        boss.expect("refused", admin_answer).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    assert_eq!(
        crate::accounts::raw(
            &relay,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_profiles WHERE display_name IS NOT NULL",
        )
        .await
        .unwrap(),
        1,
        "the name stays"
    );

    boss.send(&ClientMessage::KickUser {
        channel_id: room,
        user_id: pat_uid,
    })
    .await;
    let ServerMessage::ChannelError { reason } = boss
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("could not be kept"), "{reason}");
    assert!(state.channels.read().await[&room]
        .members
        .contains(&pat_uid));

    boss.send(&admin_op(
        AdminOp::ChannelDelete { id: news },
        Some(code(&secret)),
    ))
    .await;
    assert!(matches!(
        boss.expect("refused", admin_answer).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    assert!(state.channels.read().await.contains_key(&news));

    // Control: what takes no privilege writes no row, and goes through
    kim.send(&ClientMessage::KickUser {
        channel_id: room,
        user_id: pat_uid,
    })
    .await;
    pat.expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await;
}

/// The ban list's holder: a ban the spared check stops is nothing to write down.
#[tokio::test]
async fn a_ban_by_name_writes_a_row_only_when_it_happens() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut molly, _) = holder(&state, "molly", "voipc:bans").await;
    let (_ivy, _) = register(&state, "ivy").await;
    let ban = |name: &str| ClientMessage::AdminBanAccount {
        name: name.into(),
        reason: String::new(),
        duration_secs: 3600,
    };
    molly.send(&ban("boss")).await;
    assert!(matches!(
        molly.expect("refused", the_bans).await,
        ServerMessage::AdminError { .. }
    ));
    assert_eq!(rows_written(&state).await, 0);
    molly.send(&ban("ivy")).await;
    assert!(matches!(
        molly.expect("the list", the_bans).await,
        ServerMessage::AdminBansPaged { .. }
    ));
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].actor.as_str(),
            rows[0].target.as_str(),
            rows[0].detail.as_str()
        ),
        ("ban", "molly", "ivy", "account, 1 hour")
    );
}

/// `voipc-server ban`, against the database a relay would run on.
#[tokio::test]
async fn a_shell_ban_and_unban_write_a_row_as_the_server_shell() {
    let dir = std::env::temp_dir().join(format!(
        "voipc-shell-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    config.accounts.database = format!("sqlite://{}/relay.db", dir.display());
    config.accounts.key_file = dir.join("key").display().to_string();
    let relay = Arc::new(
        crate::accounts::Relay::open(&config.accounts)
            .await
            .unwrap(),
    );
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    );
    state.accounts = Some(relay.clone());
    let state = Arc::new(state);
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (_ivy, _) = register(&state, "ivy").await;

    crate::cli::run_ban(
        &config,
        crate::cli::BanCommand::Add {
            account: Some("ivy".into()),
            ip: None,
            reason: "from afar".into(),
            days: 7,
        },
    )
    .await
    .unwrap();
    crate::cli::run_ban(
        &config,
        crate::cli::BanCommand::Add {
            account: None,
            ip: Some("203.0.113.9".parse().unwrap()),
            reason: String::new(),
            days: 0,
        },
    )
    .await
    .unwrap();
    crate::bans::load(&state).await.unwrap();
    let ids: Vec<u64> = crate::bans::list(&state).iter().map(|b| b.id).collect();
    assert_eq!(ids.len(), 2, "control: both are banned");
    crate::cli::run_ban(&config, crate::cli::BanCommand::Remove { id: ids[0] })
        .await
        .unwrap();
    crate::cli::run_ban(&config, crate::cli::BanCommand::Remove { id: 9_999 })
        .await
        .unwrap_err();

    let (rows, ..) = log_rows(&mut ann, 0).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|r| r.actor == "server shell"), "{rows:?}");
    assert_eq!(
        (rows[0].action.as_str(), rows[0].target.as_str()),
        ("unban", "ivy")
    );
    assert_eq!(rows[0].detail, "account");
    assert_eq!(
        (rows[1].action.as_str(), rows[1].detail.as_str()),
        ("ban", "address, permanent")
    );
    assert!(
        !rows[1].target.contains("203.0.113"),
        "the log never holds an address: {:?}",
        rows[1]
    );
    assert_eq!(
        (
            rows[2].action.as_str(),
            rows[2].target.as_str(),
            rows[2].reason.as_str(),
            rows[2].detail.as_str()
        ),
        ("ban", "ivy", "from afar", "account, 7 days")
    );
    drop(ann);
    drop(state);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_modlog_is_read_by_its_privilege_only() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut reader, _) = holder(&state, "rob", "voipc:modlog").await;
    let (rows, more, keep_days) = log_rows(&mut reader, 0).await;
    assert!(rows.is_empty() && !more);
    assert_eq!(keep_days, 180);

    let (mut boss, _, _) = admin_account(&state, "boss").await;
    log_rows(&mut boss, 0).await;

    for (name, scope) in [
        ("kim", "voipc:kick"),
        ("ben", "voipc:ban"),
        ("bea", "voipc:bans"),
        ("ula", "users:read"),
        ("hal", "voipc:hide"),
    ] {
        let (mut c, _) = holder(&state, name, scope).await;
        c.send(&admin_op(AdminOp::ModLog { before: 0 }, None)).await;
        let ServerMessage::Account(AccountReply::Error { reason, .. }) =
            c.expect("refused", admin_answer).await
        else {
            panic!("{scope} reads the log")
        };
        assert!(reason.contains("moderation log"), "{reason}");
    }
}

#[tokio::test]
async fn the_modlog_sweep_takes_only_what_is_past_retention() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    for target_name in ["old", "young"] {
        relay
            .modlog_put(&crate::accounts::db::modlog::Entry {
                action: "ban",
                actor_name: "ann",
                target_name,
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let now = l4f_accounts::util::now();
    let days = 180 * 86_400;
    for (name, at) in [("old", now - days - 60), ("young", now - days + 60)] {
        crate::accounts::raw(
            &relay,
            &format!("UPDATE voipc_modlog SET at = {at} WHERE target_name = '{name}' RETURNING 1"),
        )
        .await
        .unwrap();
    }
    assert_eq!(crate::accounts::db::modlog::sweep(&relay).await.unwrap(), 1);
    assert_eq!(crate::accounts::db::modlog::sweep(&relay).await.unwrap(), 0);
    assert_eq!(
        crate::accounts::raw(
            &relay,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog WHERE target_name = 'young'",
        )
        .await
        .unwrap(),
        1
    );
    assert_eq!(rows_written(&state).await, 1);
}

#[tokio::test]
async fn modlog_rows_outlive_the_accounts_they_name() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut molly, mi) = holder(&state, "molly", "voipc:bans").await;
    let (ivy, ii) = register(&state, "ivy").await;
    drop(ivy);
    molly
        .send(&ClientMessage::AdminBanAccount {
            name: "ivy".into(),
            reason: String::new(),
            duration_secs: 0,
        })
        .await;
    molly.expect("the list", the_bans).await;
    drop(molly);
    for id in [mi.id, ii.id] {
        crate::accounts::raw(
            &relay,
            &format!("DELETE FROM acct_users WHERE id = x'{}'", hex::encode(id)),
        )
        .await
        .unwrap();
        assert!(
            relay
                .store()
                .user_by_id(AccountId(id))
                .await
                .unwrap()
                .is_none(),
            "control: the account is gone"
        );
    }
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (rows[0].actor.as_str(), rows[0].target.as_str()),
        ("molly", "ivy")
    );
}

#[tokio::test]
async fn modlog_pages_fit_a_frame_and_lose_nothing() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (_boss, bi, _) = admin_account(&state, "boss").await;
    let sid = *state.account_sessions.get(&bi.id).unwrap();
    let wide = "\u{1F600}".repeat(300);
    for _ in 0..500 {
        relay
            .modlog_put(&crate::accounts::db::modlog::Entry {
                action: "channel_kick",
                actor_name: &wide,
                target_name: &wide,
                channel_key: "c:nothing",
                channel_name: &wide,
                reason: &wide,
                detail: &wide,
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let encoded = |r: &AccountReply| {
        voipc_protocol::codec::encode_server_msg(&ServerMessage::Account(r.clone()))
    };
    let star = vec!["*".to_string()];
    let mut seen = Vec::new();
    let mut before = 0;
    let mut pages = 0;
    let mut sample = None;
    loop {
        let reply = crate::accounts::modlog::page(&state, &relay, sid, &star, before).await;
        let frame = encoded(&reply).expect("every page fits a frame");
        assert!(frame.len() < 64 * 1024, "{}", frame.len());
        let AccountReply::Admin(AdminReply::ModLog { rows, more, .. }) = reply else {
            panic!("{reply:?}")
        };
        assert!(!rows.is_empty());
        sample.get_or_insert_with(|| rows[0].clone());
        seen.extend(rows.iter().map(|r| r.id));
        before = rows.last().unwrap().id;
        pages += 1;
        if !more {
            break;
        }
    }
    assert!(pages > 1, "control: one page could not hold them");
    assert_eq!(seen.len(), 500, "nothing is lost");
    assert!(seen.windows(2).all(|w| w[0] > w[1]), "ids descend");

    // Negative control: a page of the row limit alone would not fit, and
    // `send_msg` drops what does not, with only a warning
    let too_many = AccountReply::Admin(AdminReply::ModLog {
        before: 0,
        rows: vec![sample.unwrap(); 200],
        more: true,
        keep_days: 180,
    });
    assert!(encoded(&too_many).is_err());
}

/// Someone behind a pseudonym, whoever acts: the row is read by people who are
/// no admins, and the database holds nothing that ties the two together.
#[tokio::test]
async fn a_masked_person_stays_masked_in_the_log() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut molly, _) = holder(&state, "molly", "voipc:kick").await;
    let (mut olga, _) = register(&state, "olga").await;
    olga.send(&ClientMessage::CreateChannel {
        name: "masks".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: true,
        text: false,
    })
    .await;
    let ServerMessage::ChannelCreated { channel } = olga
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let masks = channel.channel_id;
    let masked_rows = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog WHERE target IS NOT NULL OR target_name NOT LIKE 'Guest-%'";

    // A moderator's kick from the server
    let (mut tara, ti) = register(&state, "tara").await;
    join(&mut tara, masks).await;
    molly
        .send(&ClientMessage::AdminKick {
            user_id: uid_of(&state, ti.id),
            reason: String::new(),
        })
        .await;
    tara.expect("Disconnected", gone).await;
    // A moderator's kick from that channel
    let (mut tom, oi) = register(&state, "tom").await;
    join(&mut tom, masks).await;
    molly
        .send(&ClientMessage::KickUser {
            channel_id: masks,
            user_id: uid_of(&state, oi.id),
        })
        .await;
    tom.expect("Kicked", |m| matches!(m, ServerMessage::Kicked { .. }))
        .await;
    // An admin's ban, who can see the real name
    join(&mut tom, masks).await;
    boss.send(&ClientMessage::AdminBan {
        user_id: uid_of(&state, oi.id),
        reason: String::new(),
        duration_secs: 60,
        account: true,
    })
    .await;
    tom.expect("Disconnected", gone).await;
    boss.expect("the list", the_bans).await;

    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    for r in &rows {
        assert!(r.target.starts_with("Guest-"), "{r:?}");
    }
    assert_eq!(
        crate::accounts::raw(&relay, masked_rows).await.unwrap(),
        0,
        "the pseudonym, and no account"
    );

    // Lifting that ban, also after a restart: the list goes on showing an admin's
    // ban under the real name, and the log goes on using the pseudonym
    let bans = crate::bans::list(&state);
    assert!(bans.iter().all(|b| b.label == "tom"), "{bans:?}");
    crate::bans::load(&state).await.unwrap();
    boss.send(&ClientMessage::AdminUnban { id: bans[0].id })
        .await;
    boss.expect("the list", the_bans).await;
    assert!(crate::bans::list(&state).is_empty(), "both halves");
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(rows[0].action.as_str(), "unban");
    assert_eq!(
        crate::accounts::raw(&relay, masked_rows).await.unwrap(),
        0,
        "{rows:?}"
    );

    // Negative control: outside the anonymous channel, name and account
    let (mut uma, ui) = register(&state, "uma").await;
    molly
        .send(&ClientMessage::AdminKick {
            user_id: uid_of(&state, ui.id),
            reason: String::new(),
        })
        .await;
    uma.expect("Disconnected", gone).await;
    assert_eq!(crate::accounts::raw(&relay, masked_rows).await.unwrap(), 1);
}

#[tokio::test]
async fn a_gated_channel_stays_hidden_in_the_log() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut owner, _) = register(&state, "olga").await;
    group(&state, "crew", None, &[]).await;
    let (mut outside, _) = holder(&state, "ola", "voipc:modlog").await;
    let (mut inside, ii) = holder(&state, "ian", "voipc:modlog").await;
    give(&state, ii.id, "crew", true).await;

    let (mut second, _) = register(&state, "otto").await;
    let (mut third, _) = register(&state, "oona").await;
    let open_room = create(&mut owner, "open", false).await;
    let gated = create(&mut second, "gated", false).await;
    let hides = create(&mut third, "hides", false).await;
    {
        let mut channels = state.channels.write().await;
        for (id, key) in [
            (open_room, "c:open"),
            (gated, "c:gated"),
            (hides, "c:hides"),
        ] {
            channels.get_mut(&id).unwrap().gate_key = key.into();
        }
        channels.get_mut(&gated).unwrap().gate.groups = vec!["crew".into()];
        channels.get_mut(&hides).unwrap().info.hide_members = true;
    }
    for (name, key) in [
        ("open", "c:open"),
        ("gated", "c:gated"),
        ("hides", "c:hides"),
        ("deleted", "c:deleted"),
        ("ephemeral", ""),
    ] {
        relay
            .modlog_put(&crate::accounts::db::modlog::Entry {
                action: "channel_kick",
                actor_name: "ann",
                target_name: name,
                channel_key: key,
                channel_name: name,
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let shown = |rows: &[ModRow]| -> Vec<String> {
        rows.iter()
            .rev()
            .map(|r| r.channel.clone().unwrap_or_else(|| "-".into()))
            .collect()
    };
    let (rows, ..) = log_rows(&mut outside, 0).await;
    assert_eq!(shown(&rows), ["open", "-", "-", "-", "-"]);
    let (rows, ..) = log_rows(&mut inside, 0).await;
    assert_eq!(shown(&rows), ["open", "gated", "-", "-", "-"]);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        shown(&rows),
        ["open", "gated", "hides", "deleted", "ephemeral"]
    );
    // The row itself is there for all of them
    assert!(rows.iter().all(|r| r.action == "channel_kick"));
}

#[tokio::test]
async fn a_note_is_marked_advisory_names_its_sender_and_is_capped() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut hal, _) = holder(&state, "hal", "voipc:hide").await;
    let (mut owner, _) = register(&state, "olga").await;
    let room = create(&mut owner, "room", false).await;
    let note = |channel_id, on| {
        admin_op(
            AdminOp::ModNote {
                channel_id,
                target: "ü".repeat(100),
                message: "m".repeat(100),
                on,
            },
            None,
        )
    };
    let (mut kim, _) = holder(&state, "kim", "voipc:kick").await;
    kim.send(&note(room, true)).await;
    assert!(matches!(
        kim.expect("refused", admin_answer).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    assert_eq!(rows_written(&state).await, 0, "not without voipc:hide");

    // The relay's word for the actor, whatever the note says
    hal.send(&note(room, true)).await;
    assert!(matches!(
        hal.expect("kept", admin_answer).await,
        ServerMessage::Account(AccountReply::Admin(AdminReply::ChannelDone {
            channel_id: None
        }))
    ));
    hal.send(&note(room, false)).await;
    hal.expect("kept", admin_answer).await;
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (rows[0].action.as_str(), rows[1].action.as_str()),
        ("unhide", "hide")
    );
    let r = &rows[1];
    assert!(r.advisory);
    assert_eq!(r.actor, "hal");
    assert_eq!(r.channel.as_deref(), Some("room"));
    assert_eq!(r.target.chars().count(), 64, "clipped");
    assert_eq!(r.detail.len(), 64, "clipped");

    // A real step is not advisory
    let ban_row = crate::accounts::db::modlog::Entry {
        action: "ban",
        actor_name: "boss",
        target_name: "evidence",
        ..Default::default()
    };
    relay.modlog_put(&ban_row).await.unwrap();
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert!(!rows[0].advisory);

    // No channel it may not see, and no anonymous one
    hal.send(&note(9_999, true)).await;
    assert!(matches!(
        hal.expect("refused", admin_answer).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    let (mut second, _) = register(&state, "otto").await;
    let gated = create(&mut second, "gated", false).await;
    state
        .channels
        .write()
        .await
        .get_mut(&gated)
        .unwrap()
        .gate
        .groups = vec!["crew".into()];
    hal.send(&note(gated, true)).await;
    assert!(matches!(
        hal.expect("refused", admin_answer).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    state
        .channels
        .write()
        .await
        .get_mut(&room)
        .unwrap()
        .info
        .anonymous = true;
    hal.send(&note(room, true)).await;
    assert!(matches!(
        hal.expect("refused", admin_answer).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    state
        .channels
        .write()
        .await
        .get_mut(&room)
        .unwrap()
        .info
        .anonymous = false;
    assert_eq!(rows_written(&state).await, 3, "two notes, and the ban");

    // 120 an hour, each actor's own. `account_rate` alone would let far more through
    let sid = *state
        .sessions
        .iter()
        .find(|s| s.username == "hal")
        .unwrap()
        .key();
    for i in 2..120 {
        let r =
            crate::accounts::modlog::note(&state, &relay, sid, room, "ivy", &i.to_string(), true)
                .await;
        assert!(
            matches!(r, AccountReply::Admin(_)),
            "note {i} is under the cap: {r:?}"
        );
    }
    hal.send(&note(room, true)).await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        hal.expect("refused", admin_answer).await
    else {
        panic!("the 121st note")
    };
    assert!(reason.contains("Too many"), "{reason}");
    assert_eq!(rows_written(&state).await, 121);

    // Negative control: the flood pushed nothing out
    assert_eq!(
        crate::accounts::raw(
            &relay,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog WHERE target_name = 'evidence'",
        )
        .await
        .unwrap(),
        1
    );
    crate::accounts::db::modlog::sweep(&relay).await.unwrap();
    assert_eq!(rows_written(&state).await, 121);

    // And it is one actor's cap: another's note still goes
    let (mut hub, _) = holder(&state, "hub", "voipc:hide").await;
    hub.send(&note(room, true)).await;
    assert!(matches!(
        hub.expect("kept", admin_answer).await,
        ServerMessage::Account(AccountReply::Admin(_))
    ));
}

/// All `c` was sent by now: what a ping comes back behind.
async fn sent_by_now(c: &mut Client) -> Vec<ServerMessage> {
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

/// Each `ChatMods` among them.
fn mod_lists(seen: &[ServerMessage]) -> Vec<Vec<ChatMod>> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::ChatMods { mods } => Some(mods.clone()),
            _ => None,
        })
        .collect()
}

fn chat_mod(account: [u8; 16], hide: bool, admin: bool) -> ChatMod {
    ChatMod {
        account,
        hide,
        admin,
    }
}

#[tokio::test]
async fn every_newcomer_hears_who_holds_privileges_and_a_change_is_told_once() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    // Calling on everybody, taking reports and reading the log act on nobody
    group(
        &state,
        "helpers",
        None,
        &["voipc:mention_all", "voipc:reports", "voipc:modlog"],
    )
    .await;
    let (mut cal, ci) = register(&state, "cal").await;
    totp_on(&mut cal).await;
    give(&state, ci.id, "helpers", true).await;
    assert!(state.chat_mods.read().await.is_empty());

    let (_boss, bi, _) = admin_account(&state, "boss").await;
    let (_hal, hi) = holder(&state, "hal", "voipc:hide").await;
    let (_kim, ki) = holder(&state, "kim", "voipc:kick").await;
    let mut want = vec![
        chat_mod(bi.id, true, true),
        chat_mod(hi.id, true, false),
        chat_mod(ki.id, false, false),
    ];
    want.sort_by_key(|m| m.account);
    // Each grant tells everybody from a pass of its own: the last one lands first, so the
    // list this guest is given at connect is the whole one. A loaded run (the whole suite)
    // connected while it was still going, and its broadcast came after the Pong below.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while *state.chat_mods.read().await != want {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the holders' list settles");

    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut guest = connect(&state, "late#1234", lo).await;
    // Once at connect, and maybe again if a holder's last change was still going
    // out as they arrived: a client simply takes the list again.
    let lists = mod_lists(&sent_by_now(&mut guest).await);
    assert_eq!(lists.last(), Some(&want), "a guest hears too");

    // A pass finding nothing new tells nobody
    crate::accounts::revalidate(&state).await;
    assert!(mod_lists(&sent_by_now(&mut guest).await).is_empty());

    // Control: a change does, the whole list, once
    give(&state, ki.id, "g-kim", false).await;
    want.retain(|m| m.account != ki.id);
    assert_eq!(mod_lists(&sent_by_now(&mut guest).await), [want]);
}

#[tokio::test]
async fn the_list_reads_every_page_of_a_group_and_only_what_applies() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &["voipc:kick"]).await;
    // More than one page of them, one with two groups, one still without codes
    let mut want = Vec::new();
    let mut here = Vec::new();
    for name in ["ana", "ben", "cid", "dee", "eli"] {
        let (mut c, info) = register(&state, name).await;
        totp_on(&mut c).await;
        give(&state, info.id, "crew", true).await;
        want.push(chat_mod(info.id, false, false));
        here.push(c);
    }
    group(&state, "second", None, &["voipc:ban"]).await;
    let ana = want[0].account;
    give(&state, ana, "second", true).await;
    let (_nobody, ni) = register(&state, "nia").await;
    give(&state, ni.id, "crew", true).await;
    want.sort_by_key(|m| m.account);
    // Read afresh: her group changed nothing that would have asked for it
    crate::accounts::refresh_chat_mods(&state).await;
    assert_eq!(*state.chat_mods.read().await, want);
}

/// A group edit's pass reads who holds what once, not once per holder it changed: each
/// read goes through every holder (W2-2).
#[tokio::test]
async fn a_pass_over_many_changed_holders_reads_the_list_once() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &["voipc:kick"]).await;
    let mut here = Vec::new();
    for name in ["ana", "ben", "cid", "dee"] {
        let (mut c, info) = register(&state, name).await;
        totp_on(&mut c).await;
        give(&state, info.id, "crew", true).await;
        here.push(c);
    }
    assert!(state.chat_mods.read().await.iter().all(|m| !m.hide));
    let relay = state.accounts.clone().unwrap();
    let crew = relay.store().role_by_name("crew").await.unwrap().unwrap();
    crate::accounts::raw(
        &relay,
        &format!(
            "INSERT INTO acct_role_scopes (role_id, scope) VALUES (X'{}', 'voipc:hide')",
            hex::encode(crew.id.0)
        ),
    )
    .await
    .unwrap();
    let reads = || {
        state
            .chat_mods_reads
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    let before = reads();
    crate::accounts::revalidate(&state).await;
    assert_eq!(reads() - before, 1, "one read for the four");
    let mods = state.chat_mods.read().await.clone();
    assert_eq!(mods.len(), 4);
    assert!(mods.iter().all(|m| m.hide), "{mods:?}");
}

#[tokio::test]
async fn an_account_that_is_away_is_listed_as_any_other() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "hiders", None, &["voipc:hide"]).await;
    let (mut ann, ai, secret) = admin_account(&state, "ann").await;
    let (mut off, oi) = register(&state, "off").await;
    totp_on(&mut off).await;
    drop(off);
    for _ in 0..200 {
        if !state.account_sessions.contains_key(&oi.id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!state.account_sessions.contains_key(&oi.id), "they left");
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut guest = connect(&state, "late#1234", lo).await;
    sent_by_now(&mut guest).await;

    // No session of theirs changes: the step itself has to say so
    ann.send(&admin_op(
        AdminOp::Grant {
            id: oi.id,
            group: "hiders".into(),
        },
        Some(code(&secret)),
    ))
    .await;
    ann.expect("User", admin_answer).await;
    let mut both = vec![chat_mod(ai.id, true, true), chat_mod(oi.id, true, false)];
    both.sort_by_key(|m| m.account);
    assert_eq!(mod_lists(&sent_by_now(&mut guest).await), [both.clone()]);

    // And they stay on it, however long they are away
    crate::accounts::revalidate(&state).await;
    assert_eq!(*state.chat_mods.read().await, both);

    ann.send(&admin_op(
        AdminOp::Revoke {
            id: oi.id,
            group: "hiders".into(),
        },
        None,
    ))
    .await;
    ann.expect("User", admin_answer).await;
    assert_eq!(
        mod_lists(&sent_by_now(&mut guest).await),
        [vec![chat_mod(ai.id, true, true)]]
    );

    // The shell is another process: its grant is seen on the next pass
    let relay = state.accounts.clone().unwrap();
    let ctx = relay.ctx(lo, "test");
    relay
        .accounts
        .grant_role_as_host(&ctx, AccountId(oi.id), "hiders")
        .await
        .unwrap();
    assert!(mod_lists(&sent_by_now(&mut guest).await).is_empty());
    crate::accounts::revalidate(&state).await;
    assert_eq!(mod_lists(&sent_by_now(&mut guest).await), [both]);
}

#[tokio::test]
async fn a_relay_without_accounts_lists_nobody() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut guest = connect(&state, "late#1234", lo).await;
    crate::accounts::refresh_chat_mods(&state).await;
    assert!(mod_lists(&sent_by_now(&mut guest).await).is_empty());
}

#[test]
fn the_longest_list_of_holders_fits_one_frame() {
    let mods = vec![chat_mod([7; 16], true, true); crate::accounts::CHAT_MODS_MAX];
    let frame = encode_server_msg(&ServerMessage::ChatMods { mods }).unwrap();
    assert!(frame.len() < 60 * 1024, "{}", frame.len());
}

/// A hide is a post the relay cannot read: slow mode would hold back taking
/// something down, so it does not count for a holder.
#[tokio::test]
async fn a_hide_holder_is_not_slowed_and_stays_out_of_an_announcement_channel() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut olga, _) = register(&state, "olga").await;
    let room = create(&mut olga, "room", true).await;
    let (mut hal, hi) = holder(&state, "hal", "voipc:hide").await;
    let (mut pam, pi) = register(&state, "pam").await;
    join(&mut hal, room).await;
    join(&mut pam, room).await;
    let (h, p) = (uid_of(&state, hi.id), uid_of(&state, pi.id));
    let options = |announce, slow_mode_secs| ClientMessage::SetChannelOptions {
        channel_id: room,
        options: ChannelOptions {
            announce: Some(announce),
            slow_mode_secs: Some(slow_mode_secs),
            ..Default::default()
        },
    };
    olga.send(&options(false, 60)).await;
    olga.expect(
        "ChannelUpdated",
        |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.slow_mode_secs == 60),
    )
    .await;
    for stamp in [PostStamp::Live, PostStamp::Kept] {
        for _ in 0..2 {
            state.post_rules(h, h, room, stamp).await.unwrap();
        }
        // Control: a plain member is slowed
        state.post_rules(p, p, room, stamp).await.unwrap();
        let err = state.post_rules(p, p, room, stamp).await.unwrap_err();
        assert!(err.contains("slow mode"), "{err}");
    }

    olga.send(&options(true, 60)).await;
    olga.expect(
        "ChannelUpdated",
        |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.announce),
    )
    .await;
    let err = state
        .post_rules(h, h, room, PostStamp::Live)
        .await
        .unwrap_err();
    assert!(err.contains("only moderators"), "{err}");
}

/// The reason of a restriction goes to the person and to holders of `voipc:restrict`,
/// in the log as it does live. The control: the reason of a ban, in the same page.
#[tokio::test]
async fn a_log_reader_who_cannot_restrict_does_not_read_why_someone_was() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut rob, _) = holder(&state, "rob", "voipc:modlog").await;
    group(&state, "wardens", None, &["voipc:modlog", "voipc:restrict"]).await;
    let (mut lee, li) = register(&state, "lee").await;
    totp_on(&mut lee).await;
    give(&state, li.id, "wardens", true).await;
    let (_ivy, ii) = register(&state, "ivy").await;
    let (mut dan, _) = register(&state, "dan").await;
    settled(&mut dan).await;
    boss.send(&ClientMessage::AdminRestrict {
        user_id: uid_of(&state, ii.id),
        voice: true,
        text: true,
        duration_secs: 600,
        reason: "too loud".into(),
    })
    .await;
    boss.expect(
        "the row",
        |m| matches!(m, ServerMessage::Restrictions { list } if !list.is_empty()),
    )
    .await;
    let dan_uid = state
        .sessions
        .iter()
        .find(|s| s.username == "dan")
        .map(|s| s.user_id)
        .unwrap();
    boss.send(&ClientMessage::AdminKick {
        user_id: dan_uid,
        reason: "spam".into(),
    })
    .await;
    dan.expect("Disconnected", gone).await;

    let why = |rows: &[ModRow], action: &str| {
        rows.iter()
            .find(|r| r.action == action)
            .map(|r| r.reason.clone())
            .unwrap()
    };
    let (rows, ..) = log_rows(&mut rob, 0).await;
    assert_eq!(why(&rows, "restrict"), "");
    assert_eq!(why(&rows, "kick"), "spam");
    for reader in [&mut lee, &mut boss] {
        let (rows, ..) = log_rows(reader, 0).await;
        assert_eq!(why(&rows, "restrict"), "too loud");
    }
}

// ── Removing a banned member's posts ──

/// A kept entry of `sender` in `conv`, written `age_ms` ago.
async fn kept(state: &ServerState, conv: &str, sender: [u8; 16], age_ms: i64) {
    let at = l4f_accounts::util::now() * 1000 - age_ms;
    let sql = format!(
        "INSERT INTO voipc_log (conv, sender, epoch, server_at, keep_until, ct)
             VALUES ('{conv}', X'{}', 1, {at}, {}, X'00') RETURNING 1",
        hex::encode(sender),
        at + 86_400_000,
    );
    crate::accounts::raw(state.accounts.as_ref().unwrap(), &sql)
        .await
        .unwrap();
}

async fn entries_of(state: &ServerState, sender: [u8; 16], conv_like: &str) -> i64 {
    let sql = format!(
        "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_log WHERE sender = X'{}' AND conv LIKE '{conv_like}'",
        hex::encode(sender),
    );
    crate::accounts::raw(state.accounts.as_ref().unwrap(), &sql)
        .await
        .unwrap()
}

fn remove(name: &str, window_secs: u32, code: Option<String>) -> ClientMessage {
    admin_op(
        AdminOp::RemovePosts {
            name: name.into(),
            window_secs,
        },
        code,
    )
}

/// `c` asks and gives its code: how many kept messages went.
async fn removed(c: &mut Client, name: &str, window_secs: u32, secret: &[u8]) -> u64 {
    c.send(&remove(name, window_secs, Some(code(secret)))).await;
    match c.expect("the removal", admin_answer).await {
        ServerMessage::Account(AccountReply::Admin(AdminReply::PostsRemoved {
            name: who,
            entries,
        })) => {
            assert_eq!(who, name);
            entries
        }
        other => panic!("{other:?}"),
    }
}

/// `c` asks, and is turned down: why.
async fn not_removed(c: &mut Client, name: &str, window_secs: u32) -> String {
    c.send(&remove(name, window_secs, None)).await;
    match c.expect("the refusal", admin_answer).await {
        ServerMessage::Account(AccountReply::Error { reason, .. }) => reason,
        other => panic!("{other:?}"),
    }
}

async fn holder_with_codes(
    state: &Arc<ServerState>,
    name: &str,
    scope: &str,
) -> (Client, AccountInfo, Vec<u8>) {
    let group_name = format!("g-{name}");
    group(state, &group_name, None, &[scope]).await;
    let (mut c, info) = register(state, name).await;
    let secret = totp_on(&mut c).await;
    give(state, info.id, &group_name, true).await;
    (c, info, secret)
}

async fn ban_account(state: &ServerState, id: [u8; 16], name: &str) {
    crate::bans::add(
        state,
        crate::bans::Target::Account(id),
        name,
        "spam",
        "someone",
        None,
    )
    .await
    .unwrap();
}

fn marks_in(seen: &[ServerMessage]) -> Vec<PostsMark> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::PostsHidden { marks } => Some(marks.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

#[tokio::test]
async fn remove_posts_needs_a_ban() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut molly, _, secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (mut dan, di) = register(&state, "dan").await;
    settled(&mut dan).await;
    kept(&state, "c:aa", di.id, 1000).await;

    let why = not_removed(&mut molly, "dan", 3600).await;
    assert!(why.contains("Ban the account first"), "{why}");
    // An address ban is not the account's: they could sign in from elsewhere
    molly
        .send(&ClientMessage::AdminBan {
            user_id: uid_of(&state, di.id),
            reason: String::new(),
            duration_secs: 0,
            account: false,
        })
        .await;
    dan.expect("Disconnected", gone).await;
    let why = not_removed(&mut molly, "dan", 3600).await;
    assert!(why.contains("Ban the account first"), "{why}");
    // Nor is one that has run out
    crate::bans::add(
        &state,
        crate::bans::Target::Account(di.id),
        "dan",
        "spam",
        "someone",
        Some(Duration::ZERO),
    )
    .await
    .unwrap();
    let why = not_removed(&mut molly, "dan", 3600).await;
    assert!(why.contains("Ban the account first"), "{why}");
    // An account that does not exist is nobody banned
    let why = not_removed(&mut molly, "nobody-here", 3600).await;
    assert!(why.contains("Nobody is banned"), "{why}");
    assert_eq!(entries_of(&state, di.id, "%").await, 1, "they stay");
    let rows = rows_written(&state).await;

    // The control: banned now, and they go
    ban_account(&state, di.id, "dan").await;
    assert_eq!(removed(&mut molly, "dan", 3600, &secret).await, 1);
    assert_eq!(entries_of(&state, di.id, "%").await, 0);
    assert_eq!(rows_written(&state).await, rows + 1);
}

#[tokio::test]
async fn a_ban_privilege_is_what_lets_someone_remove() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_dan, di) = register(&state, "dan").await;
    ban_account(&state, di.id, "dan").await;
    for (name, scope) in [("kim", "voipc:kick"), ("rob", "voipc:modlog")] {
        let (mut who, _, _) = holder_with_codes(&state, name, scope).await;
        let why = not_removed(&mut who, "dan", 3600).await;
        assert!(why.contains("may not remove"), "{name}: {why}");
    }
    for (name, scope) in [("bea", "voipc:ban"), ("lis", "voipc:bans")] {
        let (mut who, _, secret) = holder_with_codes(&state, name, scope).await;
        removed(&mut who, "dan", 3600, &secret).await;
    }
}

#[tokio::test]
async fn remove_posts_takes_only_channel_rows_in_the_window() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (_dan, di) = register(&state, "dan").await;
    let (_cat, ci) = register(&state, "cat").await;
    const HOUR: i64 = 3_600_000;
    let direct = format!("d:{}:{}", hex::encode(ci.id), hex::encode(di.id));
    kept(&state, "c:aa", di.id, 1000).await;
    kept(&state, "c:bb", di.id, HOUR / 2).await;
    kept(&state, "c:aa", di.id, 2 * HOUR).await;
    kept(&state, &direct, di.id, 1000).await;
    kept(&state, "c:aa", ci.id, 1000).await;
    kept(&state, &direct, ci.id, 1000).await;
    let wraps = format!(
        "INSERT INTO voipc_wraps (conv, owner, epoch, recipient, wrapped, created_at)
             VALUES ('c:aa', X'{dan}', 1, X'{cat}', X'00', 1), ('{direct}', X'{dan}', 1, X'{cat}', X'00', 1) RETURNING 1",
        dan = hex::encode(di.id),
        cat = hex::encode(ci.id),
    );
    crate::accounts::raw(&relay, &wraps).await.unwrap();
    let wraps_now = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_wraps";
    assert_eq!(crate::accounts::raw(&relay, wraps_now).await.unwrap(), 2);

    crate::bans::add(
        &state,
        crate::bans::Target::Account(di.id),
        "dan",
        "selling pills",
        "someone",
        None,
    )
    .await
    .unwrap();
    assert_eq!(removed(&mut boss, "dan", 3600, &secret).await, 2);

    assert_eq!(entries_of(&state, di.id, "c:%").await, 1, "past the window");
    assert_eq!(
        entries_of(&state, di.id, "d:%").await,
        1,
        "the other party's too"
    );
    assert_eq!(entries_of(&state, ci.id, "%").await, 2, "another writer's");
    assert_eq!(
        crate::accounts::raw(&relay, wraps_now).await.unwrap(),
        2,
        "she goes on sealing under them"
    );
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].actor.as_str(),
            rows[0].target.as_str(),
            rows[0].reason.as_str(),
            rows[0].detail.as_str(),
            rows[0].advisory,
        ),
        (
            "remove_posts",
            "boss",
            "dan",
            "selling pills",
            "2 kept messages, last hour",
            false
        )
    );
    assert_eq!(rows[0].channel, None);
    assert_eq!(
        crate::accounts::raw(
            &relay,
            "SELECT before_ms - since_ms FROM voipc_modlog WHERE action = 'remove_posts'"
        )
        .await
        .unwrap(),
        HOUR,
        "in the milliseconds server_at is in"
    );

    // All that is kept, and still no direct conversation
    assert_eq!(removed(&mut boss, "dan", 0, &secret).await, 1);
    assert_eq!(entries_of(&state, di.id, "c:%").await, 0);
    assert_eq!(entries_of(&state, di.id, "d:%").await, 1);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(rows[0].detail, "1 kept message, everything kept");
}

#[tokio::test]
async fn a_removal_that_cannot_be_kept_deletes_nothing() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (_dan, di) = register(&state, "dan").await;
    kept(&state, "c:aa", di.id, 1000).await;
    ban_account(&state, di.id, "dan").await;
    crate::accounts::raw(&relay, "DROP TABLE voipc_modlog")
        .await
        .unwrap();
    boss.send(&remove("dan", 3600, Some(code(&secret)))).await;
    let ServerMessage::Account(AccountReply::Error { reason, .. }) =
        boss.expect("refused", admin_answer).await
    else {
        panic!("it should be refused")
    };
    assert!(reason.contains("could not be kept"), "{reason}");
    assert_eq!(entries_of(&state, di.id, "%").await, 1, "no row, no step");
}

#[tokio::test]
async fn a_moderator_cannot_remove_the_posts_of_a_privilege_holder() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, boss_secret) = admin_account(&state, "boss").await;
    let (mut molly, _, secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (_hal, hi, _) = holder_with_codes(&state, "hal", "voipc:hide").await;
    let (_ted, ti, _) = holder_with_codes(&state, "ted", "voipc:reports").await;
    for id in [hi.id, ti.id] {
        kept(&state, "c:aa", id, 1000).await;
    }
    // An admin banned them
    ban_account(&state, hi.id, "hal").await;
    ban_account(&state, ti.id, "ted").await;

    let why = not_removed(&mut molly, "hal", 3600).await;
    assert!(why.contains("Only an admin"), "{why}");
    assert_eq!(entries_of(&state, hi.id, "%").await, 1);
    assert_eq!(removed(&mut boss, "hal", 3600, &boss_secret).await, 1);
    // The control: taking reports acts on nobody, and spares nobody
    assert_eq!(removed(&mut molly, "ted", 3600, &secret).await, 1);
}

#[tokio::test]
async fn only_an_admin_removes_more_than_seven_days() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (mut molly, _, molly_secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (_dan, di) = register(&state, "dan").await;
    kept(&state, "c:aa", di.id, 8 * 86_400_000).await;
    ban_account(&state, di.id, "dan").await;
    const WEEK: u32 = 7 * 86_400;

    for window in [0, WEEK + 1, u32::MAX] {
        let why = not_removed(&mut molly, "dan", window).await;
        assert!(why.contains("Only an admin"), "{window}: {why}");
    }
    assert_eq!(removed(&mut molly, "dan", WEEK, &molly_secret).await, 0);
    assert_eq!(entries_of(&state, di.id, "%").await, 1, "older than a week");
    assert_eq!(removed(&mut boss, "dan", 0, &secret).await, 1);
}

#[tokio::test]
async fn remove_posts_asks_for_a_fresh_code() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut molly, _, secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (_dan, di) = register(&state, "dan").await;
    kept(&state, "c:aa", di.id, 1000).await;
    ban_account(&state, di.id, "dan").await;
    let rows = rows_written(&state).await;

    molly.send(&remove("dan", 3600, None)).await;
    assert!(matches!(
        molly.expect("asks", admin_answer).await,
        ServerMessage::Account(AccountReply::Admin(AdminReply::StepUp))
    ));
    molly
        .send(&remove("dan", 3600, Some("000000".into())))
        .await;
    assert!(matches!(
        molly.expect("refused", admin_answer).await,
        ServerMessage::Account(AccountReply::Error { .. })
    ));
    assert_eq!(entries_of(&state, di.id, "%").await, 1, "not yet");
    assert_eq!(rows_written(&state).await, rows, "not yet");

    assert_eq!(removed(&mut molly, "dan", 3600, &secret).await, 1);
    // It holds a while, as a code does for any other step
    kept(&state, "c:aa", di.id, 1000).await;
    molly.send(&remove("dan", 3600, None)).await;
    assert!(matches!(
        molly.expect("done", admin_answer).await,
        ServerMessage::Account(AccountReply::Admin(AdminReply::PostsRemoved {
            entries: 1,
            ..
        }))
    ));
}

#[tokio::test]
async fn everyone_hears_posts_hidden_and_a_newcomer_hears_it_at_connect() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (_dan, di) = register(&state, "dan").await;
    let (_ian, ii) = register(&state, "ian").await;
    let (mut ann, _) = register(&state, "ann").await;
    let mut guest = connect(
        &state,
        "gus#0001",
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)),
    )
    .await;
    create(&mut ann, "secret-room", true).await;

    // The control: before any removal, a newcomer hears of none
    let mut early = connect(
        &state,
        "eli#0002",
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2)),
    )
    .await;
    assert!(marks_in(&sent_by_now(&mut early).await).is_empty());

    let reason = "selling pills in the secret room";
    crate::bans::add(
        &state,
        crate::bans::Target::Account(di.id),
        "dan",
        reason,
        "someone",
        None,
    )
    .await
    .unwrap();
    assert_eq!(removed(&mut boss, "dan", 3600, &secret).await, 0);

    let live = marks_in(&sent_by_now(&mut guest).await);
    assert_eq!(live.len(), 1, "a guest is told too");
    let mark = live[0].clone();
    assert_eq!(mark.account, Some(di.id));
    assert_eq!((mark.name.as_str(), mark.by.as_str()), ("dan", "boss"));
    assert_eq!(mark.before_ms - mark.since_ms, 3_600_000);
    assert!(mark.before_ms > 1_700_000_000_000, "milliseconds");
    assert_eq!(marks_in(&sent_by_now(&mut ann).await), live);
    assert_eq!(marks_in(&sent_by_now(&mut early).await), live);

    let told = format!(
        "{:?}",
        ServerMessage::PostsHidden {
            marks: live.clone()
        }
    );
    assert!(
        !told.contains("pills") && !told.contains("secret"),
        "{told}"
    );

    let mut late = connect(
        &state,
        "fay#0003",
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 3)),
    )
    .await;
    assert_eq!(
        marks_in(&sent_by_now(&mut late).await),
        live,
        "a guest connecting later"
    );
    let (mut hal, _) = register(&state, "hal").await;
    assert_eq!(marks_in(&sent_by_now(&mut hal).await), live, "an account");

    // Newest first, and each once
    ban_account(&state, ii.id, "ian").await;
    removed(&mut boss, "ian", 0, &secret).await;
    let mut last = connect(
        &state,
        "kai#0004",
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 4)),
    )
    .await;
    let names: Vec<String> = marks_in(&sent_by_now(&mut last).await)
        .into_iter()
        .map(|m| m.name)
        .collect();
    assert_eq!(names, ["ian", "dan"]);
}

#[tokio::test]
async fn a_guests_ban_hides_by_name_and_deletes_nothing() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut molly, _, secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (_gus, gi) = register(&state, "gus").await;
    kept(&state, "c:aa", gi.id, 1000).await;
    let guest_name = "gia#0001";
    let mut guest = connect(
        &state,
        guest_name,
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)),
    )
    .await;
    settled(&mut guest).await;
    let guest_id = state
        .sessions
        .iter()
        .find(|s| s.account.is_none())
        .map(|s| s.user_id)
        .unwrap();

    // Not banned yet
    let why = not_removed(&mut molly, guest_name, 3600).await;
    assert!(why.contains("Nobody is banned"), "{why}");

    molly
        .send(&ClientMessage::AdminBan {
            user_id: guest_id,
            reason: "spam".into(),
            duration_secs: 3600,
            account: false,
        })
        .await;
    guest.expect("Disconnected", gone).await;
    assert_eq!(removed(&mut molly, guest_name, 3600, &secret).await, 0);
    assert_eq!(entries_of(&state, gi.id, "%").await, 1, "an account's stay");
    let (mut late, _) = register(&state, "late").await;
    let marks = marks_in(&sent_by_now(&mut late).await);
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].account, None);
    assert_eq!(marks[0].name, guest_name);
    assert_eq!(
        crate::accounts::raw(
            &relay,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog WHERE action = 'remove_posts' AND target IS NULL"
        )
        .await
        .unwrap(),
        1,
        "the row is written all the same"
    );
}

/// `c` makes an anonymous room.
async fn masks_room(c: &mut Client) -> ChannelId {
    c.send(&ClientMessage::CreateChannel {
        name: "masks".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: true,
        text: false,
    })
    .await;
    let ServerMessage::ChannelCreated { channel } = c
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    channel.channel_id
}

/// The ban of an account and its address, from an address of its own: a ban ends
/// every connection there with no role.
fn ban_of(state: &ServerState, id: [u8; 16], last: u8) -> ClientMessage {
    let sid = *state.account_sessions.get(&id).unwrap();
    state.sessions.get_mut(&sid).unwrap().peer_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, last));
    ClientMessage::AdminBan {
        user_id: uid_of(state, id),
        reason: String::new(),
        duration_secs: 3600,
        account: true,
    }
}

/// Someone banned behind a pseudonym: nothing kept ties the two, whoever asks.
#[tokio::test]
async fn a_removal_behind_a_pseudonym_stays_masked() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut boss, _, boss_secret) = admin_account(&state, "boss").await;
    let (mut molly, _, secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (mut olga, _) = register(&state, "olga").await;
    let masks = masks_room(&mut olga).await;
    let unmasked = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog WHERE action = 'remove_posts' AND (target IS NOT NULL OR target_name NOT LIKE 'Guest-%')";
    let ban = |id: [u8; 16], last: u8| ban_of(&state, id, last);

    // An admin sees the real name, and asks by it, and is answered by it. The account's
    // rows go. Nobody else hears that name, though it is all the room knew of them
    let (mut tom, oi) = register(&state, "tom").await;
    settled(&mut tom).await;
    join(&mut tom, masks).await;
    kept(&state, "c:aa", oi.id, 1000).await;
    boss.send(&ban(oi.id, 1)).await;
    tom.expect("Disconnected", gone).await;
    boss.expect("the list", the_bans).await;
    assert_eq!(removed(&mut boss, "tom", 3600, &boss_secret).await, 1);
    assert_eq!(entries_of(&state, oi.id, "%").await, 0);
    let live = marks_in(&sent_by_now(&mut olga).await);
    assert_eq!(crate::accounts::raw(&relay, unmasked).await.unwrap(), 0);
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert!(rows[0].target.starts_with("Guest-"), "{:?}", rows[0]);
    assert_eq!(live.len(), 1);
    assert_eq!(
        (live[0].account, live[0].name.as_str()),
        (None, rows[0].target.as_str())
    );
    // Later, nobody is told an account together with that name
    let (mut late, _) = register(&state, "late").await;
    let marks = marks_in(&sent_by_now(&mut late).await);
    assert_eq!(marks.len(), 1);
    assert_eq!(
        (marks[0].account, marks[0].name.as_str()),
        (None, rows[0].target.as_str())
    );

    // A moderator knows only the pseudonym: their ban's list row has it, nothing is
    // deleted and only that name's copies are hidden
    let (mut tara, ti) = register(&state, "tara").await;
    settled(&mut tara).await;
    join(&mut tara, masks).await;
    kept(&state, "c:aa", ti.id, 1000).await;
    molly.send(&ban(ti.id, 2)).await;
    tara.expect("Disconnected", gone).await;
    let alias = crate::bans::list(&state)
        .into_iter()
        .map(|b| b.label)
        .find(|l| l.starts_with("Guest-") && *l != rows[0].target)
        .expect("the moderator's ban has the pseudonym");
    assert_eq!(removed(&mut molly, &alias, 3600, &secret).await, 0);
    assert_eq!(entries_of(&state, ti.id, "%").await, 1);
    assert_eq!(crate::accounts::raw(&relay, unmasked).await.unwrap(), 0);

    // The control: outside an anonymous channel, the row has the name and the account
    let (mut uma, ui) = register(&state, "uma").await;
    settled(&mut uma).await;
    kept(&state, "c:aa", ui.id, 1000).await;
    molly.send(&ban(ui.id, 3)).await;
    uma.expect("Disconnected", gone).await;
    sent_by_now(&mut olga).await;
    assert_eq!(removed(&mut molly, "uma", 3600, &secret).await, 1);
    assert_eq!(crate::accounts::raw(&relay, unmasked).await.unwrap(), 1);
    let live = marks_in(&sent_by_now(&mut olga).await);
    assert_eq!(
        (live[0].account, live[0].name.as_str()),
        (Some(ui.id), "uma"),
        "and so does what those online hear"
    );
}

/// Who is no admin knows a ban by what it shows them. Any other name answers as for
/// someone not banned, with no code asked, so a name cannot be tried against a ban.
#[tokio::test]
async fn a_real_name_cannot_be_tried_against_a_pseudonyms_ban() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, boss_secret) = admin_account(&state, "boss").await;
    let (mut molly, _, molly_secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (mut lis, _, lis_secret) = holder_with_codes(&state, "lis", "voipc:bans").await;
    let (mut olga, _) = register(&state, "olga").await;
    let masks = masks_room(&mut olga).await;
    let (_ned, _) = register(&state, "ned").await;
    let not_banned = not_removed(&mut molly, "ned", 3600).await;
    assert!(not_banned.contains("Ban the account first"), "{not_banned}");
    let nobody = not_removed(&mut molly, "gia#0001", 3600).await;
    assert!(nobody.contains("Nobody is banned"), "{nobody}");
    let alias_of = |state: &ServerState, taken: &[String]| {
        crate::bans::list_for(state, false)
            .into_iter()
            .map(|b| b.label)
            .find(|l| l.starts_with("Guest-") && !taken.contains(l))
            .expect("the list shows the pseudonym")
    };

    // A moderator's own ban, an account's with a modified app
    let (mut tara, ti) = register(&state, "tara").await;
    settled(&mut tara).await;
    join(&mut tara, masks).await;
    kept(&state, "c:aa", ti.id, 1000).await;
    molly.send(&ban_of(&state, ti.id, 1)).await;
    tara.expect("Disconnected", gone).await;
    let tara_alias = alias_of(&state, &[]);
    assert_eq!(not_removed(&mut molly, "tara", 3600).await, not_banned);
    // A fresh code asks nothing, so nothing but this check stands in the way
    assert_eq!(
        removed(&mut molly, &tara_alias, 3600, &molly_secret).await,
        0
    );
    assert_eq!(not_removed(&mut molly, "tara", 3600).await, not_banned);
    assert_eq!(entries_of(&state, ti.id, "%").await, 1, "she keeps them");

    // An admin's ban, which holds the real name: the list and the row show the alias
    let (mut tess, si) = register(&state, "tess").await;
    settled(&mut tess).await;
    join(&mut tess, masks).await;
    kept(&state, "c:aa", si.id, 1000).await;
    boss.send(&ban_of(&state, si.id, 2)).await;
    tess.expect("Disconnected", gone).await;
    boss.expect("the list", the_bans).await;
    let tess_alias = alias_of(&state, std::slice::from_ref(&tara_alias));
    sent_by_now(&mut lis).await;
    assert_eq!(not_removed(&mut lis, "tess", 3600).await, not_banned);
    lis.send(&remove(&tess_alias, 3600, Some(code(&lis_secret))))
        .await;
    let seen = sent_by_now(&mut lis).await;
    assert!(seen.iter().any(|m| matches!(
        m,
        ServerMessage::Account(AccountReply::Admin(AdminReply::PostsRemoved { name, entries: 0 }))
            if *name == tess_alias
    )));
    assert_eq!(marks_in(&seen).len(), 1);
    assert_eq!(marks_in(&seen)[0].name, tess_alias);
    assert_eq!(marks_in(&seen)[0].account, None);
    assert!(!format!("{seen:?}").contains("tess"), "{seen:?}");
    assert_eq!(entries_of(&state, si.id, "%").await, 1, "she keeps them");

    // The same of someone holding a privilege: no other answer gives them away
    let (mut hal, hi, _) = holder_with_codes(&state, "hal", "voipc:hide").await;
    settled(&mut hal).await;
    join(&mut hal, masks).await;
    boss.send(&ban_of(&state, hi.id, 3)).await;
    hal.expect("Disconnected", gone).await;
    boss.expect("the list", the_bans).await;
    assert_eq!(not_removed(&mut lis, "hal", 3600).await, not_banned);

    // A guest's real name, tagged, which an admin's ban holds too
    let mut gia = connect(
        &state,
        "gia#0001",
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, 4)),
    )
    .await;
    settled(&mut gia).await;
    join(&mut gia, masks).await;
    let guest_id = state
        .sessions
        .iter()
        .find(|s| s.account.is_none())
        .map(|s| s.user_id)
        .unwrap();
    boss.send(&ClientMessage::AdminBan {
        user_id: guest_id,
        reason: String::new(),
        duration_secs: 3600,
        account: false,
    })
    .await;
    gia.expect("Disconnected", gone).await;
    boss.expect("the list", the_bans).await;
    assert_eq!(not_removed(&mut lis, "gia#0001", 3600).await, nobody);

    // The control: an admin knows them all by the real name, and that deletes
    assert_eq!(removed(&mut boss, "tess", 3600, &boss_secret).await, 1);
    assert_eq!(removed(&mut boss, "gia#0001", 3600, &boss_secret).await, 0);
}

/// An account may be called what a pseudonym is, in lower case.
#[tokio::test]
async fn a_pseudonym_is_not_the_account_of_that_name() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut molly, _, secret) = holder_with_codes(&state, "molly", "voipc:ban").await;
    let (mut ann, _) = register(&state, "ann").await;
    let (_namesake, ni) = register(&state, "guest-1234").await;
    kept(&state, "c:aa", ni.id, 1000).await;
    crate::bans::add(
        &state,
        crate::bans::Target::Addr(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1))),
        "Guest-1234",
        "spam",
        "someone",
        None,
    )
    .await
    .unwrap();
    settled(&mut ann).await;

    // Not "Ban the account first": its copies are hidden by that name, and only by it
    assert_eq!(removed(&mut molly, "Guest-1234", 3600, &secret).await, 0);
    let live = marks_in(&sent_by_now(&mut ann).await);
    assert_eq!(
        (live[0].account, live[0].name.as_str()),
        (None, "Guest-1234")
    );
    // Nor when the account is banned too: its rows stay and its id is not marked
    ban_account(&state, ni.id, "guest-1234").await;
    assert_eq!(removed(&mut molly, "Guest-1234", 3600, &secret).await, 0);
    assert_eq!(entries_of(&state, ni.id, "%").await, 1);
    let live = marks_in(&sent_by_now(&mut ann).await);
    assert_eq!(live[0].account, None);

    // The control: by its own name it is that account
    assert_eq!(removed(&mut molly, "guest-1234", 3600, &secret).await, 1);
    assert_eq!(entries_of(&state, ni.id, "%").await, 0);
    let live = marks_in(&sent_by_now(&mut ann).await);
    assert_eq!(live[0].account, Some(ni.id));
}

/// Older than the clock can say: the start of time, and not a number past every
/// message, which on a device online would hide nothing.
#[tokio::test]
async fn a_window_longer_than_time_goes_back_to_the_start() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (mut ann, _) = register(&state, "ann").await;
    let (_dan, di) = register(&state, "dan").await;
    kept(&state, "c:aa", di.id, 8 * 86_400_000).await;
    ban_account(&state, di.id, "dan").await;
    settled(&mut ann).await;
    assert_eq!(removed(&mut boss, "dan", u32::MAX, &secret).await, 1);
    let live = marks_in(&sent_by_now(&mut ann).await);
    assert_eq!(live[0].since_ms, 0);
    assert!(live[0].before_ms > 1_700_000_000_000);
    let (mut late, _) = register(&state, "late").await;
    assert_eq!(marks_in(&sent_by_now(&mut late).await), live, "the replay");
}

/// A reason is what the row and the ban both keep: control characters go before the
/// cut, or one would refuse (Postgres, a NUL) what the other took.
#[test]
fn a_reason_loses_control_characters_before_it_is_cut() {
    use crate::session::ban_reason;
    assert_eq!(ban_reason("a\0b\n".into()), "ab");
    assert_eq!(ban_reason(" \0 ".into()), "no reason given");
    assert_eq!(ban_reason("\0a".repeat(200)), "a".repeat(200));
    assert_eq!(ban_reason("x".repeat(201)), "x".repeat(200));
}

#[tokio::test]
async fn a_bans_row_and_its_ban_keep_the_same_reason() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut dan, di) = register(&state, "dan").await;
    settled(&mut dan).await;
    let mut ban = ban_of(&state, di.id, 1);
    if let ClientMessage::AdminBan { reason, .. } = &mut ban {
        *reason = "a\0b".into();
    }
    boss.send(&ban).await;
    dan.expect("Disconnected", gone).await;
    boss.expect("the list", the_bans).await;
    assert_eq!(
        crate::bans::account_ban(&state, di.id).unwrap().reason,
        "ab"
    );
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(rows[0].reason, "ab");
}

/// A ban the shell made reaches a running relay only when it reads the list again, and
/// meanwhile they could join a log again. A channel's writers would go on wrapping
/// keys to them.
#[tokio::test]
async fn a_shell_ban_leaves_the_logs_again_when_the_relay_reads_it() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (_dan, di) = register(&state, "dan").await;
    let (_cat, ci) = register(&state, "cat").await;
    let (dan, cat) = (hex::encode(di.id), hex::encode(ci.id));
    let joins = |who: &str| {
        format!("INSERT INTO voipc_members (conv, account, joined_at) VALUES ('c:aa', X'{who}', 1)")
    };
    let owed = format!(
        "INSERT INTO voipc_pending (conv, owner, recipient, created_at) VALUES ('c:aa', X'{cat}', X'{dan}', 1)"
    );
    for sql in [joins(&dan), joins(&cat), owed] {
        crate::accounts::raw(&relay, &sql).await.unwrap();
    }
    let members = |who: &str| {
        format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_members WHERE account = X'{who}'")
    };
    let pending = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_pending";
    // In the table, as another process leaves it: this relay does not know yet
    let shell = crate::bans::Ban {
        id: 0,
        label: "dan".into(),
        reason: "spam".into(),
        by: "server shell".into(),
        created_at: 1,
        expires_at: None,
        addr: None,
        alias: None,
    };
    relay
        .ban_put(&crate::bans::Key::Account(di.id), &shell)
        .await
        .unwrap();
    crate::accounts::raw(&relay, &joins(&dan)).await.unwrap();
    assert_eq!(
        crate::accounts::raw(&relay, &members(&dan)).await.unwrap(),
        1
    );
    assert!(crate::bans::account_ban(&state, di.id).is_none());

    crate::bans::load(&state).await.unwrap();
    assert!(crate::bans::account_ban(&state, di.id).is_some());
    assert_eq!(
        crate::accounts::raw(&relay, &members(&dan)).await.unwrap(),
        0
    );
    assert_eq!(crate::accounts::raw(&relay, pending).await.unwrap(), 0);
    assert_eq!(
        crate::accounts::raw(&relay, &members(&cat)).await.unwrap(),
        1,
        "someone else's stays"
    );

    // The control: a ban it knows already is not done over, each time the list is read
    crate::accounts::raw(&relay, &joins(&dan)).await.unwrap();
    crate::bans::load(&state).await.unwrap();
    assert_eq!(
        crate::accounts::raw(&relay, &members(&dan)).await.unwrap(),
        1
    );
}

/// A gap is no attack: nothing chains an entry to the one before it.
#[tokio::test]
async fn readers_open_what_is_left_after_a_removal() {
    use voipc_crypto::sync::{AccountSync, Event};
    let (state, _db, log) = relay_with_log().await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (mut ann, _, mut sa) = member(&state, &log, "ann", true).await;
    let (mut cat, _, mut sc) = member(&state, &log, "cat", true).await;
    let (mut eve, ei, mut se) = member(&state, &log, "eve", true).await;
    let (dan, di, _) = member(&state, &log, "dan", true).await;
    drop(dan);
    let at = 1_700_000_000_000;

    let out = sa.send_channel(&log, say("a1", "a1"), at, None);
    pump(&mut ann, &mut sa, out).await;
    let out = se.send_channel(&log, say("e1", "e1"), at + 1, None);
    pump(&mut eve, &mut se, out).await;
    let out = sc.send_channel(&log, say("c1", "c1"), at + 2, None);
    pump(&mut cat, &mut sc, out).await;
    let out = se.send_channel(&log, say("e2", "e2"), at + 3, None);
    pump(&mut eve, &mut se, out).await;
    let out = sa.send_channel(&log, say("a2", "a2"), at + 4, None);
    pump(&mut ann, &mut sa, out).await;
    // The newest of all goes too: the cursor is left behind a gap at the very end
    let out = se.send_channel(&log, say("e3", "e3"), at + 5, None);
    pump(&mut eve, &mut se, out).await;

    // The control: all of it reads, hers among it
    let (mut before, _, signed) = sign_in_password(&state, "dan").await;
    let (mut sd, first) = AccountSync::start(&signed, di.id, Default::default(), true);
    sd.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut before, &mut sd, first).await;
    let text = |t: &str, n: &str| (n.to_string(), t.to_string());
    assert_eq!(
        channel_texts(&events),
        [
            text("a1", "ann"),
            text("e1", "eve"),
            text("c1", "cat"),
            text("e2", "eve"),
            text("a2", "ann"),
            text("e3", "eve")
        ]
    );
    drop(before);

    boss.send(&ClientMessage::AdminBanAccount {
        name: "eve".into(),
        reason: "spam".into(),
        duration_secs: 0,
    })
    .await;
    boss.expect("the list", the_bans).await;
    assert_eq!(removed(&mut boss, "eve", 3600, &secret).await, 3);
    assert_eq!(entries_of(&state, ei.id, "%").await, 0);

    // Another device of a member who was away: what is left reads, with no complaint
    let (mut fresh, _, signed) = sign_in_password(&state, "dan").await;
    let (mut sd, first) = AccountSync::start(&signed, di.id, Default::default(), true);
    sd.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut fresh, &mut sd, first).await;
    assert_eq!(
        channel_texts(&events),
        [text("a1", "ann"), text("c1", "cat"), text("a2", "ann")]
    );
    assert!(
        !events.iter().any(|e| matches!(
            e,
            Event::NotRead { .. } | Event::IdentityChanged { .. } | Event::VaultProblem { .. }
        )),
        "{events:?}"
    );
    let memory = sd.memory();
    drop(fresh);

    // A later message: its writer is told to rekey, she being out of the log, and
    // the reader's cursor passes the gap to it
    let relay = state.accounts.clone().unwrap();
    let count = |sql: String| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, &sql).await.unwrap() }
    };
    let to_her = || {
        format!(
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_seats WHERE recipient = X'{}'",
            hex::encode(ei.id)
        )
    };
    let chains = || "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_chains".to_string();
    let (hers, others) = (count(to_her()).await, count(chains()).await);
    let out = sa.send_channel(&log, say("a3", "a3"), at + 6, None);
    let events = pump(&mut ann, &mut sa, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    assert!(count(chains()).await > others, "a new key");
    assert!(count(to_her()).await <= hers, "and none of it to her");
    let (mut later, _, signed) = sign_in_password(&state, "dan").await;
    let (mut sd, first) = AccountSync::start(&signed, di.id, memory, true);
    sd.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut later, &mut sd, first).await;
    assert_eq!(channel_texts(&events), [text("a3", "ann")], "{events:?}");
}

/// Direct and channel keys stay where they were, so whoever comes back from a
/// temporary ban goes on writing, and what they wrote to someone directly stays.
#[tokio::test]
async fn a_writer_back_from_a_temporary_ban_can_post_again() {
    use voipc_crypto::sync::{AccountSync, Event};
    let (state, _db, log) = relay_with_log().await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let (ann, ai, _) = member(&state, &log, "ann", true).await;
    let (mut eve, ei, mut se) = member(&state, &log, "eve", true).await;
    drop(ann);
    let at = 1_700_000_000_000;
    let out = se.send_channel(&log, say("c1", "channel before"), at, None);
    pump(&mut eve, &mut se, out).await;
    let out = se.send_dm(ai.id, say("d1", "direct before"), at + 1, None);
    pump(&mut eve, &mut se, out).await;

    boss.send(&ClientMessage::AdminBanAccount {
        name: "eve".into(),
        reason: "spam".into(),
        duration_secs: 3600,
    })
    .await;
    boss.expect("the list", the_bans).await;
    assert_eq!(
        removed(&mut boss, "eve", 0, &secret).await,
        1,
        "the channel's"
    );
    let id = crate::bans::list(&state)[0].id;
    boss.send(&ClientMessage::AdminUnban { id }).await;
    boss.expect("the list", the_bans).await;
    drop(eve);

    // Back, on the same device, past the wait for who left holding a key. Nothing told
    // her to start new keys
    let waited = state.accounts.clone().unwrap();
    crate::accounts::raw(&waited, "DELETE FROM voipc_left")
        .await
        .unwrap();
    let (mut back, _, signed) = sign_in_password(&state, "eve").await;
    let (mut se, first) = AccountSync::start(&signed, ei.id, se.memory(), true);
    se.set_protocol(PROTOCOL_VERSION);
    pump(&mut back, &mut se, first).await;
    into_lounge(&state, &ei.id).await;
    let out = se.enter(&log);
    pump(&mut back, &mut se, out).await;
    let out = se.send_channel(&log, say("c2", "channel after"), at + 2, None);
    let events = pump(&mut back, &mut se, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );
    let out = se.send_dm(ai.id, say("d2", "direct after"), at + 3, None);
    let events = pump(&mut back, &mut se, out).await;
    assert!(
        events.iter().any(|e| matches!(e, Event::Kept { .. })),
        "{events:?}"
    );

    // Ann, on another device, reads it all, and only what removal left of the channel
    let (mut fresh, _, signed) = sign_in_password(&state, "ann").await;
    let (mut sa, first) = AccountSync::start(&signed, ai.id, Default::default(), true);
    sa.set_protocol(PROTOCOL_VERSION);
    let events = pump(&mut fresh, &mut sa, first).await;
    assert_eq!(
        channel_texts(&events),
        [("eve".to_string(), "channel after".to_string())],
        "{events:?}"
    );
    let direct: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            Event::Message { envelope, .. } => {
                Some(voipc_crypto::envelope::open_envelope(envelope).text)
            }
            _ => None,
        })
        .collect();
    assert_eq!(direct, ["direct before", "direct after"], "{events:?}");
    assert!(
        !events.iter().any(|e| matches!(e, Event::NotRead { .. })),
        "{events:?}"
    );
}

// ── Summons ──

const CHANNELS: &str = "voipc:channels";
/// A room from channels.json: no creator, and its password kept as a hash.
const VAULT: ChannelId = 7;

async fn relay_with_a_vault() -> (Arc<ServerState>, TempDb) {
    relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        let entry = crate::channels::ChannelEntry {
            name: "vault".into(),
            password_hash: Some(crate::channels::hash_password("s3cret").unwrap()),
            ..crate::channels::ChannelEntry::default()
        };
        let room = crate::state::Channel::from_entry(&entry, VAULT, false, true);
        s.channels.get_mut().insert(VAULT, room);
    })
    .await
}

async fn into_the_vault(c: &mut Client) {
    c.send(&ClientMessage::JoinChannel {
        channel_id: VAULT,
        password: Some("s3cret".into()),
    })
    .await;
    c.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == VAULT),
    )
    .await;
}

fn invite(channel_id: ChannelId, target_user_id: UserId) -> ClientMessage {
    ClientMessage::SendInvite {
        channel_id,
        target_user_id,
    }
}

/// Why `c` was just turned down.
async fn turned_down(c: &mut Client) -> String {
    let m = c
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    let ServerMessage::ChannelError { reason } = m else {
        unreachable!()
    };
    reason
}

/// All `c` was sent before a ping came back.
async fn news(c: &mut Client) -> Vec<ServerMessage> {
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

fn invites(seen: &[ServerMessage]) -> usize {
    seen.iter()
        .filter(|m| matches!(m, ServerMessage::InviteReceived { .. }))
        .count()
}

fn answers(seen: &[ServerMessage]) -> usize {
    seen.iter()
        .filter(|m| {
            matches!(
                m,
                ServerMessage::InviteAccepted { .. } | ServerMessage::InviteDeclined { .. }
            )
        })
        .count()
}

/// Their invite, whoever it says it is from.
async fn invited_by(c: &mut Client, room: ChannelId) -> String {
    let m = c
        .expect(
            "InviteReceived",
            |m| matches!(m, ServerMessage::InviteReceived { channel_id, .. } if *channel_id == room),
        )
        .await;
    let ServerMessage::InviteReceived { invited_by, .. } = m else {
        unreachable!()
    };
    invited_by
}

async fn accepted(c: &mut Client, room: ChannelId, who: UserId) {
    c.expect(
        "InviteAccepted",
        |m| matches!(m, ServerMessage::InviteAccepted { channel_id, user_id } if *channel_id == room && *user_id == who),
    )
    .await;
}

async fn declined(c: &mut Client, room: ChannelId, who: UserId) {
    c.expect(
        "InviteDeclined",
        |m| matches!(m, ServerMessage::InviteDeclined { channel_id, user_id } if *channel_id == room && *user_id == who),
    )
    .await;
}

/// An anonymous room, made by `c`, who stands in it under a pseudonym.
async fn masked_room(c: &mut Client) -> ChannelId {
    c.send(&ClientMessage::CreateChannel {
        name: "masks".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: true,
        text: false,
    })
    .await;
    let m = c
        .expect(
            "ChannelCreated",
            |m| matches!(m, ServerMessage::ChannelCreated { channel } if channel.name == "masks"),
        )
        .await;
    let ServerMessage::ChannelCreated { channel } = m else {
        unreachable!()
    };
    channel.channel_id
}

/// Who stands in `room` and who is on its list, as the relay holds them.
async fn room_holds(state: &ServerState, room: ChannelId, who: UserId) -> (bool, bool) {
    let channels = state.channels.read().await;
    let c = channels.get(&room).unwrap();
    (c.members.contains(&who), c.invited_users.contains(&who))
}

#[tokio::test]
async fn a_holder_standing_in_the_room_invites_past_its_password() {
    let (state, _db) = relay_with_a_vault().await;
    let (mut mia, mi) = holder(&state, "mia", CHANNELS).await;
    let (mut nell, _) = holder(&state, "nell", CHANNELS).await;
    let (mut pat, _) = register(&state, "pat").await;
    let (mut tom, ti) = register(&state, "tom").await;
    let (m, t) = (uid_of(&state, mi.id), uid_of(&state, ti.id));
    into_the_vault(&mut mia).await;
    into_the_vault(&mut pat).await;

    // The control: the password keeps him out
    tom.send(&ClientMessage::JoinChannel {
        channel_id: VAULT,
        password: None,
    })
    .await;
    assert!(turned_down(&mut tom).await.contains("password"));

    // A member standing there holds nothing; a holder does not stand there
    pat.send(&invite(VAULT, t)).await;
    assert!(turned_down(&mut pat).await.contains("creator"));
    nell.send(&invite(VAULT, t)).await;
    assert!(turned_down(&mut nell).await.contains("you are in"));
    mia.send(&invite(VAULT, m)).await;
    assert!(
        turned_down(&mut mia).await.contains("already"),
        "themselves"
    );
    assert_eq!(invites(&news(&mut tom).await), 0);
    assert_eq!(room_holds(&state, VAULT, t).await, (false, false));

    mia.send(&invite(VAULT, t)).await;
    let m = tom
        .expect("InviteReceived", |m| {
            matches!(m, ServerMessage::InviteReceived { .. })
        })
        .await;
    assert!(
        matches!(&m, ServerMessage::InviteReceived { channel_id: VAULT, channel_name, invited_by }
            if channel_name == "vault" && invited_by == "mia"),
        "{m:?}"
    );
    // Nothing moves him without his yes
    assert_eq!(room_holds(&state, VAULT, t).await, (false, true));
    tom.send(&ClientMessage::AcceptInvite { channel_id: VAULT })
        .await;
    tom.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == VAULT),
    )
    .await;
    assert_eq!(room_holds(&state, VAULT, t).await, (true, false));
    accepted(&mut mia, VAULT, t).await;

    mia.send(&invite(VAULT, t)).await;
    assert!(turned_down(&mut mia).await.contains("already"));
}

#[tokio::test]
async fn a_gate_holds_for_a_summon_on_both_sides() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut mia, mi) = holder(&state, "mia", CHANNELS).await;
    let (mut nell, _) = holder(&state, "nell", CHANNELS).await;
    let (mut tom, ti) = register(&state, "tom").await;
    let (mut kit, ki) = register(&state, "kit").await;
    give(&state, mi.id, "crew", true).await;
    give(&state, ki.id, "crew", true).await;
    let (t, k) = (uid_of(&state, ti.id), uid_of(&state, ki.id));
    let deck = create(&mut boss, "deck", false).await;
    boss.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: vec!["crew".into()],
                speakers: Vec::new(),
            },
        },
        None,
    ))
    .await;
    boss.expect("Gate", admin_answer).await;
    join(&mut mia, deck).await;
    for c in [&mut tom, &mut kit, &mut nell] {
        news(c).await;
    }

    // Someone outside it is not asked, and hears no name
    mia.send(&invite(deck, t)).await;
    assert_eq!(turned_down(&mut mia).await, "they cannot join this channel");
    let seen = news(&mut tom).await;
    assert_eq!(invites(&seen), 0);
    assert!(!format!("{seen:?}").contains("deck"), "{seen:?}");

    // A summoner outside it hears what they would of no channel at all
    nell.send(&invite(deck, k)).await;
    let outside = turned_down(&mut nell).await;
    assert_eq!(outside, "channel does not exist");
    nell.send(&invite(4242, k)).await;
    assert_eq!(turned_down(&mut nell).await, outside);
    assert_eq!(invites(&news(&mut kit).await), 0);
    assert_eq!(rows_written(&state).await, 0, "nothing went out");

    // The control: inside it, on both sides
    mia.send(&invite(deck, k)).await;
    assert_eq!(invited_by(&mut kit, deck).await, "mia");
    assert_eq!(rows_written(&state).await, 1);
}

#[tokio::test]
async fn nobody_summons_from_behind_a_pseudonym() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut mia, _) = holder(&state, "mia", CHANNELS).await;
    let (mut olga, _) = register(&state, "olga").await;
    let (mut cat, _) = register(&state, "cat").await;
    let (mut tom, ti) = register(&state, "tom").await;
    let t = uid_of(&state, ti.id);
    let masks = masked_room(&mut olga).await;
    let notes = create(&mut cat, "notes", true).await;
    join(&mut mia, notes).await;
    join(&mut mia, masks).await;

    // Standing in it, and from the plain channel beside it: an invite goes by the
    // pseudonym wherever it is for
    for room in [masks, notes] {
        mia.send(&invite(room, t)).await;
        assert!(turned_down(&mut mia).await.contains("pseudonym"), "{room}");
    }
    assert_eq!(invites(&news(&mut tom).await), 0);
    assert_eq!(rows_written(&state).await, 0);

    // The control: out of there, the same summon goes out under their own name
    join(&mut mia, 0).await;
    mia.send(&invite(notes, t)).await;
    assert_eq!(invited_by(&mut tom, notes).await, "mia");

    // A creator's invite is as it was, under the pseudonym they have there
    olga.send(&invite(masks, t)).await;
    let from = invited_by(&mut tom, masks).await;
    assert!(from.starts_with("Guest-"), "{from}");
}

#[tokio::test]
async fn a_summons_answer_goes_to_who_asked() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut mia, _) = holder(&state, "mia", CHANNELS).await;
    let (mut cat, _) = register(&state, "cat").await;
    let (mut tom, ti) = register(&state, "tom").await;
    let (mut pat, pi) = register(&state, "pat").await;
    let (mut kit, ki) = register(&state, "kit").await;
    let (t, p, k) = (
        uid_of(&state, ti.id),
        uid_of(&state, pi.id),
        uid_of(&state, ki.id),
    );
    let room = create(&mut cat, "room", false).await;
    join(&mut mia, room).await;
    let decline = ClientMessage::DeclineInvite { channel_id: room };
    let accept = ClientMessage::AcceptInvite { channel_id: room };

    // Mia asked, so mia hears, both ways, and the creator hears of nothing
    mia.send(&invite(room, t)).await;
    invited_by(&mut tom, room).await;
    tom.send(&decline).await;
    declined(&mut mia, room, t).await;
    assert_eq!(answers(&news(&mut cat).await), 0);
    mia.send(&invite(room, t)).await;
    invited_by(&mut tom, room).await;
    tom.send(&accept).await;
    accepted(&mut mia, room, t).await;
    assert_eq!(answers(&news(&mut cat).await), 0);

    // The control: a creator's invite is the creator's to hear of
    cat.send(&invite(room, p)).await;
    invited_by(&mut pat, room).await;
    pat.send(&decline).await;
    declined(&mut cat, room, p).await;
    assert_eq!(answers(&news(&mut mia).await), 0);
    cat.send(&invite(room, p)).await;
    invited_by(&mut pat, room).await;
    pat.send(&accept).await;
    accepted(&mut cat, room, p).await;
    assert_eq!(answers(&news(&mut mia).await), 0);

    // Asked by both, the popup is the last one's, and so is the answer
    mia.send(&invite(room, k)).await;
    invited_by(&mut kit, room).await;
    cat.send(&invite(room, k)).await;
    assert_eq!(invited_by(&mut kit, room).await, "cat");
    kit.send(&decline).await;
    declined(&mut cat, room, k).await;
    assert_eq!(answers(&news(&mut mia).await), 0);
    cat.send(&invite(room, k)).await;
    invited_by(&mut kit, room).await;
    mia.send(&invite(room, k)).await;
    assert_eq!(invited_by(&mut kit, room).await, "mia");
    kit.send(&decline).await;
    declined(&mut mia, room, k).await;
    assert_eq!(answers(&news(&mut cat).await), 0);
}

/// A full room turns the join down at the accept: whoever asked hears nothing yet,
/// and the invite is not spent.
#[tokio::test]
async fn an_accept_a_full_room_refused_says_nothing() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut mia, _) = holder(&state, "mia", CHANNELS).await;
    let (mut cat, _) = register(&state, "cat").await;
    let (mut tom, ti) = register(&state, "tom").await;
    let t = uid_of(&state, ti.id);
    let room = create(&mut cat, "room", false).await;
    join(&mut mia, room).await;
    let max_users = |n: u32| {
        let state = state.clone();
        async move {
            let mut channels = state.channels.write().await;
            channels.get_mut(&room).unwrap().info.max_users = n;
        }
    };
    max_users(2).await;
    mia.send(&invite(room, t)).await;
    invited_by(&mut tom, room).await;
    let accept = ClientMessage::AcceptInvite { channel_id: room };
    tom.send(&accept).await;
    assert!(turned_down(&mut tom).await.contains("full"));
    assert_eq!(answers(&news(&mut mia).await), 0);
    assert_eq!(room_holds(&state, room, t).await, (false, true));

    // The control: with a place free the same invite goes through, and is told
    max_users(3).await;
    tom.send(&accept).await;
    accepted(&mut mia, room, t).await;
    assert_eq!(room_holds(&state, room, t).await, (true, false));
}

#[tokio::test]
async fn a_summon_keeps_to_the_invite_budget_and_one_row() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut mia, _) = holder(&state, "mia", CHANNELS).await;
    let (mut cat, _) = register(&state, "cat").await;
    let (mut tom, ti) = register(&state, "tom").await;
    let t = uid_of(&state, ti.id);
    let room = create(&mut cat, "room", false).await;
    join(&mut mia, room).await;
    for _ in 0..30 {
        mia.send(&invite(room, t)).await;
    }
    let too_fast = news(&mut mia)
        .await
        .iter()
        .filter(
            |m| matches!(m, ServerMessage::ChannelError { reason } if reason.contains("too fast")),
        )
        .count();
    let raised = invites(&news(&mut tom).await);
    assert!(too_fast >= 1, "nothing held them back");
    assert!(raised >= 5, "the budget holds five: {raised}");
    assert_eq!(raised + too_fast, 30, "{raised} + {too_fast}");
    assert_eq!(
        rows_written(&state).await,
        1,
        "a re-send is the same invite"
    );
}

#[tokio::test]
async fn a_summon_writes_a_row_and_a_creators_invite_does_not() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut mia, _) = holder(&state, "mia", CHANNELS).await;
    let (mut cat, _) = register(&state, "cat").await;
    let (mut tom, ti) = register(&state, "tom").await;
    let (mut pat, pi) = register(&state, "pat").await;
    let (t, p) = (uid_of(&state, ti.id), uid_of(&state, pi.id));
    let room = create(&mut cat, "room", false).await;
    join(&mut mia, room).await;

    cat.send(&invite(room, p)).await;
    invited_by(&mut pat, room).await;
    assert_eq!(
        rows_written(&state).await,
        0,
        "a creator takes no privilege"
    );

    mia.send(&invite(room, t)).await;
    invited_by(&mut tom, room).await;
    let (rows, ..) = log_rows(&mut boss, 0).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(
        (row.action.as_str(), row.actor.as_str(), row.target.as_str()),
        ("summon", "mia", "tom")
    );
    assert_eq!(row.channel.as_deref(), Some("room"));
    assert!(!row.advisory, "the relay saw this one itself");

    // An answer ends it: asking again is another invite, and another row
    tom.send(&ClientMessage::DeclineInvite { channel_id: room })
        .await;
    declined(&mut mia, room, t).await;
    mia.send(&invite(room, t)).await;
    invited_by(&mut tom, room).await;
    assert_eq!(rows_written(&state).await, 2);
}

#[tokio::test]
async fn no_row_no_summon() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut mia, _) = holder(&state, "mia", CHANNELS).await;
    let (mut cat, _) = register(&state, "cat").await;
    let (mut tom, ti) = register(&state, "tom").await;
    let t = uid_of(&state, ti.id);
    let room = create(&mut cat, "room", false).await;
    join(&mut mia, room).await;
    crate::accounts::raw(&relay, "DROP TABLE voipc_modlog")
        .await
        .unwrap();

    mia.send(&invite(room, t)).await;
    assert!(turned_down(&mut mia).await.contains("could not be kept"));
    assert_eq!(invites(&news(&mut tom).await), 0);
    assert_eq!(room_holds(&state, room, t).await, (false, false));

    // The control: what takes no row is not stopped by it
    cat.send(&invite(room, t)).await;
    assert_eq!(invited_by(&mut tom, room).await, "cat");
}

/// The row goes by any channel: a holder can pick someone from an anonymous
/// room's roster, and reading the log must not say who that is.
#[tokio::test]
async fn a_summons_row_keeps_a_pseudonym() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    let (mut mia, _) = holder(&state, "mia", CHANNELS).await;
    let (mut cat, _) = register(&state, "cat").await;
    let (mut olga, _) = register(&state, "olga").await;
    let (mut tara, ti) = register(&state, "tara").await;
    let room = create(&mut cat, "room", false).await;
    join(&mut mia, room).await;
    let masks = masked_room(&mut olga).await;
    join(&mut tara, masks).await;

    mia.send(&invite(room, uid_of(&state, ti.id))).await;
    invited_by(&mut tara, room).await;
    let count = |sql: &'static str| {
        let relay = relay.clone();
        async move { crate::accounts::raw(&relay, sql).await.unwrap() }
    };
    assert_eq!(
        count("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_modlog WHERE action = 'summon' AND target IS NULL AND target_name LIKE 'Guest-%'").await,
        1,
    );
    assert_eq!(rows_written(&state).await, 1);
}

/// A relay without accounts has no log, and a token admin still summons.
#[tokio::test]
async fn a_summon_needs_no_accounts() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut root = connect(&state, "root", lo).await; // user 1
    let mut cat = connect(&state, "cat", lo).await; // user 2
    let mut tom = connect(&state, "tom", lo).await; // user 3
    settled(&mut root).await;
    settled(&mut tom).await;
    grant(&state, 1, &["voipc:*"]);
    let room = create(&mut cat, "room", false).await;
    join(&mut root, room).await;
    root.send(&invite(room, 3)).await;
    assert_eq!(invited_by(&mut tom, room).await, "root");
}

// ── Reports ──

const REPORTS: &str = "voipc:reports";

async fn takers_asked(c: &mut Client) -> Vec<ReportTaker> {
    c.send(&ClientMessage::ReportTakersGet).await;
    let m = c
        .expect("ReportTakers", |m| {
            matches!(m, ServerMessage::ReportTakers { .. })
        })
        .await;
    let ServerMessage::ReportTakers { takers } = m else {
        unreachable!()
    };
    takers
}

fn names(takers: &[ReportTaker]) -> Vec<&str> {
    let mut names: Vec<&str> = takers.iter().map(|t| t.name.as_str()).collect();
    names.sort_unstable();
    names
}

/// A sealed copy could be kept for them: they have a log key, as any client has
/// a moment after signing in.
async fn has_log_key(state: &ServerState, id: [u8; 16]) {
    crate::accounts::raw(
        state.accounts.as_ref().unwrap(),
        &format!(
            "INSERT INTO voipc_logkeys (account, logkey, sig, updated_at) VALUES (X'{}', X'00', X'00', 1)",
            hex::encode(id)
        ),
    )
    .await
    .unwrap();
}

/// `c` signs out, and the relay has seen it.
async fn signs_out(state: &ServerState, c: Client, id: [u8; 16]) {
    drop(c);
    for _ in 0..500 {
        if !state.account_sessions.contains_key(&id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("still here");
}

#[tokio::test]
async fn report_takers_are_online_holders_of_the_privilege_and_nobody_else() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ted, ti) = holder(&state, "ted", REPORTS).await;
    let (_star, si) = holder(&state, "star", "voipc:*").await;
    let (_kim, _) = holder(&state, "kim", "voipc:kick").await;
    let (_rob, _) = holder(&state, "rob", "voipc:modlog").await;
    let (_cat, _) = register(&state, "cat").await;
    let (mut asker, _) = register(&state, "asker").await;

    let takers = takers_asked(&mut asker).await;
    assert_eq!(names(&takers), ["star", "ted"]);
    let ted_row = takers.iter().find(|t| t.name == "ted").unwrap();
    assert_eq!(ted_row.user_id, Some(uid_of(&state, ti.id)));
    assert_eq!(ted_row.account, Some(ti.id));
    let star_row = takers.iter().find(|t| t.name == "star").unwrap();
    assert_eq!(star_row.user_id, Some(uid_of(&state, si.id)));

    // A holder is not told to report to themselves
    assert_eq!(names(&takers_asked(&mut ted).await), ["star"]);

    // Taken away, they are gone at the next ask
    give(&state, ti.id, "g-ted", false).await;
    assert_eq!(names(&takers_asked(&mut asker).await), ["star"]);

    // An ask is not a report, and neither is written down
    assert_eq!(rows_written(&state).await, 0);
}

#[tokio::test]
async fn a_token_admin_with_no_account_takes_reports_on_a_relay_without_accounts() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut root = connect(&state, "root", lo).await; // user 1
    let mut cat = connect(&state, "cat", lo).await; // user 2
    settled(&mut root).await;
    settled(&mut cat).await;
    assert_eq!(takers_asked(&mut cat).await, vec![], "the control");
    grant(&state, 1, &["*"]);
    assert_eq!(
        takers_asked(&mut cat).await,
        vec![ReportTaker {
            user_id: Some(1),
            account: None,
            name: "root".into(),
        }]
    );
}

#[tokio::test]
async fn a_group_waiting_for_codes_takes_no_reports() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "takers", None, &[REPORTS]).await;
    let (sam, si) = register(&state, "sam").await;
    let (mut tia, ti) = register(&state, "tia").await;
    totp_on(&mut tia).await;
    give(&state, si.id, "takers", true).await;
    give(&state, ti.id, "takers", true).await;
    has_log_key(&state, si.id).await;
    has_log_key(&state, ti.id).await;
    let (mut asker, _) = register(&state, "asker").await;
    settled(&mut tia).await;

    let online = takers_asked(&mut asker).await;
    assert_eq!(names(&online), ["tia"], "sam has no codes: not here either");

    signs_out(&state, sam, si.id).await;
    signs_out(&state, tia, ti.id).await;
    let away = takers_asked(&mut asker).await;
    assert_eq!(names(&away), ["tia"], "and not while away");
    assert_eq!(away[0].user_id, None);
    assert_eq!(away[0].account, Some(ti.id));
}

/// Left out, neither here nor away, a taker who is online would be known to stand in an
/// anonymous channel: they are named as a lookup names them. Not to someone under a pseudonym
/// themselves, whose roster may show the same id under the taker's.
#[tokio::test]
async fn a_taker_under_a_pseudonym_is_named_as_ever_but_not_to_another_one() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ted, ti) = holder(&state, "ted", REPORTS).await;
    has_log_key(&state, ti.id).await;
    let (mut asker, _) = register(&state, "asker").await;
    assert_eq!(
        names(&takers_asked(&mut asker).await),
        ["ted"],
        "the control"
    );

    let room = masked_room(&mut ted).await;
    settled(&mut ted).await;
    let (real, alias) = state.names_of(uid_of(&state, ti.id)).await;
    assert_eq!(real, "ted");
    assert!(alias.is_some(), "the room gives him one");
    let takers = takers_asked(&mut asker).await;
    assert_eq!(names(&takers), ["ted"], "as before the room");
    assert_eq!(takers[0].user_id, Some(uid_of(&state, ti.id)));
    asker
        .send(&ClientMessage::JoinChannel {
            channel_id: room,
            password: None,
        })
        .await;
    settled(&mut asker).await;
    assert_eq!(
        takers_asked(&mut asker).await,
        vec![],
        "not by id, not by name, and not as someone away"
    );

    // Out of the room: the lobby, as the app's Leave voice does
    ted.send(&ClientMessage::JoinChannel {
        channel_id: 0,
        password: None,
    })
    .await;
    settled(&mut ted).await;
    assert_eq!(names(&takers_asked(&mut asker).await), ["ted"]);
}

/// What a moderator may not do to someone behind a pseudonym is refused without saying why:
/// that they are staff would narrow who it is.
#[tokio::test]
async fn a_refused_step_against_a_pseudonym_does_not_say_that_it_is_staff() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut molly = connect(&state, "molly", lo).await;
    let mut boss = connect(&state, "boss", lo).await;
    let id = |name: &str| *state.username_to_session.get(name).unwrap();
    let boss_id = id("boss");
    grant(
        &state,
        id("molly"),
        &["voipc:kick", "voipc:ban", "voipc:restrict"],
    );
    grant(&state, boss_id, &["*"]);
    settled(&mut molly).await;
    let room = masked_room(&mut boss).await;
    settled(&mut boss).await;
    molly
        .send(&ClientMessage::JoinChannel {
            channel_id: room,
            password: None,
        })
        .await;
    settled(&mut molly).await;
    let kick = ClientMessage::AdminKick {
        user_id: boss_id,
        reason: String::new(),
    };
    let mut told = Vec::new();
    for step in [
        ClientMessage::KickUser {
            channel_id: room,
            user_id: boss_id,
        },
        kick.clone(),
        ClientMessage::AdminBan {
            user_id: boss_id,
            reason: String::new(),
            duration_secs: 60,
            account: false,
        },
        ClientMessage::AdminRestrict {
            user_id: boss_id,
            voice: true,
            text: false,
            duration_secs: 60,
            reason: String::new(),
        },
    ] {
        molly.send(&step).await;
        let m = molly
            .expect("refused", |m| {
                matches!(
                    m,
                    ServerMessage::AdminError { .. } | ServerMessage::ChannelError { .. }
                )
            })
            .await;
        let (ServerMessage::AdminError { reason } | ServerMessage::ChannelError { reason }) = m
        else {
            unreachable!()
        };
        told.push(reason);
    }
    assert_eq!(told, [crate::state::SPARED_UNNAMED; 4]);

    // The control: under their own name the reason is told
    boss.send(&ClientMessage::JoinChannel {
        channel_id: 0,
        password: None,
    })
    .await;
    settled(&mut boss).await;
    molly.send(&kick).await;
    let m = molly
        .expect("refused", |m| matches!(m, ServerMessage::AdminError { .. }))
        .await;
    assert!(
        matches!(&m, ServerMessage::AdminError { reason } if reason.contains("only an admin")),
        "{m:?}"
    );
}

#[tokio::test]
async fn a_reporter_under_a_pseudonym_hears_only_those_online() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (ted, ti) = holder(&state, "ted", REPORTS).await;
    has_log_key(&state, ti.id).await;
    signs_out(&state, ted, ti.id).await;
    let (_una, ui) = holder(&state, "una", REPORTS).await;
    let (mut asker, _) = register(&state, "asker").await;
    assert_eq!(
        names(&takers_asked(&mut asker).await),
        ["ted", "una"],
        "the control"
    );

    masked_room(&mut asker).await;
    settled(&mut asker).await;
    let takers = takers_asked(&mut asker).await;
    assert_eq!(names(&takers), ["una"], "a copy would be refused for him");
    assert_eq!(takers[0].account, Some(ui.id));
}

#[tokio::test]
async fn a_guest_is_told_online_takers_and_never_away_accounts() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (ted, ti) = holder(&state, "ted", REPORTS).await;
    let (_una, _) = holder(&state, "una", REPORTS).await;
    has_log_key(&state, ti.id).await;
    signs_out(&state, ted, ti.id).await;
    let mut guest = connect(&state, "guest#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    settled(&mut guest).await;
    let (mut member, _) = register(&state, "member").await;

    assert_eq!(names(&takers_asked(&mut guest).await), ["una"]);
    assert_eq!(
        names(&takers_asked(&mut member).await),
        ["ted", "una"],
        "the control: an account hears of him"
    );
}

/// Someone away who could not read it, or could never take it, is not offered.
#[tokio::test]
async fn an_away_taker_needs_a_log_key_and_no_ban() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (nokey, ni) = holder(&state, "nokey", REPORTS).await;
    let (banned, bi) = holder(&state, "banned", REPORTS).await;
    let (keyed, ki) = holder(&state, "keyed", REPORTS).await;
    has_log_key(&state, bi.id).await;
    has_log_key(&state, ki.id).await;
    signs_out(&state, nokey, ni.id).await;
    signs_out(&state, banned, bi.id).await;
    signs_out(&state, keyed, ki.id).await;
    let (mut asker, _) = register(&state, "asker").await;
    assert_eq!(names(&takers_asked(&mut asker).await), ["banned", "keyed"]);

    ban_account(&state, bi.id, "banned").await;
    assert_eq!(names(&takers_asked(&mut asker).await), ["keyed"]);
}

#[tokio::test]
async fn a_relay_that_keeps_no_copies_names_nobody_away() {
    let (state, _db) = relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        let relay = s.accounts.as_mut().unwrap();
        std::sync::Arc::get_mut(relay).unwrap().cloud = false;
    })
    .await;
    let (ted, ti) = holder(&state, "ted", REPORTS).await;
    has_log_key(&state, ti.id).await;
    signs_out(&state, ted, ti.id).await;
    let (_una, _) = holder(&state, "una", REPORTS).await;
    let (mut asker, _) = register(&state, "asker").await;
    assert_eq!(names(&takers_asked(&mut asker).await), ["una"]);
}

#[tokio::test]
async fn report_takers_are_capped_and_the_ask_is_rate_limited() {
    let state = admin_state();
    let far = |n: u8| IpAddr::V4(Ipv4Addr::new(10, 0, 0, n));
    let mut asker = connect(&state, "asker", far(1)).await; // user 1
    let mut here = Vec::new();
    for n in 0..(MAX_REPORT_TAKERS as u32 + 2) {
        let mut c = connect(&state, &format!("mod{n}"), far(10 + n as u8)).await;
        settled(&mut c).await;
        here.push(c);
        grant(&state, n + 2, &["*"]);
    }
    settled(&mut asker).await;
    // Over the asks a burst has, which a shuffle gets to show
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..4 {
        let takers = takers_asked(&mut asker).await;
        assert_eq!(takers.len(), MAX_REPORT_TAKERS);
        let mut once: Vec<&str> = names(&takers);
        once.dedup();
        assert_eq!(once.len(), MAX_REPORT_TAKERS, "each of them once");
        seen.extend(takers.iter().map(|t| t.name.clone()));
    }
    asker.send(&ClientMessage::ReportTakersGet).await;
    assert_eq!(
        turned_down(&mut asker).await,
        crate::report::ASKED_TOO_OFTEN
    );
    assert!(
        !news(&mut asker)
            .await
            .iter()
            .any(|m| matches!(m, ServerMessage::ReportTakers { .. })),
        "refused, and no list"
    );
    // Seven people and four asks: the same five each time would be one in thousands
    assert!(
        seen.len() > MAX_REPORT_TAKERS,
        "the load is shared: {seen:?}"
    );
}

#[tokio::test]
async fn those_online_come_first_and_those_away_fill_what_is_left() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "takers", None, &[REPORTS]).await;
    let mut stay = Vec::new();
    for (i, name) in ["on1", "on2", "off1", "off2", "off3", "off4"]
        .iter()
        .enumerate()
    {
        let (mut c, info) = register(&state, name).await;
        totp_on(&mut c).await;
        give(&state, info.id, "takers", true).await;
        has_log_key(&state, info.id).await;
        if i < 2 {
            stay.push(c);
        } else {
            signs_out(&state, c, info.id).await;
        }
    }
    let (mut asker, _) = register(&state, "asker").await;
    let takers = takers_asked(&mut asker).await;
    assert_eq!(takers.len(), MAX_REPORT_TAKERS);
    let mut once = names(&takers);
    once.dedup();
    assert_eq!(
        once.len(),
        MAX_REPORT_TAKERS,
        "nobody here also as away: {takers:?}"
    );
    assert!(
        takers[..2].iter().all(|t| t.user_id.is_some()),
        "{takers:?}"
    );
    assert!(
        takers[2..]
            .iter()
            .all(|t| t.user_id.is_none() && t.account.is_some()),
        "{takers:?}"
    );
}

/// What the plan first had, a mods channel a reporter posts into: every door to
/// it stays shut, and the direct message a report is goes through.
#[tokio::test]
async fn a_stranger_still_cannot_post_into_a_gated_channel_or_hand_it_a_sender_key() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut boss, _, _) = admin_account(&state, "boss").await;
    let (mut mia, mi) = holder(&state, "mia", REPORTS).await;
    let (mut kit, ki) = register(&state, "kit").await;
    let (mut tom, ti) = register(&state, "tom").await;
    give(&state, mi.id, "crew", true).await;
    give(&state, ki.id, "crew", true).await;
    let (m, t) = (uid_of(&state, mi.id), uid_of(&state, ti.id));
    let deck = create(&mut boss, "deck", false).await;
    boss.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: vec!["crew".into()],
                speakers: Vec::new(),
            },
        },
        None,
    ))
    .await;
    boss.expect("Gate", admin_answer).await;
    join(&mut mia, deck).await;
    join(&mut kit, deck).await;
    settled(&mut mia).await;

    tom.send(&ClientMessage::JoinChannel {
        channel_id: deck,
        password: None,
    })
    .await;
    assert!(turned_down(&mut tom).await.contains("does not exist"));
    let key = |target_user_id| ClientMessage::DistributeSenderKey {
        channel_id: deck,
        target_user_id,
        distribution_message: vec![0xAA],
        message_type: 1,
    };
    tom.send(&key(m)).await;
    tom.send(&ClientMessage::SendEncryptedChannelMessage {
        channel_id: deck,
        ciphertext: vec![7],
    })
    .await;
    settled(&mut tom).await;
    let seen = news(&mut mia).await;
    assert!(
        !seen.iter().any(|m| matches!(
            m,
            ServerMessage::SenderKeyReceived { .. }
                | ServerMessage::EncryptedChannelChatMessage { .. }
        )),
        "{seen:?}"
    );

    // The control: those same two from a member do arrive
    kit.send(&key(m)).await;
    mia.expect("the key", |m| {
        matches!(m, ServerMessage::SenderKeyReceived { .. })
    })
    .await;
    kit.send(&ClientMessage::SendEncryptedChannelMessage {
        channel_id: deck,
        ciphertext: vec![7],
    })
    .await;
    mia.expect("the post", |m| {
        matches!(m, ServerMessage::EncryptedChannelChatMessage { .. })
    })
    .await;

    // And tom's report needs none of it: mia is named, and a direct message reaches her
    let takers = takers_asked(&mut tom).await;
    assert_eq!(
        takers.iter().find(|x| x.name == "mia").unwrap().user_id,
        Some(m)
    );
    assert!(!format!("{takers:?}").contains("deck"), "no channel in it");
    tom.send(&ClientMessage::SendEncryptedDirectMessage {
        target_user_id: m,
        ciphertext: vec![1, 2, 3],
        message_type: 2,
    })
    .await;
    mia.expect(
        "the report",
        |x| matches!(x, ServerMessage::EncryptedDirectChatMessage { from_user_id, .. } if *from_user_id == t),
    )
    .await;
}

/// The hourly sweep that takes a removal mark past `modlog_days` drops the copy every connect
/// is told before its join (`at_connect`): the next one reads again, not the kept copy.
#[tokio::test]
async fn the_sweep_that_takes_a_mark_drops_the_copy_connects_are_told() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.clone().unwrap();
    crate::accounts::raw(
        &relay,
        "INSERT INTO voipc_modlog (at, action, actor_name, target_name, since_ms, before_ms) \
         VALUES (1, 'remove_posts', 'mod', 'someone', 1, 2)",
    )
    .await
    .unwrap();
    let marks_told = || async {
        let (tx, mut rx) = voipc_relay_control::control_queue(Arc::new(tokio::sync::Notify::new()));
        crate::accounts::modlog::send_marks(&state, &tx).await;
        drop(tx);
        let mut n = 0;
        while let Some(data) = rx.recv().await {
            let mut buf = BytesMut::from(&data[..]);
            while let Some(payload) = try_decode_frame(&mut buf).unwrap() {
                if let ServerMessage::PostsHidden { marks } = decode_server_msg(&payload).unwrap() {
                    n += marks.len();
                }
            }
        }
        n
    };
    assert_eq!(marks_told().await, 1);
    assert_eq!(crate::accounts::db::modlog::sweep(&relay).await.unwrap(), 1);
    assert_eq!(marks_told().await, 0, "not the copy from before the sweep");
}

/// The list is read again every few minutes: a ban made or lifted while its rows are on their way
/// would be undone by them, until the next reading.
#[tokio::test]
async fn bans_are_made_lifted_and_read_one_at_a_time() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_ivy, ii) = register(&state, "ivy").await;
    let (_joe, ji) = register(&state, "joe").await;
    ban_account(&state, ii.id, "ivy").await;
    let id = crate::bans::list(&state)[0].id;

    let turn = state.ban_turn.lock().await;
    let run = |what: u8| {
        let state = state.clone();
        tokio::spawn(async move {
            match what {
                0 => drop(crate::bans::remove(&state, id).await.unwrap()),
                1 => ban_account(&state, ji.id, "joe").await,
                _ => crate::bans::load(&state).await.unwrap(),
            }
        })
    };
    let all = [run(0), run(1), run(2)];
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(all.iter().all(|t| !t.is_finished()));
    let names = || -> Vec<String> {
        let list = crate::bans::list(&state);
        list.into_iter().map(|b| b.label).collect()
    };
    assert_eq!(names(), ["ivy"], "nothing of theirs so far");
    drop(turn);
    for one in all {
        one.await.unwrap();
    }
    assert_eq!(names(), ["joe"]);
}
