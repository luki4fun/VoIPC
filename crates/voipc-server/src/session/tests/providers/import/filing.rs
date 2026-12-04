//! The archive rows a run files: messages, threads, cursors, limits.

use super::*;

// ── The archive: what a run files ──

#[tokio::test]
async fn messages_and_threads_need_the_acknowledgement() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let thread = a_thread(90, 601, "t", 1);
    let row = a_row(100, 7, "hi");

    for options in [
        ImportOptions {
            messages: false,
            ..all_on()
        },
        ImportOptions {
            acknowledged: false,
            ..all_on()
        },
    ] {
        // Begun again, which is what a client without the tick would do
        assert_eq!(begin_under(&mut ann, options).await, run);
        let r = op(
            &mut ann,
            messages_op(run, 601, None, 100, vec![row.clone()]),
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("did not say yes"), "{r:?}");
        let r = op(
            &mut ann,
            AdminOp::ImportThreads {
                run,
                rows: vec![thread.clone()],
            },
            None,
        )
        .await;
        assert!(frame_refusal(&r).contains("did not say yes"), "{r:?}");
        assert_eq!(rows_here(&state).await, 0);
    }
    // The control
    assert_eq!(begin_under(&mut ann, all_on()).await, run);
    assert_eq!(threads(&mut ann, run, vec![thread]).await, (1, 0));
    assert_eq!(
        acked(&mut ann, run, 601, None, 100, vec![row]).await,
        (1, 0)
    );
    assert_eq!(rows_here(&state).await, 2);
}

#[tokio::test]
async fn a_bad_id_or_an_oversize_body_refuses_the_frame() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let past = i64::MAX as u64 + 1;
    let good = || a_row(100, 7, "hi");
    let cases = [
        messages_op(run, 0, None, 100, vec![good()]),
        messages_op(run, past, None, 100, vec![good()]),
        messages_op(run, 601, Some(0), 100, vec![good()]),
        messages_op(run, 601, Some(past), 100, vec![good()]),
        messages_op(run, 601, None, 0, vec![good()]),
        messages_op(run, 601, None, past, vec![good()]),
        messages_op(run, 601, None, 100, vec![a_row(0, 7, "hi")]),
        messages_op(run, 601, None, past, vec![a_row(past, 7, "hi")]),
        messages_op(run, 601, None, 100, vec![a_row(100, 0, "hi")]),
        messages_op(run, 601, None, 100, vec![a_row(100, past, "hi")]),
        messages_op(
            run,
            601,
            None,
            100,
            vec![ImportMessage {
                reply_to: Some(past),
                ..good()
            }],
        ),
        messages_op(
            run,
            601,
            None,
            100,
            vec![good(), a_row(101, 7, &"b".repeat(IMPORT_BODY_BYTES + 1))],
        ),
    ];
    for step in cases {
        let r = op(&mut ann, step.clone(), None).await;
        assert!(frame_refusal(&r).contains("cannot be right"), "{step:?}");
    }
    assert_eq!(rows_here(&state).await, 0, "whole, so none of it");
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 0)]);
    for bad in [
        a_thread(0, 601, "t", 0),
        a_thread(past, 601, "t", 0),
        a_thread(90, 0, "t", 0),
        a_thread(90, past, "t", 0),
    ] {
        let step = AdminOp::ImportThreads {
            run,
            rows: vec![bad],
        };
        let r = op(&mut ann, step, None).await;
        assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
    }
    // The control: right at the limit it fits
    let rows = vec![a_row(100, 7, &"b".repeat(IMPORT_BODY_BYTES))];
    assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
}

#[tokio::test]
async fn cloud_off_refuses_a_frame() {
    let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| c.accounts.cloud = false).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let options = ImportOptions {
        messages: false,
        acknowledged: false,
        ..all_on()
    };
    let step = AdminOp::ImportBegin {
        guild_id: GUILD.into(),
        options,
        backup_taken: false,
    };
    let r = op(&mut ann, step, Some(code(&secret))).await;
    let AccountReply::Admin(AdminReply::ImportBackingUp { run }) = r else {
        panic!("{r:?}")
    };
    begun(&mut ann).await;
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    let said = crate::accounts::archive::filing::may_file(&state, relay_of(&state), 601)
        .await
        .unwrap();
    assert!(said.unwrap_err().contains("cloud"), "{said:?}");

    // The control: the same channel, and a server that keeps messages
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    let said = crate::accounts::archive::filing::may_file(&state, relay_of(&state), 601)
        .await
        .unwrap();
    assert_eq!(said, Ok(()));
}

#[tokio::test]
async fn an_upsert_replaces_the_text_and_keeps_its_first_run() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = filing(&state).await;
    let rows = vec![a_row(100, 7, "first words")];
    assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
    end(&mut ann, run).await;
    let run2 = begin(&mut ann, &secret).await;
    assert_ne!(run, run2);
    let mut again = a_row(100, 8, "second words");
    again.author_name = "eve".into();
    again.reply_to = Some(50);
    again.pinned = true;
    again.reactions = vec![ImportReaction {
        emoji: "x".into(),
        count: 2,
    }];
    let newer = a_row(101, 7, "newer");
    let rows = vec![again, newer];
    assert_eq!(acked(&mut ann, run2, 601, None, 101, rows).await, (2, 0));
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.body, "second words");
    assert_eq!((row.author, row.name.as_str()), (Some(8), "eve"));
    assert_eq!((row.reply_to, row.pinned), (Some(50), true));
    assert!(row.reactions.is_some());
    assert_eq!(
        row.import_id, run,
        "undoing a delta leaves what it did not bring"
    );
    assert_eq!(row_at(&state, 601, 0, 101).await.unwrap().import_id, run2);
    // Each run's count, so a preview needs no scan
    let q = format!("SELECT CAST(archive_rows AS BIGINT) FROM voipc_imports WHERE id = {run}");
    assert_eq!(count(&state, &q).await, 1);
    let q = format!("SELECT CAST(archive_rows AS BIGINT) FROM voipc_imports WHERE id = {run2}");
    assert_eq!(count(&state, &q).await, 2);
}

/// The cut that matters: a cursor past what was stored loses it for good.
#[tokio::test]
async fn the_cursor_and_the_rows_land_together() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    // The transaction's last write fails
    sql(
        &state,
        "CREATE TRIGGER stop_it BEFORE UPDATE ON voipc_imports \
                 BEGIN SELECT RAISE(ABORT, 'stopped'); END",
    )
    .await;
    let step = messages_op(run, 601, None, 100, vec![a_row(100, 7, "hi")]);
    let r = op(&mut ann, step.clone(), None).await;
    assert!(frame_refusal(&r).contains("could not keep"), "{r:?}");
    assert_eq!(rows_here(&state).await, 0);
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 0)]);
    // The control: nothing else stopped it
    sql(&state, "DROP TRIGGER stop_it").await;
    let r = op(&mut ann, step, None).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::ImportAcked { stored: 1, .. })
        ),
        "{r:?}"
    );
    assert_eq!(rows_here(&state).await, 1);
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 100)]);
}

#[tokio::test]
async fn a_row_stays_in_its_limits_whatever_the_importer_did() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let wide = "\u{1F389}";
    let mut row = a_row(100, 7, "line one\nline\ttwo\u{0}\u{1}\r");
    row.author_name = format!("a\u{200B}\u{202E}{}", "x".repeat(70));
    row.reply_to = Some(50);
    row.pinned = true;
    row.reactions = (0..25)
        .map(|count| ImportReaction {
            emoji: format!("\u{0}{}", wide.repeat(70)),
            count,
        })
        .collect();
    row.attachments = (0..25)
        .map(|id| ImportAttachment {
            id,
            name: format!("\u{0}{}", wide.repeat(200)),
            bytes: 5,
            mime: "m".repeat(100),
        })
        .collect();
    let plain = a_row(101, 7, "plain");
    let rows = vec![row, plain];
    assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (2, 0));

    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.body, "line one\nline\ttwo", "its lines, and no NUL");
    assert_eq!(row.name, format!("a{}", "x".repeat(63)));
    assert_eq!(
        (row.author, row.reply_to, row.pinned),
        (Some(7), Some(50), true)
    );
    let reactions: Vec<ArchiveReaction> =
        serde_json::from_str(row.reactions.as_deref().unwrap()).unwrap();
    assert_eq!(reactions.len(), 20);
    assert_eq!(reactions[0].emoji, wide.repeat(64));
    assert_eq!(reactions[19].count, 19);
    let files: Vec<ImportAttachment> =
        serde_json::from_str(row.attachments.as_deref().unwrap()).unwrap();
    assert_eq!(files.len(), 20);
    assert_eq!(files[3].name, wide.repeat(128));
    assert_eq!(files[3].mime, "m".repeat(64));
    // Most rows pay nothing for what they do not have
    let plain = row_at(&state, 601, 0, 101).await.unwrap();
    assert_eq!((plain.reactions, plain.attachments), (None, None));
    assert_eq!(plain.thread_name, None);
}

/// A gate opened between runs: what was private on Discord must not land where
/// everyone can read it.
#[tokio::test]
async fn a_private_channel_takes_no_rows_without_a_gate() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let mut staff = a_channel(602, "staff");
    staff.see = ImportGate::Closed;
    assert!(channels(&mut ann, run, vec![staff.clone()])
        .await
        .is_empty());
    assert!(is_private(&state, 602).await);
    let rows = vec![a_row(100, 7, "behind its gate")];
    assert_eq!(acked(&mut ann, run, 602, None, 100, rows).await, (1, 0));

    let (id, ..) = live(&state, 602).await.unwrap();
    let open = ChannelGate::default();
    let step = AdminOp::GateSet {
        channel_id: id,
        gate: open,
    };
    let r = op(&mut ann, step, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );

    let rows = vec![a_row(101, 7, "now open to all")];
    let r = op(&mut ann, messages_op(run, 602, None, 101, rows), None).await;
    let AccountReply::Admin(AdminReply::ImportRefused { reason, channel }) = r else {
        panic!("{r:?}")
    };
    assert_eq!(channel, Some(602), "that channel, and the run goes on");
    assert!(reason.contains("private"), "{reason}");
    assert!(row_at(&state, 602, 0, 101).await.is_none());
    assert_eq!(rows_here(&state).await, 1);
    // A thread's name says as much, so not that either
    let rows = vec![a_thread(90, 602, "their plans", 1)];
    assert_eq!(threads(&mut ann, run, rows).await, (0, 1));
    assert!(row_at(&state, 602, 0, 90).await.is_none());

    // Sent again it is named, and left alone: an import never clears the mark
    let named = channels(&mut ann, run, vec![staff]).await;
    assert_eq!(named.len(), 1, "{named:?}");
    assert!(is_private(&state, 602).await);
    // The control: one that never was private takes rows with no gate at all
    assert!(!is_private(&state, 601).await);
    let rows = vec![a_row(102, 7, "open")];
    assert_eq!(acked(&mut ann, run, 601, None, 102, rows).await, (1, 0));
    // A gate back on, and it takes them again
    let step = AdminOp::GateSet {
        channel_id: id,
        gate: ChannelGate {
            groups: strings(&["admin"]),
            speakers: vec![],
        },
    };
    op(&mut ann, step, None).await;
    let rows = vec![a_row(103, 7, "behind a gate again")];
    assert_eq!(acked(&mut ann, run, 602, None, 103, rows).await, (1, 0));
}

#[tokio::test]
async fn a_deleted_newest_row_does_not_come_back() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = filing(&state).await;
    let rows = vec![a_row(100, 7, "older"), a_row(101, 7, "newest")];
    assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (2, 0));
    sql(&state, "DELETE FROM voipc_archive WHERE dc_id = 101").await;
    wish(&state, 7, 101, 101, true).await;

    let sent = || vec![a_row(100, 7, "older again"), a_row(101, 7, "newest again")];
    assert_eq!(acked(&mut ann, run, 601, None, 101, sent()).await, (1, 1));
    assert!(row_at(&state, 601, 0, 101).await.is_none());
    // The control: its neighbour by the same author took the frame
    let older = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(older.body, "older again");

    // The same through an undo and a run from the start, cursors gone with it
    sql(
        &state,
        "UPDATE voipc_imports SET undone_at = 5, archive_done_at = 5",
    )
    .await;
    sql(&state, "DELETE FROM voipc_import_items").await;
    let run2 = begin(&mut ann, &secret).await;
    assert_ne!(run, run2);
    assert_eq!(acked(&mut ann, run2, 601, None, 101, sent()).await, (1, 1));
    assert!(row_at(&state, 601, 0, 101).await.is_none());
}

/// A hide has no column and no update, so nothing filed can undo it: the row is there,
/// and reading leaves it out.
#[tokio::test]
async fn a_hide_does_not_stop_a_row_arriving() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    wish(&state, 7, 0, i64::MAX, false).await;
    let rows = vec![a_row(100, 7, "hidden, not gone")];
    assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
    assert!(row_at(&state, 601, 0, 100).await.is_some());
    use crate::accounts::db::archive::{verdict, Verdict};
    let wishes = relay_of(&state).wishes();
    assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Hidden);
    assert_eq!(verdict(&wishes, Some(8), 601, 100), Verdict::Shown);
}

/// Someone who asked to be out, and someone merely held while they link an old account
/// or because a ban was lifted: only the first loses their posts.
#[tokio::test]
async fn leaving_out_stops_their_rows_and_holding_does_not() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    sql(
        &state,
        "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES \
                 (3001, FALSE, TRUE, 1), (3002, FALSE, FALSE, 1)",
    )
    .await;
    crate::accounts::db::archive::load(relay_of(&state))
        .await
        .unwrap();
    let rows = vec![
        a_row(100, 3001, "asked to be out"),
        a_row(101, 3002, "held"),
        a_row(102, 3003, "nobody said anything"),
    ];
    assert_eq!(acked(&mut ann, run, 601, None, 102, rows).await, (2, 1));
    assert!(row_at(&state, 601, 0, 100).await.is_none());
    assert!(row_at(&state, 601, 0, 101).await.is_some());
    assert!(row_at(&state, 601, 0, 102).await.is_some());
}

/// At a boot too: what stops a row is read from the database, not kept from before.
#[tokio::test]
async fn what_was_wished_holds_after_a_start() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    sql(
        &state,
        "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES (3001, TRUE, TRUE, 1)",
    )
    .await;
    let q = "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) \
                     VALUES (7, 601, 100, 100, FALSE, 1)";
    sql(&state, q).await;
    let after = super::super::layouts::restart(&db, Vec::new()).await;
    use crate::accounts::db::archive::{verdict, Verdict};
    let wishes = after.accounts.as_ref().unwrap().wishes();
    assert_eq!(verdict(&wishes, Some(3001), 1, 1), Verdict::Erased);
    assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Hidden);
    assert_eq!(verdict(&wishes, Some(7), 601, 101), Verdict::Shown);
}

#[tokio::test]
async fn deleting_an_account_stops_its_rows_at_once() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let rows = vec![a_row(100, 1001, "before"), a_row(101, 1002, "another")];
    assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (2, 0));
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    prove_with_discord(&state, &mut c).await;
    delete_own(&mut c, None).await;
    // Nothing restarted, and nobody asked for the wishes again
    let rows = vec![a_row(110, 1001, "after"), a_row(111, 1002, "another")];
    assert_eq!(acked(&mut ann, run, 601, None, 111, rows).await, (1, 1));
    assert!(row_at(&state, 601, 0, 110).await.is_none());
    assert!(row_at(&state, 601, 0, 111).await.is_some());
}

#[tokio::test]
async fn a_thread_from_a_message_annotates_that_row_whichever_comes_first() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    // The message first
    let rows = vec![a_row(100, 7, "starts it")];
    assert_eq!(acked(&mut ann, run, 601, None, 100, rows).await, (1, 0));
    let rows = vec![a_thread(100, 601, "Talk", 4)];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
    // The thread first
    let rows = vec![a_thread(200, 601, "Later", 2)];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
    let rows = vec![a_row(200, 8, "starts another")];
    assert_eq!(acked(&mut ann, run, 601, None, 200, rows).await, (1, 0));

    for (id, author, body, name, replies) in [
        (100, 7, "starts it", "Talk", 4),
        (200, 8, "starts another", "Later", 2),
    ] {
        let row = row_at(&state, 601, 0, id).await.unwrap();
        assert_eq!(row.author, Some(author));
        assert_eq!(row.body, body);
        assert_eq!(row.thread_name.as_deref(), Some(name));
        assert_eq!(row.replies, replies);
    }
    assert_eq!(rows_here(&state).await, 2, "one row each, not two");
}

/// Only `archive_threads` writes a thread's name and count: a message sent again does
/// not wipe them, and a delta's new count leaves the text.
#[tokio::test]
async fn a_message_upsert_keeps_the_threads_name_and_count() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = vec![a_thread(100, 601, "Talk", 4)];
    threads(&mut ann, run, rows).await;
    let rows = vec![a_row(100, 7, "first")];
    acked(&mut ann, run, 601, None, 100, rows).await;
    let rows = vec![a_row(100, 7, "second")];
    acked(&mut ann, run, 601, None, 100, rows).await;
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.body, "second");
    assert_eq!((row.thread_name.as_deref(), row.replies), (Some("Talk"), 4));

    let rows = vec![a_thread(100, 601, "Talk more", 9)];
    threads(&mut ann, run, rows).await;
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.body, "second");
    assert_eq!(row.author, Some(7));
    assert_eq!(
        (row.thread_name.as_deref(), row.replies),
        (Some("Talk more"), 9)
    );
}

#[tokio::test]
async fn a_thread_with_no_such_message_gets_a_root() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let name = format!("a\u{200B}{}", "\u{1F389}".repeat(150));
    let rows = vec![a_thread(300, 601, &name, 7)];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
    let row = row_at(&state, 601, 0, 300).await.unwrap();
    assert_eq!(row.author, None);
    assert_eq!((row.name.as_str(), row.body.as_str()), ("", ""));
    let want = format!("a{}", "\u{1F389}".repeat(99));
    assert_eq!(row.thread_name.as_deref(), Some(want.as_str()));
    assert_eq!((row.replies, row.import_id), (7, run));
}

/// A forum post's first message has the thread's id (topics/threads).
#[tokio::test]
async fn a_first_message_with_the_threads_id_is_the_root_and_not_filed_twice() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = vec![a_thread(400, 601, "A post", 1)];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
    let rows = vec![a_row(400, 7, "the post"), a_row(401, 8, "a reply")];
    assert_eq!(
        acked(&mut ann, run, 601, Some(400), 401, rows).await,
        (2, 0)
    );
    let root = row_at(&state, 601, 0, 400).await.unwrap();
    assert_eq!(root.body, "the post");
    assert_eq!(root.thread_name.as_deref(), Some("A post"));
    assert!(row_at(&state, 601, 400, 400).await.is_none(), "not twice");
    assert_eq!(row_at(&state, 601, 400, 401).await.unwrap().body, "a reply");
    // The thread's own cursor, not its channel's
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(400, 401), (601, 0)]);
}

/// Threads of many channels share a frame: one that may not file loses only its own.
#[tokio::test]
async fn threads_of_a_channel_that_may_not_take_them_are_skipped() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    wish(&state, 0, 95, 95, true).await;
    let rows = vec![
        a_thread(90, 601, "fine", 1),
        a_thread(91, 999, "no such channel", 1),
        a_thread(92, 999, "nor this", 1),
        a_thread(95, 601, "someone had this removed", 1),
    ];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 3));
    assert!(row_at(&state, 601, 0, 90).await.is_some());
    let wished = row_at(&state, 601, 0, 95).await.unwrap();
    assert_eq!(wished.thread_name.as_deref(), Some("Thread"));
    assert_eq!(rows_here(&state).await, 2, "only those two");
}
