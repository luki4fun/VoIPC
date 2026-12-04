//! The move dashboard: the accounts listed, the status counts, the export.

use super::*;

// ── The dashboard ──

async fn listed(c: &mut Client, search: &str, filter: MoveFilter) -> (u32, Vec<MoveAccount>) {
    let step = AdminOp::MoveAccounts {
        search: search.into(),
        offset: 0,
        filter,
    };
    match op(c, step, None).await {
        AccountReply::Admin(AdminReply::MoveAccounts {
            total,
            rows,
            filter: said,
            ..
        }) => {
            assert_eq!(said, filter);
            (total, rows)
        }
        other => panic!("{other:?}"),
    }
}

fn names_in(rows: &[MoveAccount]) -> Vec<String> {
    let mut names: Vec<String> = rows.iter().map(|r| r.user.name.clone()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn move_accounts_filters_and_blanks_for_a_reader_without_star() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let mut m = moved(&state, &subject).await;
    let (mut reader, _, _) = holder(&state, "reader", &["users:read"]).await;
    let (mut nobody, _) = register(&state, "nobody").await;

    let (total, rows) = listed(&mut m.ann, "", MoveFilter::All).await;
    assert_eq!(total as usize, rows.len());
    assert_eq!(
        names_in(&rows),
        ["ann", "dc-1003", "dee", "eve", "nobody", "reader"]
    );
    let of = |name: &str| rows.iter().find(|r| r.user.name == name).unwrap();
    assert_eq!(of("ann").state, MoveState::NotImported);
    assert_eq!(of("ann").dc_id, "");
    assert!(of("ann").user.totp, "the same as the list of users says");
    assert!(!of("eve").user.totp);
    assert_eq!(
        (of("dee").state, of("dee").dc_id.as_str()),
        (MoveState::Claimed, "1001")
    );
    assert_eq!(
        (of("eve").state, of("eve").dc_id.as_str()),
        (MoveState::Waiting, "1002")
    );
    assert_eq!(
        (of("dc-1003").state, of("dc-1003").dc_id.as_str()),
        (MoveState::Banned, "1003")
    );
    // Only a row nobody opened goes, and it says when
    let soon = l4f_accounts::util::now() + 90 * DAY;
    assert!(
        (soon - of("eve").expires_at).abs() < 60,
        "{}",
        of("eve").expires_at
    );
    assert_eq!((of("dee").expires_at, of("dc-1003").expires_at), (0, 0));

    for (filter, want) in [
        (MoveFilter::Waiting, vec!["eve"]),
        (MoveFilter::Claimed, vec!["dee"]),
        (MoveFilter::Banned, vec!["dc-1003"]),
    ] {
        let (total, rows) = listed(&mut m.ann, "", filter).await;
        assert_eq!(
            (total as usize, names_in(&rows)),
            (want.len(), strings(&want)),
            "{filter:?}"
        );
    }

    // A Discord id is `*`'s, and so is who was banned there: someone who may read the
    // list sees the rest
    let (_, rows) = listed(&mut reader, "", MoveFilter::All).await;
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|r| r.dc_id.is_empty()), "{rows:?}");
    assert_eq!(
        rows.iter().find(|r| r.user.name == "dee").unwrap().state,
        MoveState::Claimed
    );
    // Someone who may not does not
    let step = AdminOp::MoveAccounts {
        search: String::new(),
        offset: 0,
        filter: MoveFilter::All,
    };
    let r = op(&mut nobody, step, None).await;
    assert!(refusal_of(&r).contains("may not"), "{r:?}");

    // What is typed is plain text, and looks only at the name
    let (total, rows) = listed(&mut m.ann, "EV", MoveFilter::All).await;
    assert_eq!((total, names_in(&rows)), (1, strings(&["eve"])));
    assert_eq!(listed(&mut m.ann, "%", MoveFilter::All).await.0, 0);
    assert_eq!(listed(&mut m.ann, "d_e", MoveFilter::All).await.0, 0);
    assert_eq!(listed(&mut m.ann, "d!", MoveFilter::All).await.0, 0);
    // And it comes a page at a time, the total apart
    let step = AdminOp::MoveAccounts {
        search: String::new(),
        offset: 5,
        filter: MoveFilter::All,
    };
    let r = op(&mut m.ann, step, None).await;
    let AccountReply::Admin(AdminReply::MoveAccounts { total, rows, .. }) = r else {
        panic!("{r:?}")
    };
    assert_eq!((total, rows.len()), (6, 1));
}

/// Who was banned on Discord is `*`'s, on every list, and it goes by the mark: someone
/// who chose such a name is listed, and a banned row that kept a real one is not.
#[tokio::test]
async fn the_discord_banned_are_stars_alone() {
    async fn users(c: &mut Client, search: &str) -> (u32, Vec<String>) {
        let step = AdminOp::Users {
            search: search.into(),
            offset: 0,
        };
        match op(c, step, None).await {
            AccountReply::Admin(AdminReply::Users { total, users, .. }) => {
                (total, users.into_iter().map(|u| u.name).collect())
            }
            other => panic!("{other:?}"),
        }
    }
    async fn holding(c: &mut Client, group: &str) -> (u32, Vec<String>) {
        let step = AdminOp::GroupMembers {
            name: group.into(),
            offset: 0,
        };
        match op(c, step, None).await {
            AccountReply::Admin(AdminReply::Members { total, users, .. }) => {
                (total, users.into_iter().map(|u| u.name).collect())
            }
            other => panic!("{other:?}"),
        }
    }
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let mut m = moved(&state, &subject).await;
    let (mut reader, _, _) = holder(&state, "reader", &["users:read"]).await;
    let (mut nobody, _) = register(&state, "nobody").await;
    chose_before(&state, "dc-9").await;
    let banned = account(&state, "dc-1003").await.id;
    let found = |id: AccountId| AdminOp::User { id: id.0 };
    let anyone = AccountId([9; 16]);
    let name = "dc-1003".to_string();

    let (total, rows) = listed(&mut reader, "", MoveFilter::All).await;
    assert_eq!(total as usize, rows.len());
    assert!(!names_in(&rows).contains(&name), "{rows:?}");
    assert_eq!(listed(&mut reader, "dc-1", MoveFilter::All).await.0, 0);
    let (_, rows) = listed(&mut reader, "dc-", MoveFilter::All).await;
    assert_eq!(names_in(&rows), ["dc-9"], "who chose it stays listed");
    let step = AdminOp::MoveAccounts {
        search: String::new(),
        offset: 0,
        filter: MoveFilter::Banned,
    };
    let r = op(&mut reader, step.clone(), None).await;
    assert!(refusal_of(&r).contains("Only an admin"), "{r:?}");

    let (total, names) = users(&mut reader, "").await;
    assert_eq!(total as usize, names.len());
    assert!(!names.contains(&name), "{names:?}");
    assert_eq!(users(&mut reader, "dc-").await.1, ["dc-9"]);
    assert_eq!(users(&mut reader, "dc-1").await.0, 0);

    let (total, names) = holding(&mut reader, "user").await;
    assert_eq!(total as usize, names.len());
    assert!(!names.contains(&name), "{names:?}");
    assert!(names.contains(&"dc-9".to_string()), "{names:?}");

    let hidden = op(&mut reader, found(banned), None).await;
    let random = op(&mut reader, found(anyone), None).await;
    assert_eq!(refusal_of(&hidden), refusal_of(&random));

    // Someone who may read nothing cannot tell the banned from anyone: no new oracle
    let hidden = op(&mut nobody, found(banned), None).await;
    let random = op(&mut nobody, found(anyone), None).await;
    assert_eq!(refusal_of(&hidden), refusal_of(&random));

    // `*` sees it on all four
    let (_, rows) = listed(&mut m.ann, "", MoveFilter::All).await;
    assert!(names_in(&rows).contains(&name), "{rows:?}");
    let r = op(&mut m.ann, step, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::MoveAccounts { .. })),
        "{r:?}"
    );
    assert!(users(&mut m.ann, "").await.1.contains(&name));
    assert!(holding(&mut m.ann, "user").await.1.contains(&name));
    let r = op(&mut m.ann, found(banned), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::User { .. })),
        "{r:?}"
    );

    // By the mark: this row kept a name of its own
    sql(
        &state,
        "UPDATE acct_users SET username = 'kept-name' WHERE username = 'dc-1003'",
    )
    .await;
    assert_eq!(listed(&mut reader, "kept", MoveFilter::All).await.0, 0);
    assert_eq!(users(&mut reader, "kept").await.0, 0);
    assert_eq!(listed(&mut m.ann, "kept", MoveFilter::All).await.0, 1);
}

#[tokio::test]
async fn fifty_accounts_a_page() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let rows = (0..60)
        .map(|i| member(5000 + i, &format!("m{i}"), &[]))
        .collect();
    members(&mut ann, run, rows).await;
    let (total, rows) = listed(&mut ann, "", MoveFilter::Waiting).await;
    assert_eq!((total, rows.len()), (60, 50));
}

#[tokio::test]
async fn the_status_counts() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let mut m = moved(&state, &subject).await;
    left_out(&mut m.ann, "1050", true, false).await;
    let r = op(&mut m.ann, AdminOp::MoveStatus, None).await;
    let AccountReply::Admin(AdminReply::MoveStatus {
        claimed,
        waiting,
        banned,
        power_waiting,
        excluded,
        unclaimed_days,
        runs,
    }) = r
    else {
        panic!("{r:?}")
    };
    assert_eq!(
        (
            claimed,
            waiting,
            banned,
            power_waiting,
            excluded,
            unclaimed_days
        ),
        (1, 1, 1, 1, 1, 90)
    );
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(
        (run.id, run.guild_id.as_str(), run.by.as_str()),
        (m.run, GUILD, "ann")
    );
    assert_eq!((run.accounts, run.groups, run.clearing), (2, 2, false));
    assert!(run.finished_at.is_some() && run.undone_at.is_none());

    // It says while an undo is still clearing, which is why a new run waits: left
    // halfway, with the worker's part done, and then the other way round
    let of = |r: AccountReply| match r {
        AccountReply::Admin(AdminReply::MoveStatus { runs, .. }) => runs,
        other => panic!("{other:?}"),
    };
    let first = op(&mut m.ann, AdminOp::ImportUndo { run: m.run }, None).await;
    assert!(undone(first, &mut UndoneAll::default()), "there is more");
    tidied(&state).await;
    let runs = of(op(&mut m.ann, AdminOp::MoveStatus, None).await);
    assert!(runs[0].undone_at.is_some() && runs[0].clearing, "{runs:?}");
    let q = format!(
        "UPDATE voipc_imports SET archive_done_at = NULL WHERE id = {}",
        m.run
    );
    sql(&state, &q).await;
    undo_all(&mut m.ann, m.run).await;
    let runs = of(op(&mut m.ann, AdminOp::MoveStatus, None).await);
    assert!(runs[0].clearing, "{runs:?}");
    tidied(&state).await;
    let runs = of(op(&mut m.ann, AdminOp::MoveStatus, None).await);
    assert!(runs[0].undone_at.is_some() && !runs[0].clearing, "{runs:?}");

    // An empty relay says nothing, and says it in numbers
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let r = op(&mut ann, AdminOp::MoveStatus, None).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::MoveStatus {
                claimed: 0,
                waiting: 0,
                banned: 0,
                ..
            })
        ),
        "{r:?}"
    );
}

/// A person's export says what the move holds on them, and is silent on someone it holds
/// nothing on. The id is a string: a JS number cannot hold one.
#[tokio::test]
async fn an_accounts_export_says_what_the_move_holds_on_them() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, info, secret) = admin_account(&state, "ann").await;
    let run = begin(&mut ann, &secret).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let export = |id| {
        let relay = state.accounts.clone().unwrap();
        async move { relay.accounts.export(id).await.unwrap() }
    };
    let dee = account(&state, "dee").await.id;
    let said = export(dee).await;
    let held = &said["app"]["discord_member"];
    assert_eq!(held["dc_id"], "1001", "{said}");
    assert_eq!(held["joined_at"], 1_400_000_000);
    assert!(held["imported_at"].as_i64().unwrap() > 0, "{said}");
    assert!(held["claimed_at"].is_null(), "{said}");
    // Who opened it, and when
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let said = export(dee).await;
    assert!(
        said["app"]["discord_member"]["claimed_at"]
            .as_i64()
            .unwrap()
            > 0,
        "{said}"
    );
    // The control: an account the move has nothing on
    let said = export(AccountId(info.id)).await;
    assert!(said["app"].get("identity_key").is_some(), "{said}");
    assert!(said["app"].get("discord_member").is_none(), "{said}");
}
