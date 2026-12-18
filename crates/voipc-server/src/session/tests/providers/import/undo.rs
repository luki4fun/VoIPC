//! Undoing a run.

use super::*;

// ── Undoing a run ──

#[tokio::test]
async fn undo_removes_unclaimed_and_groups_and_keeps_claimed() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let mut m = moved(&state, &subject).await;
    let dee_id = account(&state, "dee").await.id;
    let sid = sid_of(&state, dee_id.0);
    let in_lounge = lounge(&state).await;
    enter(&mut m.dee, in_lounge).await;
    assert!(state
        .sessions
        .get(&sid)
        .unwrap()
        .account
        .as_ref()
        .unwrap()
        .standing
        .groups
        .contains(&"crew".to_string()));

    let all = undo_all(&mut m.ann, m.run).await;
    assert_eq!(
        (
            all.accounts,
            all.kept_claimed,
            all.groups,
            all.channels,
            all.archive_rows
        ),
        (2, 1, 2, 2, 3),
        "{all:?}"
    );
    assert!(all.groups_kept.is_empty(), "{all:?}");
    // Someone who came keeps their account, and told what they hold now
    account(&state, "dee").await;
    let held = groups_of(&state, "dee").await;
    assert!(!held.contains(&"crew".to_string()), "{held:?}");
    assert!(!state
        .sessions
        .get(&sid)
        .unwrap()
        .account
        .as_ref()
        .unwrap()
        .standing
        .groups
        .contains(&"crew".to_string()));
    // Nobody else's is left
    for name in ["eve", "dc-1003"] {
        assert_eq!(count(&state, &exists(name)).await, 0, "{name}");
    }
    for g in ["crew", "mods", "mods-power"] {
        assert!(
            relay_of(&state)
                .store()
                .role_by_name(g)
                .await
                .unwrap()
                .is_none(),
            "{g}"
        );
    }
    assert!(live(&state, 601).await.is_none() && live(&state, 602).await.is_none());
    assert!(state.layout.read().await.categories.is_empty());
    for table in [
        "voipc_import_groups",
        "voipc_power_waiting",
        "voipc_import_items",
        "voipc_import_cursors",
        "voipc_channels",
        "voipc_gates",
    ] {
        let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {table}");
        assert_eq!(count(&state, &q).await, 0, "{table}");
    }
    // Of the marks, only whoever opened theirs
    let marks = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_placeholders";
    assert_eq!(count(&state, marks).await, 1);
    assert!(marked(&state, 1001).await);
    assert!(relay_of(&state).imported_groups.is_empty());
    // Their sitting in the channel ended with it
    let told = m.dee.expect("the channel's end", |msg| {
        matches!(msg, ServerMessage::ChannelDeleted { channel_id } if *channel_id == in_lounge)
    });
    told.await;
    // The worker's part: rows and a mark
    assert_eq!(rows_here(&state).await, 3, "not taken in the read loop");
    assert!(kicked(relay_of(&state)));
    let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE id = {} AND archive_done_at IS NOT NULL", m.run);
    assert_eq!(count(&state, &q).await, 0);
    assert_eq!(tidied(&state).await, 3);
    assert_eq!(count(&state, &q).await, 1);
    // The log says it once, naming nobody
    let rows = modlog(&mut m.ann).await;
    let row = rows.iter().find(|r| r.action == "import_undo").unwrap();
    assert_eq!(row.detail, format!("run {}", m.run));
    assert_eq!(row.target, "");
    assert_eq!(rows.iter().filter(|r| r.action == "import_undo").count(), 1);
    // Nothing was asked to be erased
    assert_eq!(excluded_rows(&state).await, 0);
    let secret = m.secret.clone();
    let run2 = begin(&mut m.ann, &secret).await;
    assert_ne!(run2, m.run);
}

#[tokio::test]
async fn undo_keeps_a_group_another_channel_gates_by_and_names_it() {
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
    assert_eq!(
        all.groups, 1,
        "mods goes, and it was the only other plain one"
    );
    assert!(relay_of(&state)
        .store()
        .role_by_name("crew")
        .await
        .unwrap()
        .is_some());
    assert!(relay_of(&state)
        .store()
        .role_by_name("mods")
        .await
        .unwrap()
        .is_none());
    // A new run takes it up, and does not make a second beside what the gate names
    tidied(&state).await;
    let secret = m.secret.clone();
    let run = begin(&mut m.ann, &secret).await;
    let done = roles(&mut m.ann, run, vec![role(11, "Crew", 0)]).await;
    assert_eq!((done.made, done.updated), (0, 1));
    assert_eq!(
        relay_of(&state).zero_group_of(11).await.unwrap().as_deref(),
        Some("crew")
    );
}

/// Each call does a bounded piece, and the log has one row.
#[tokio::test]
async fn undo_comes_in_pieces() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let many: Vec<ImportChannel> = (0..17)
        .map(|i| a_channel(2000 + i, &format!("c{i}")))
        .collect();
    assert!(channels(&mut ann, run, many).await.is_empty());
    for chunk in (0..501u64).collect::<Vec<_>>().chunks(200) {
        let rows = chunk
            .iter()
            .map(|i| member(5000 + i, &format!("m{i}"), &[]))
            .collect();
        let done = members(&mut ann, run, rows).await;
        assert_eq!(done.made as usize, chunk.len());
    }
    end(&mut ann, run).await;
    let step = |c| AdminOp::ImportUndo { run: c };

    let mut all = UndoneAll::default();
    assert!(undone(op(&mut ann, step(run), None).await, &mut all));
    assert_eq!((all.channels, all.accounts), (16, 0), "{all:?}");
    // Marked on the first call: nothing resumes from it, whatever happens next
    assert!(cursors_after(&mut ann, 0).await.0.is_empty());
    assert!(undone(op(&mut ann, step(run), None).await, &mut all));
    assert_eq!((all.channels, all.accounts), (17, 0), "{all:?}");
    assert!(undone(op(&mut ann, step(run), None).await, &mut all));
    assert_eq!(all.accounts, 500, "{all:?}");
    assert!(undone(op(&mut ann, step(run), None).await, &mut all));
    assert_eq!(all.accounts, 501, "{all:?}");
    assert!(!undone(op(&mut ann, step(run), None).await, &mut all));
    assert_eq!(all.calls, 5);
    let rows = modlog(&mut ann).await;
    assert_eq!(rows.iter().filter(|r| r.action == "import_undo").count(), 1);

    // Twice is harmless: nothing more goes, and no second row
    let again = undo_all(&mut ann, run).await;
    assert_eq!(
        again,
        UndoneAll {
            calls: 1,
            ..Default::default()
        }
    );
    let rows = modlog(&mut ann).await;
    assert_eq!(rows.iter().filter(|r| r.action == "import_undo").count(), 1);
}

/// The code is asked on any call without a fresh one, and each call asks for `*`.
#[tokio::test]
async fn undo_takes_a_code_and_the_preview_does_not() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
    end(&mut ann, run).await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let r = op(&mut boss, AdminOp::ImportUndoPreview { run }, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportUndoPreview { .. })),
        "{r:?}"
    );
    let r = op(&mut boss, AdminOp::ImportUndo { run }, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::StepUp)),
        "{r:?}"
    );
    let q = format!(
        "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_imports WHERE id = {run} AND undone_at IS NULL"
    );
    assert_eq!(count(&state, &q).await, 1, "nothing was marked");
    let r = op(&mut boss, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportUndone { .. })),
        "{r:?}"
    );
    assert_eq!(count(&state, &q).await, 0);
}

#[tokio::test]
async fn undo_keeps_an_in_app_ban() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(
        &mut ann,
        run,
        vec![member(1001, "dee", &[]), member(1002, "eve", &[])],
    )
    .await;
    end(&mut ann, run).await;
    let dee = account(&state, "dee").await.id;
    crate::bans::add(
        &state,
        crate::bans::Target::Account(dee.0),
        "dee",
        "selling pills",
        "someone",
        None,
    )
    .await
    .unwrap();
    let all = undo_all(&mut ann, run).await;
    assert_eq!(all.accounts, 1, "{all:?}");
    account(&state, "dee").await;
    assert_eq!(count(&state, &exists("eve")).await, 0);
    let bans_left = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_bans";
    assert_eq!(
        count(&state, bans_left).await,
        1,
        "the ban cascades with the account"
    );
}

#[tokio::test]
async fn an_older_run_waits_for_the_newer_undo() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = filing(&state).await;
    end(&mut ann, run).await;
    let run2 = begin(&mut ann, &secret).await;
    let r = op(&mut ann, AdminOp::ImportUndo { run }, None).await;
    assert!(refusal_of(&r).contains("later run"), "{r:?}");
    let r = op(&mut ann, AdminOp::ImportUndoPreview { run }, None).await;
    let AccountReply::Admin(AdminReply::ImportUndoPreview { counts, .. }) = r else {
        panic!("{r:?}")
    };
    assert_eq!(counts.later_runs, 1);
    undo_all(&mut ann, run2).await;
    // Its session's run went with it
    assert!(state.import.lock().await.is_none());
    let all = undo_all(&mut ann, run).await;
    assert_eq!(all.channels, 1);
    let r = op(&mut ann, AdminOp::ImportUndo { run: 999 }, None).await;
    assert!(refusal_of(&r).contains("No such run"), "{r:?}");
}

#[tokio::test]
async fn a_run_someone_else_is_on_is_not_undone_under_them() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let r = op(&mut boss, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
    assert!(refusal_of(&r).contains("Another admin"), "{r:?}");
    // Theirs goes on
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    // Gone, or done with it, it is free
    drop(ann);
    tokio::time::timeout(HANG, async {
        while state.sessions.len() > 1 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let r = op(&mut boss, AdminOp::ImportUndo { run }, Some(code(&secret))).await;
    let mut all = UndoneAll::default();
    assert!(undone(r, &mut all));
    assert_eq!(all.channels, 1);
}

#[tokio::test]
async fn undo_of_a_delta_lowers_the_cursor_and_takes_that_runs_rows() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = filing(&state).await;
    acked(
        &mut ann,
        run,
        601,
        None,
        100,
        text_rows(&[(100, 7, "first")]),
    )
    .await;
    end(&mut ann, run).await;

    let run2 = begin(&mut ann, &secret).await;
    assert!(channels(&mut ann, run2, vec![a_channel(602, "newer")])
        .await
        .is_empty());
    let rows = text_rows(&[(100, 7, "first, sent again"), (200, 7, "second")]);
    acked(&mut ann, run2, 601, None, 200, rows).await;
    acked(
        &mut ann,
        run2,
        602,
        None,
        300,
        text_rows(&[(300, 7, "in newer")]),
    )
    .await;
    end(&mut ann, run2).await;
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 200), (602, 300)]);

    let all = undo_all(&mut ann, run2).await;
    assert_eq!((all.channels, all.archive_rows), (1, 3), "{all:?}");
    // At once, whatever the worker has done
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(601, 100)]);
    let gone = tidied(&state).await;
    assert_eq!(gone, 2, "its own row, and the new channel's");
    assert_eq!(rows_here(&state).await, 1);
    // It stays the first run's, as sent again
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(
        (row.body.as_str(), row.import_id),
        ("first, sent again", run)
    );
    assert!(
        live(&state, 601).await.is_some(),
        "and its channel is the first run's too"
    );

    // The next one undoes the first: a stored count, and all of it gone
    let all = undo_all(&mut ann, run).await;
    assert_eq!(all.channels, 1);
    assert_eq!(tidied(&state).await, 1);
    assert_eq!(rows_here(&state).await, 0);
}

/// Undo, and go again at once without the tick: the channel would be back under the
/// same key with the old rows in it, and they would stay. So the new run waits.
#[tokio::test]
async fn a_rerun_waits_for_the_undo_and_old_private_rows_are_gone() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    let private = || ImportChannel {
        see: ImportGate::Roles(vec![11]),
        ..a_channel(602, "staff")
    };
    assert!(channels(&mut ann, run, vec![private()]).await.is_empty());
    acked(
        &mut ann,
        run,
        602,
        None,
        100,
        text_rows(&[(100, 7, "ticked, then not")]),
    )
    .await;
    end(&mut ann, run).await;
    undo_all(&mut ann, run).await;
    assert_eq!(rows_here(&state).await, 1);

    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert_eq!(refusal_of(&r), "Still clearing the last undo.");
    assert_eq!(tidied(&state).await, 1);
    let options = ImportOptions {
        messages: false,
        acknowledged: false,
        ..all_on()
    };
    let run2 = begin_under(&mut ann, options).await;
    roles(&mut ann, run2, vec![role(11, "Crew", 0)]).await;
    assert!(channels(&mut ann, run2, vec![private()]).await.is_empty());
    assert_eq!(rows_here(&state).await, 0);
}

/// Empty or not, its mark is written, or a new run would wait for ever.
#[tokio::test]
async fn an_undo_with_no_rows_still_clears() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    end(&mut ann, run).await;
    undo_all(&mut ann, run).await;
    assert_eq!(rows_here(&state).await, 0);
    tidied(&state).await;
    let r = op(&mut ann, begin_op(GUILD), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ImportBackingUp { .. })),
        "{r:?}"
    );
}

#[tokio::test]
async fn the_undo_preview_reads_a_count_and_not_every_row() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let mut m = moved(&state, &subject).await;
    let q = "INSERT INTO voipc_log (conv, seq, sender, epoch, server_at, keep_until, ct)
                 SELECT 'c:dc-601', 1, id, 1, 1, 9999999999999, x'00' FROM acct_users LIMIT 1";
    sql(&state, q).await;
    // Someone's own deletion since: the stored count reads a little high
    sql(&state, "DELETE FROM voipc_archive WHERE dc_id = 100").await;
    let r = op(&mut m.ann, AdminOp::ImportUndoPreview { run: m.run }, None).await;
    let AccountReply::Admin(AdminReply::ImportUndoPreview { counts, run }) = r else {
        panic!("{r:?}")
    };
    assert_eq!(run, m.run);
    assert_eq!(
        counts,
        ImportUndoCounts {
            channels: 2,
            live_posts: 1,
            groups: 2,
            placeholders: 2,
            claimed_kept: 1,
            archive_rows: 3,
            emotes: 1,
            later_runs: 0,
        }
    );
    let r = op(&mut m.ann, AdminOp::ImportUndoPreview { run: 999 }, None).await;
    assert!(refusal_of(&r).contains("No such run"), "{r:?}");
}

/// Someone's word outlives what it was about.
#[tokio::test]
async fn a_hide_outlives_an_undo_and_a_new_import() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = filing(&state).await;
    let rows = text_rows(&[(100, 7, "bea's"), (101, 7, "she deleted this")]);
    acked(&mut ann, run, 601, None, 101, rows).await;
    end(&mut ann, run).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
    mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 101)).await;

    undo_all(&mut ann, run).await;
    tidied(&state).await;
    assert_eq!(rows_here(&state).await, 0);
    let run2 = begin(&mut ann, &secret).await;
    assert!(channels(&mut ann, run2, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    let rows = text_rows(&[(100, 7, "bea's"), (101, 7, "she deleted this")]);
    assert_eq!(acked(&mut ann, run2, 601, None, 101, rows).await, (1, 1));

    let id = lounge(&state).await;
    enter(&mut bea, id).await;
    let mut cal = standing(&state, "cal", 500, id).await;
    assert!(reads(&mut cal, id).await.is_empty());
    let (rows, _) = page(&mut bea, id, "").await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].hidden, "{rows:?}");
}

fn with_emotes(state: &mut Arc<ServerState>, names: &[&str]) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let dir = std::env::temp_dir().join(format!(
        "voipc-emotes-undo-{}",
        hex::encode(rand::random::<[u8; 8]>())
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let png = b"\x89PNG\r\n\x1a\nthe relay never decodes this";
    let hash = hex::encode(Sha256::digest(png));
    std::fs::write(dir.join(&hash), png).unwrap();
    let emotes: Vec<_> = names
        .iter()
        .map(|n| serde_json::json!({"name": n, "hash": hash, "sticker": false, "w": 64, "h": 64}))
        .collect();
    let manifest = serde_json::json!({"stickers": false, "emotes": emotes});
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    let cfg = crate::config::EmotesConfig {
        dir: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    Arc::get_mut(state).unwrap().emotes =
        Some(Arc::new(crate::emotes::EmoteStore::open(&cfg).unwrap()));
    dir
}

fn emote_names(state: &ServerState) -> Vec<String> {
    let ServerMessage::EmoteList { emotes, .. } = state.emotes.as_ref().unwrap().list() else {
        unreachable!()
    };
    let mut names: Vec<String> = emotes.into_iter().map(|e| e.name).collect();
    names.sort();
    names
}

/// An undo goes by the ledger's names, so those follow what is done by hand.
#[tokio::test]
async fn an_undo_takes_its_emotes_and_not_one_added_by_hand_under_that_name() {
    let (mut state, _db, _) = relay(RegistrationMode::Open).await;
    let dir = with_emotes(&mut state, &["wave", "hey", "keep", "plain"]);
    let (mut ann, _, run) = running(&state).await;
    for (dc_id, name) in [(701, "wave"), (702, "hey"), (703, "plain"), (704, "never")] {
        let step = AdminOp::ImportEmote {
            run,
            dc_id,
            name: name.into(),
        };
        op(&mut ann, step, None).await;
    }
    end(&mut ann, run).await;

    let keep_hash = {
        let ServerMessage::EmoteList { emotes, .. } = state.emotes.as_ref().unwrap().list() else {
            unreachable!()
        };
        emotes[0].clone()
    };
    ann.send(&ClientMessage::EmoteRemove {
        names: strings(&["wave"]),
    })
    .await;
    heard(&mut ann).await;
    ann.send(&ClientMessage::EmoteAdd {
        emote: Emote {
            name: "wave".into(),
            ..keep_hash
        },
    })
    .await;
    heard(&mut ann).await;
    ann.send(&ClientMessage::EmoteRename {
        from: "hey".into(),
        to: "hello".into(),
    })
    .await;
    heard(&mut ann).await;
    assert_eq!(emote_names(&state), ["hello", "keep", "plain", "wave"]);

    let all = undo_all(&mut ann, run).await;
    assert_eq!(all.emotes, 2, "{all:?}");
    assert_eq!(emote_names(&state), ["keep", "wave"]);
    let _ = std::fs::remove_dir_all(dir);
}

// ── What the review of the move found ──

#[tokio::test]
async fn undoing_a_delta_undoes_the_bans_it_turned_waiting_rows_into() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, first) = running(&state).await;
    let rows = vec![member(1001, "waits", &[]), member(1002, "stays", &[])];
    members(&mut ann, first, rows).await;
    end(&mut ann, first).await;
    let delta = begin(&mut ann, &secret).await;
    assert_eq!(bans(&mut ann, delta, &[1001]).await, (0, 1, vec![]));
    end(&mut ann, delta).await;

    let got = op(&mut ann, AdminOp::ImportUndoPreview { run: delta }, None).await;
    let AccountReply::Admin(AdminReply::ImportUndoPreview { counts, .. }) = got else {
        panic!("{got:?}")
    };
    assert_eq!(counts.placeholders, 1, "the dialog says so");
    let all = undo_all(&mut ann, delta).await;
    assert_eq!(all.accounts, 1);
    assert!(relay_of(&state)
        .store()
        .user_by_username("dc-1001")
        .await
        .unwrap()
        .is_none());
    // The first run's stay: the control
    account(&state, "stays").await;
    tidied(&state).await;

    // The next import makes them again
    let next = begin(&mut ann, &secret).await;
    let done = members(&mut ann, next, vec![member(1001, "waits", &[])]).await;
    assert_eq!(done.made, 1, "{done:?}");
    let again = account(&state, "waits").await;
    assert_eq!(again.status, l4f_accounts::model::UserStatus::Active);
}
