//! A run's life on the relay: its begin, its frames, a take-over, the backup, the end report.

use super::*;

// ── A run ──

#[tokio::test]
async fn only_star_imports() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let full = discord::FINE_SCOPES;
    let holders: [(&str, &[&str]); 3] = [
        ("chan", &["voipc:channels"]),
        ("roly", &["roles:admin", "users:admin", "users:read"]),
        // All an ADMINISTRATOR's twin can ever hold
        ("twin", full),
    ];
    for (name, scopes) in holders {
        let (mut c, info, secret) = holder(&state, name, scopes).await;
        for step in [
            AdminOp::ImportFacts,
            AdminOp::ImportCursors { after: 0 },
            AdminOp::ArchiveWishes { after: None },
            AdminOp::ImportReport { run: 1 },
            AdminOp::PowerWaiting { offset: 0 },
            AdminOp::PowerAnswer {
                id: info.id,
                group: "x".into(),
                grant: true,
            },
            AdminOp::MoveStatus,
            AdminOp::MoveExcluded {
                after: String::new(),
            },
            AdminOp::MoveExclude {
                dc_id: "1".into(),
                on: true,
                erase: true,
            },
            AdminOp::ImportUndoPreview { run: 1 },
            AdminOp::ImportUndo { run: 1 },
            AdminOp::ArchiveDelete {
                target: ArchiveTarget::Author { id: "1".into() },
            },
        ] {
            let r = op(&mut c, step, Some(code(&secret))).await;
            assert!(refusal_of(&r).contains("Only an admin"), "{name}: {r:?}");
        }
        let r = op(&mut c, begin_op(GUILD), Some(code(&secret))).await;
        assert_eq!(refusal_of(&r), "Only an admin may import.", "{name}");
        for step in [
            AdminOp::ImportRoles {
                run: 1,
                roles: vec![],
            },
            AdminOp::ImportMembers {
                run: 1,
                members: vec![],
            },
            AdminOp::ImportBans {
                run: 1,
                bans: vec![],
            },
            AdminOp::ImportCategories {
                run: 1,
                rows: vec![],
            },
            AdminOp::ImportChannels {
                run: 1,
                rows: vec![],
            },
            AdminOp::ImportEmote {
                run: 1,
                dc_id: 1,
                name: "wave".into(),
            },
            AdminOp::ImportThreads {
                run: 1,
                rows: vec![],
            },
            AdminOp::ImportMessages {
                run: 1,
                channel: 1,
                thread: None,
                high: 1,
                rows: vec![],
            },
            AdminOp::ImportEnd {
                run: 1,
                report: "{}".into(),
            },
        ] {
            let r = op(&mut c, step, None).await;
            assert_eq!(frame_refusal(&r), "Only an admin may import.", "{name}");
        }
    }
    assert_eq!(
        count(&state, "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports").await,
        0
    );
    // The control: `*` passes all of these
    let r = op(&mut ann, AdminOp::ImportFacts, None).await;
    assert!(matches!(
        r,
        AccountReply::Admin(AdminReply::ImportFacts { .. })
    ));
    begin(&mut ann, &secret).await;

    // A token admin has no account to ask as
    let mut token = connect(&state, "tok#1234", LO).await;
    token
        .send(&ClientMessage::AdminLogin {
            token: "test-admin-token".into(),
        })
        .await;
    settled(&mut token).await;
    token.send(&admin_op(AdminOp::ImportFacts, None)).await;
    let refused = token
        .expect("refused", |m| {
            matches!(m, ServerMessage::Account(AccountReply::Error { .. }))
        })
        .await;
    assert!(
        format!("{refused:?}").contains("Sign in with an account"),
        "{refused:?}"
    );
}

#[tokio::test]
async fn bulk_without_begin_is_refused() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    for step in [
        AdminOp::ImportRoles {
            run: 1,
            roles: vec![],
        },
        AdminOp::ImportMembers {
            run: 1,
            members: vec![],
        },
        AdminOp::ImportBans {
            run: 1,
            bans: vec![],
        },
        AdminOp::ImportCategories {
            run: 1,
            rows: vec![],
        },
        AdminOp::ImportChannels {
            run: 1,
            rows: vec![],
        },
        AdminOp::ImportEmote {
            run: 1,
            dc_id: 1,
            name: "a".into(),
        },
        AdminOp::ImportThreads {
            run: 1,
            rows: vec![],
        },
        AdminOp::ImportMessages {
            run: 1,
            channel: 1,
            thread: None,
            high: 1,
            rows: vec![],
        },
        AdminOp::ImportEnd {
            run: 1,
            report: "{}".into(),
        },
    ] {
        let r = op(&mut ann, step, None).await;
        assert!(frame_refusal(&r).contains("not open"), "{r:?}");
    }
}

#[tokio::test]
async fn begin_takes_a_code_and_bulk_does_not() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::StepUp)),
        "{r:?}"
    );
    let none = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports";
    assert_eq!(count(&state, none).await, 0, "nothing before the code");
    assert!(modlog(&mut ann).await.is_empty(), "nothing before the code");
    let r = op(&mut ann, begin_op(GUILD), Some("000000".into())).await;
    refusal_of(&r);
    assert_eq!(count(&state, none).await, 0, "nor on a wrong one");

    let run = begin(&mut ann, &secret).await;
    let rows = modlog(&mut ann).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "import");
    assert_eq!(rows[0].actor, "ann");
    assert!(rows[0].detail.contains(GUILD), "{}", rows[0].detail);
    // The frames take none, however long a run takes
    let done = roles(&mut ann, run, vec![]).await;
    assert_eq!(done.made, 0);
}

/// W2-31: a refusal named no step, and an app asking from two places could not tell
/// whose it was. `AdminAsk` numbers every answer, the late `ImportBegun` too.
#[tokio::test]
async fn every_answer_to_a_numbered_ask_carries_its_number() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let numbered = |ask: u32, op: AdminOp, code: Option<String>| {
        ClientMessage::Account(AccountRequest::AdminAsk { ask, op, code })
    };
    async fn next(c: &mut Client) -> (u32, AccountReply) {
        let ServerMessage::Account(AccountReply::Asked { ask, reply }) = c
            .expect("a numbered answer", |m| {
                matches!(m, ServerMessage::Account(AccountReply::Asked { .. }))
            })
            .await
        else {
            unreachable!()
        };
        (ask, voipc_protocol::codec::decode_asked(&reply).unwrap())
    }
    ann.send(&numbered(5, AdminOp::ImportFacts, None)).await;
    let (ask, r) = next(&mut ann).await;
    assert_eq!(ask, 5);
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportFacts { .. })),
        "{r:?}"
    );
    ann.send(&numbered(6, AdminOp::ImportUndo { run: 999 }, None))
        .await;
    let (ask, r) = next(&mut ann).await;
    assert_eq!(ask, 6);
    assert!(
        refusal_of(&r).contains("No such run"),
        "a refusal too: {r:?}"
    );
    // The copy's answer comes later, on its own
    ann.send(&numbered(7, begin_op(GUILD), Some(code(&secret))))
        .await;
    let (ask, r) = next(&mut ann).await;
    assert_eq!(ask, 7);
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
        "{r:?}"
    );
    let (ask, r) = next(&mut ann).await;
    assert_eq!(ask, 7);
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportBegun { .. })),
        "{r:?}"
    );
    // The control: unnumbered, as before 22
    let r = op(&mut ann, AdminOp::ImportFacts, None).await;
    assert!(matches!(
        r,
        AccountReply::Admin(AdminReply::ImportFacts { .. })
    ));
}

#[tokio::test]
async fn a_wrong_run_id_is_refused() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let r = op(
        &mut ann,
        AdminOp::ImportRoles {
            run: run + 1,
            roles: vec![],
        },
        None,
    )
    .await;
    assert!(frame_refusal(&r).contains("not open"));
    assert_eq!(roles(&mut ann, run, vec![]).await.made, 0, "the control");
}

#[tokio::test]
async fn a_second_session_is_refused_while_one_runs() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let (mut zed, _, secret) = admin_account(&state, "zed").await;
    let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
    // Nor by another guild, nor by knowing the run's id
    let r = op(&mut zed, begin_op("42"), Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
    let r = op(&mut zed, AdminOp::ImportRoles { run, roles: vec![] }, None).await;
    assert!(frame_refusal(&r).contains("not open"), "{r:?}");
    // The dry-run says who is on it
    let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
        op(&mut zed, AdminOp::ImportFacts, None).await
    else {
        panic!("no facts")
    };
    assert_eq!(facts.running, Some(run));
    assert_eq!(roles(&mut ann, run, vec![]).await.made, 0, "the control");
}

#[tokio::test]
async fn a_dead_sessions_run_can_be_taken_over() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (ann, _, run) = running(&state).await;
    let ann_sid = state.sessions.iter().next().map(|s| *s.key()).unwrap();
    let (mut zed, _, secret) = admin_account(&state, "zed").await;
    drop(ann);
    for _ in 0..200 {
        if !state.sessions.contains_key(&ann_sid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !state.sessions.contains_key(&ann_sid),
        "ann's connection ended"
    );
    let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
        op(&mut zed, AdminOp::ImportFacts, None).await
    else {
        panic!("no facts")
    };
    assert_eq!(facts.running, None, "nobody is on it now");
    assert_eq!(facts.unfinished, Some((run, GUILD.to_string())));

    let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
    let AccountReply::Admin(AdminReply::ImportBegun {
        run: same,
        resumed: true,
        backup: Some(_),
    }) = r
    else {
        panic!("not taken over: {r:?}")
    };
    assert_eq!(same, run);
    assert_eq!(roles(&mut zed, run, vec![]).await.made, 0);
    assert_eq!(
        count(&state, "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports").await,
        1,
        "no second run"
    );
}

/// W2-6: Stop on the desktop ends only the driver, its session stays connected, and
/// the wire has no word for a stop. The run then held the relay until that session left.
#[tokio::test]
async fn a_run_that_sends_nothing_for_a_while_can_be_taken_over() {
    use crate::accounts::import::RUN_IDLE;
    let quiet_for = |state: &Arc<ServerState>, d: Duration| {
        let state = state.clone();
        async move {
            let mut active = state.import.lock().await;
            let a = active.as_mut().unwrap();
            a.last = std::time::Instant::now().checked_sub(d).unwrap();
        }
    };
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    assert_eq!(roles(&mut ann, run, vec![]).await.made, 0);
    let (mut zed, _, secret) = admin_account(&state, "zed").await;
    // Quiet, but not for long enough: the control
    quiet_for(&state, RUN_IDLE - Duration::from_secs(60)).await;
    let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
    assert!(
        refusal_of(&r).contains("15 minutes"),
        "it says how it ends: {r:?}"
    );
    let r = op(&mut zed, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
    // A frame starts the wait again
    quiet_for(&state, RUN_IDLE + Duration::from_secs(60)).await;
    assert_eq!(roles(&mut ann, run, vec![]).await.made, 0);
    let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("Another admin"), "{r:?}");

    quiet_for(&state, RUN_IDLE + Duration::from_secs(60)).await;
    let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
        op(&mut zed, AdminOp::ImportFacts, None).await
    else {
        panic!("no facts")
    };
    assert_eq!(facts.running, None, "nobody is on it now");
    let r = op(&mut zed, begin_op(GUILD), Some(code(&secret))).await;
    let AccountReply::Admin(AdminReply::ImportBegun {
        run: same,
        resumed: true,
        ..
    }) = r
    else {
        panic!("not taken over: {r:?}")
    };
    assert_eq!(same, run);
    assert_eq!(roles(&mut zed, run, vec![]).await.made, 0);
    // The quiet one's next frame finds its run gone, and its driver stops
    let r = op(&mut ann, AdminOp::ImportRoles { run, roles: vec![] }, None).await;
    assert!(frame_refusal(&r).contains("not open"), "{r:?}");
}

/// W2-26: a run stopped, two newer runs of another server made their copies, and
/// the first one's went. Resumed, it got a copy of what it had done so far, named as
/// one from before it, and that went at once too.
#[tokio::test]
async fn a_run_resumed_after_its_copy_went_keeps_a_new_one_named_for_what_it_is() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, first) = running(&state).await;
    for _ in 2..=3 {
        let asked = op(&mut ann, begin_op("42"), None).await;
        let AccountReply::Admin(AdminReply::ImportBackingUp { run }) = asked else {
            panic!("not backing up: {asked:?}")
        };
        assert_eq!(begun(&mut ann).await.0, run);
        end(&mut ann, run).await;
    }
    let copy = |infix: &str, run: i64| format!("{}{infix}{run}", db.0.display());
    let exists = |p: &str| std::path::Path::new(p).exists();
    assert!(!exists(&copy(".before-import-", first)), "dropped");

    let asked = op(&mut ann, begin_op(GUILD), None).await;
    assert!(
        matches!(asked, AccountReply::Admin(AdminReply::ImportBackingUp { run }) if run == first),
        "{asked:?}"
    );
    let (run, resumed, backup) = begun(&mut ann).await;
    assert_eq!((run, resumed), (first, true));
    let backup = backup.unwrap();
    assert_eq!(backup, copy(".before-resuming-import-", first));
    assert!(exists(&backup), "and it stays");
    assert!(exists(&copy(".before-import-", 3)));
}

#[tokio::test]
async fn a_cut_begins_again_with_a_code_and_no_second_copy() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let copy = format!("{}.before-import-{run}", db.0.display());
    let made = std::fs::metadata(&copy).unwrap().modified().unwrap();
    // The same session asks again: within its ten minutes, the same answer
    let r = op(&mut ann, begin_op(GUILD), None).await;
    let AccountReply::Admin(AdminReply::ImportBegun {
        run: same,
        resumed: true,
        backup,
    }) = r
    else {
        panic!("{r:?}")
    };
    assert_eq!((same, backup.as_deref()), (run, Some(copy.as_str())));
    assert_eq!(std::fs::metadata(&copy).unwrap().modified().unwrap(), made);
    let rows = modlog(&mut ann).await;
    assert_eq!(rows.len(), 2, "each begin says so");
    assert!(rows[0].detail.contains("again"), "{}", rows[0].detail);

    // Only so many copies are kept: one that went is made again, named for what it
    // holds
    std::fs::remove_file(&copy).unwrap();
    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { run: r }) if r == run),
        "{r:?}"
    );
    let again = format!("{}.before-resuming-import-{run}", db.0.display());
    assert_eq!(begun(&mut ann).await, (run, true, Some(again.clone())));
    assert!(std::path::Path::new(&again).exists());

    // Another guild's is a run of its own
    let r = op(&mut ann, begin_op("42"), None).await;
    assert!(matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { run: r }) if r != run));
    begun(&mut ann).await;
}

#[tokio::test]
async fn losing_star_stops_the_next_frame() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let (_zed, _, _) = admin_account(&state, "zed").await;
    assert_eq!(roles(&mut ann, run, vec![]).await.made, 0, "the control");
    let ann_id = account(&state, "ann").await.id.0;
    give(&state, ann_id, "admin", false).await;
    settled(&mut ann).await;
    let r = op(&mut ann, AdminOp::ImportRoles { run, roles: vec![] }, None).await;
    assert_eq!(frame_refusal(&r), "Only an admin may import.");
}

#[tokio::test]
async fn backup_is_private_and_named_by_the_relay_and_two_are_kept() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, first) = running(&state).await;
    let path = |run: i64| format!("{}.before-import-{run}", db.0.display());
    assert!(std::path::Path::new(&path(first)).exists());
    let l4f_accounts::store::Store::Lite(b) = relay_of(&state).store() else {
        panic!("these tests run on SQLite")
    };
    let kept: Option<String> = sqlx::query_scalar("SELECT backup FROM voipc_imports WHERE id = $1")
        .bind(first)
        .fetch_one(&b.0)
        .await
        .unwrap();
    assert_eq!(kept.as_deref(), Some(path(first).as_str()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path(first)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "it holds everything");
    }
    assert!(!std::path::Path::new(&format!("{}.part", path(first))).exists());
    // It is a database, holding what was there
    let copy = l4f_accounts::store::Store::connect(&format!("sqlite://{}", path(first)))
        .await
        .unwrap();
    assert!(copy.user_by_username("ann").await.unwrap().is_some());
    drop(copy);
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path(first)));
    }

    end(&mut ann, first).await;
    let second = op(&mut ann, begin_op(GUILD), None).await;
    let AccountReply::Admin(AdminReply::ImportBackingUp { run: second }) = second else {
        panic!("{second:?}")
    };
    let (_, resumed, backup) = begun(&mut ann).await;
    assert!(!resumed, "the last one was finished");
    assert_eq!(backup.as_deref(), Some(path(second).as_str()));
    end(&mut ann, second).await;
    assert!(std::path::Path::new(&path(first)).exists(), "two are kept");
    let third = op(&mut ann, begin_op(GUILD), None).await;
    let AccountReply::Admin(AdminReply::ImportBackingUp { run: third }) = third else {
        panic!("{third:?}")
    };
    begun(&mut ann).await;
    assert!(!std::path::Path::new(&path(first)).exists(), "and only two");
    assert!(std::path::Path::new(&path(second)).exists());
    assert!(std::path::Path::new(&path(third)).exists());
}

/// The run stays, without its copy, and nothing can be sent in it. The next begin
/// makes the copy it never got.
#[tokio::test]
async fn a_copy_that_fails_refuses_the_run_and_the_next_begin_tries_again() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    // Where the copy starts, so it cannot
    let part = format!("{}.before-import-1.part", db.0.display());
    std::fs::create_dir(&part).unwrap();
    let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::ImportBackingUp { run: 1 })
        ),
        "{r:?}"
    );
    let r = answer(&mut ann).await;
    assert!(refusal_of(&r).contains("could not be copied"), "{r:?}");
    let r = op(
        &mut ann,
        AdminOp::ImportRoles {
            run: 1,
            roles: vec![],
        },
        None,
    )
    .await;
    assert!(frame_refusal(&r).contains("not open"), "{r:?}");

    std::fs::remove_dir(&part).unwrap();
    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::ImportBackingUp { run: 1 })
        ),
        "{r:?}"
    );
    let (run, resumed, backup) = begun(&mut ann).await;
    assert_eq!((run, resumed), (1, true));
    assert!(backup.is_some());
    assert_eq!(roles(&mut ann, run, vec![]).await.made, 0);
}

#[tokio::test]
async fn a_finished_or_undone_run_takes_no_rows() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    end(&mut ann, run).await;
    let again = |run| AdminOp::ImportMembers {
        run,
        members: vec![member(5, "eve", &[])],
    };
    let r = op(&mut ann, again(run), None).await;
    assert!(frame_refusal(&r).contains("not open"), "{r:?}");
    // Whoever holds it: marked undone while it runs
    let r = op(&mut ann, begin_op(GUILD), None).await;
    let AccountReply::Admin(AdminReply::ImportBackingUp { run: next }) = r else {
        panic!("{r:?}")
    };
    begun(&mut ann).await;
    sql(
        &state,
        &format!("UPDATE voipc_imports SET undone_at = 1 WHERE id = {next}"),
    )
    .await;
    let r = op(&mut ann, again(next), None).await;
    assert!(frame_refusal(&r).contains("not open"), "{r:?}");
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn no_modlog_row_no_run() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    sql(&state, "DROP TABLE voipc_modlog").await;
    let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("could not be kept"), "{r:?}");
    assert_eq!(
        count(&state, "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports").await,
        0
    );
}

#[tokio::test]
async fn a_relay_nobody_can_sign_in_to_takes_no_import() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let AccountReply::Admin(AdminReply::ImportFacts { facts }) =
        op(&mut ann, AdminOp::ImportFacts, None).await
    else {
        panic!("no facts")
    };
    assert!(!facts.discord_sign_in);
    let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("Discord application"), "{r:?}");
}

#[tokio::test]
async fn cloud_off_refuses_messages_and_nothing_else() {
    let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| {
        c.accounts.cloud = false;
    })
    .await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let r = op(&mut ann, begin_op(GUILD), Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("cloud = true"), "{r:?}");
    let without = AdminOp::ImportBegin {
        guild_id: GUILD.into(),
        options: ImportOptions {
            messages: false,
            ..all_on()
        },
        backup_taken: false,
    };
    let r = op(&mut ann, without, Some(code(&secret))).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
        "{r:?}"
    );
    begun(&mut ann).await;
}

#[tokio::test]
async fn a_guild_id_is_a_number_that_fits() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    for bad in ["", "abc", "0", "-5", "18446744073709551615", "1 2"] {
        let r = op(&mut ann, begin_op(bad), None).await;
        assert!(refusal_of(&r).contains("not a Discord"), "{bad}: {r:?}");
    }
}

/// What an undo still has to take stays out of a new run's way: the channel would
/// come back under the same key, and its old rows stay.
#[tokio::test]
async fn a_rerun_waits_while_an_undo_clears() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    end(&mut ann, run).await;
    sql(
        &state,
        &format!("UPDATE voipc_imports SET undone_at = 5 WHERE id = {run}"),
    )
    .await;
    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert_eq!(refusal_of(&r), "Still clearing the last undo.");
    // Its archive rows are gone; a channel of it is not
    sql(
        &state,
        &format!(
            "UPDATE voipc_imports SET archive_done_at = 6 WHERE id = {run};
                     INSERT INTO voipc_import_items (kind, dc_id, import_id, local) VALUES (2, 9, {run}, 'c:dc-9')"
        ),
    )
    .await;
    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert_eq!(refusal_of(&r), "Still clearing the last undo.");
    sql(&state, "DELETE FROM voipc_import_items").await;
    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
        "{r:?}"
    );
}

#[tokio::test]
async fn the_facts_say_what_the_dry_run_needs() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let facts = |r: AccountReply| match r {
        AccountReply::Admin(AdminReply::ImportFacts { facts }) => facts,
        other => panic!("{other:?}"),
    };
    let f = facts(op(&mut ann, AdminOp::ImportFacts, None).await);
    assert!(f.backup_here && f.discord_sign_in && f.cloud && f.takes_guests);
    assert!(f.db_bytes.unwrap() > 0);
    assert_eq!(f.registration, Registration::Open);
    assert_eq!(f.public_url, "https://voice.example");
    assert_eq!((f.accounts, f.online), (1, 1));
    assert!(f.channel_list_bytes > 0 && f.channel_list_bytes < f.channel_list_limit);
    assert_eq!(f.max_categories, 200);
    assert_eq!(f.running, None, "ann's own is not in ann's way");
    assert_eq!(f.unfinished, Some((run, GUILD.to_string())));
    assert_eq!(f.last_options, Some(all_on()));

    // A delta starts from the newest run not undone
    end(&mut ann, run).await;
    sql(
        &state,
        "INSERT INTO voipc_imports (guild_id, by_name, started_at, finished_at, undone_at, options, archive_done_at)
                 VALUES (7, 'x', 1, 2, 3, '{\"broken\":1}', 3)",
    )
    .await;
    let f = facts(op(&mut ann, AdminOp::ImportFacts, None).await);
    assert_eq!(f.running, None);
    assert_eq!(f.unfinished, None);
    assert_eq!(f.last_options, Some(all_on()), "not the one undone");
}

#[tokio::test]
async fn the_end_keeps_the_report_and_says_what_came() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Crew", 0), role(12, "Mods", 2)],
    )
    .await;
    members(&mut ann, run, vec![member(1001, "dee", &[11])]).await;
    bans(&mut ann, run, &[2002]).await;
    let refused = |report: String| AdminOp::ImportEnd { run, report };
    let r = op(&mut ann, refused("not json".into()), None).await;
    assert!(frame_refusal(&r).contains("JSON"), "{r:?}");
    let big = format!("\"{}\"", "x".repeat(40 * 1024));
    let r = op(&mut ann, refused(big), None).await;
    assert!(frame_refusal(&r).contains("40 KiB"), "{r:?}");
    // Those left it open
    let r = op(&mut ann, AdminOp::ImportReport { run }, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportReport { ref report, .. }) if report.is_empty()),
        "{r:?}"
    );

    let r = op(&mut ann, refused(r#"{"notes":["kept"]}"#.into()), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportEnded { .. })),
        "{r:?}"
    );
    let r = op(&mut ann, AdminOp::ImportReport { run }, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportReport { ref report, .. }) if report.contains("kept")),
        "{r:?}"
    );
    let r = op(&mut ann, AdminOp::ImportReport { run: run + 9 }, None).await;
    refusal_of(&r);
    let log = modlog(&mut ann).await;
    assert_eq!(log[0].action, "import_done");
    assert_eq!(log[0].detail, "1 accounts, 2 groups, 1 bans");
    // Once
    let r = op(&mut ann, refused("{}".into()), None).await;
    assert!(frame_refusal(&r).contains("not open"), "{r:?}");
}

// ── What the review of the move found ──

#[tokio::test]
async fn a_session_is_not_told_of_its_own_stopped_run_as_someone_elses() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = running(&state).await;
    let facts = |r: AccountReply| match r {
        AccountReply::Admin(AdminReply::ImportFacts { facts }) => facts,
        other => panic!("{other:?}"),
    };
    // A Stop sends no frame: this is all the relay knows of one
    let own = facts(op(&mut ann, AdminOp::ImportFacts, None).await);
    assert_eq!(own.running, None);
    assert_eq!(own.unfinished, Some((run, GUILD.to_string())));
    let (mut zed, _, _) = admin_account(&state, "zed").await;
    let other = facts(op(&mut zed, AdminOp::ImportFacts, None).await);
    assert_eq!(other.running, Some(run), "the control: someone else's");
    // And the relay takes it up
    assert_eq!(begin_again(&mut ann, &secret).await, run);
}

/// As `begin`, of a run that may be there already.
async fn begin_again(c: &mut Client, secret: &[u8]) -> i64 {
    match op(c, begin_op(GUILD), Some(code(secret))).await {
        AccountReply::Admin(AdminReply::ImportBegun { run, .. }) => run,
        AccountReply::Admin(AdminReply::ImportBackingUp { run }) => {
            assert_eq!(begun(c).await.0, run);
            run
        }
        other => panic!("not begun: {other:?}"),
    }
}
