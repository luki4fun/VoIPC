//! Someone's wishes over their own imported rows: hide, delete, take a thread title back.

use super::*;

// ── Someone's own rows ──

#[tokio::test]
async fn only_the_author_gets_a_hidden_row() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[(100, 7, "bea's"), (101, 8, "another's")]);
    acked(&mut ann, run, 601, None, 101, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let mut cal = standing(&state, "cal", 500, id).await;
    enter(&mut ann, id).await;

    let (rows, _) = page(&mut bea, id, "").await;
    let got: Vec<_> = rows.iter().map(|r| (r.body.as_str(), r.mine)).collect();
    assert_eq!(got, [("another's", false), ("bea's", true)]);
    let done = mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
    assert_eq!(done, 1);

    assert_eq!(reads(&mut cal, id).await, ["another's"]);
    assert_eq!(reads(&mut ann, id).await, ["another's"], "not `*` either");
    let (rows, _) = page(&mut bea, id, "").await;
    assert!(rows[1].hidden && rows[1].mine, "{rows:?}");
    assert_eq!(rows_here(&state).await, 2, "hidden, not gone");
    assert_eq!(tidied(&state).await, 0, "and the worker leaves it");

    mine_done(&mut bea, ArchiveAction::Show, one_row(id, 100)).await;
    assert_eq!(reads(&mut cal, id).await, ["another's", "bea's"]);
}

#[tokio::test]
async fn a_hide_never_softens_a_delete() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "bea's")]).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await;
    mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
    mine_done(&mut bea, ArchiveAction::Show, one_row(id, 100)).await;
    assert!(reads(&mut bea, id).await.is_empty(), "gone for her as well");
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes WHERE erase = TRUE";
    assert_eq!(count(&state, q).await, 1);
}

#[tokio::test]
async fn a_delete_stops_at_once_before_the_worker_runs_and_tidy_takes_the_rows() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[(100, 7, "needle bea's"), (101, 8, "needle another's")]);
    acked(&mut ann, run, 601, None, 101, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let mut cal = standing(&state, "cal", 500, id).await;
    assert!(!kicked(relay_of(&state)), "no kick yet");
    let n = mine_done(&mut bea, ArchiveAction::Count, ArchiveScope::Everything).await;
    assert_eq!(n, 1);
    assert!(
        !kicked(relay_of(&state)),
        "a count asks nothing of the worker"
    );
    let n = mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await;
    assert_eq!(n, 1);
    assert!(kicked(relay_of(&state)), "the worker is told");

    // Nobody has run the worker
    assert_eq!(rows_here(&state).await, 2);
    assert_eq!(reads(&mut cal, id).await, ["needle another's"]);
    assert_eq!(found(&mut cal, id, "needle").await, ["needle another's"]);

    assert_eq!(tidied(&state).await, 1);
    assert_eq!(rows_here(&state).await, 1);
    assert!(row_at(&state, 601, 0, 100).await.is_none());
    assert!(row_at(&state, 601, 0, 101).await.is_some());
}

/// The count a person reads straight after "Delete all": the worker has not been yet.
#[tokio::test]
async fn a_count_reads_none_after_delete_all_before_the_worker_runs() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[(100, 7, "bea's"), (101, 7, "bea's too"), (102, 8, "cal's")]);
    acked(&mut ann, run, 601, None, 102, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let mut cal = standing(&state, "cal", 8, id).await;
    let count_of =
        async |c: &mut Client| mine_done(c, ArchiveAction::Count, ArchiveScope::Everything).await;
    assert_eq!(count_of(&mut bea).await, 2);

    // Neither a hide of all of it nor one row's delete empties the count
    mine_done(&mut bea, ArchiveAction::Hide, ArchiveScope::Everything).await;
    assert_eq!(count_of(&mut bea).await, 2);
    mine_done(&mut bea, ArchiveAction::Show, ArchiveScope::Everything).await;
    mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await;
    assert_eq!(rows_here(&state).await, 3, "the worker has not been");
    assert_eq!(count_of(&mut bea).await, 2);

    assert_eq!(
        mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await,
        2,
        "what it covers, for the toast"
    );
    assert_eq!(rows_here(&state).await, 3, "the worker has not been");
    assert_eq!(count_of(&mut bea).await, 0);
    // The control: the same table, by someone else
    assert_eq!(count_of(&mut cal).await, 1);
    assert_eq!(tidied(&state).await, 2);
    assert_eq!(count_of(&mut bea).await, 0);
}

/// Stopped in its third batch: two have gone for good, so each is its own transaction,
/// and the next pass takes the rest.
#[tokio::test]
async fn a_worker_stopped_midway_finishes_next_time() {
    use crate::accounts::archive::worker::tidy;
    use crate::accounts::db::archive::BATCH;
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    let n = 2 * BATCH + 100;
    seed(&state, 601, 0, 1000, n, 7).await;
    seed(&state, 601, 0, 1000 + n, 3, 8).await;
    wish(&state, 7, 0, i64::MAX, true).await;
    let stop = format!(
        "CREATE TRIGGER stop_it BEFORE DELETE ON voipc_archive WHEN OLD.dc_id = {}
                 BEGIN SELECT RAISE(ABORT, 'stopped'); END",
        1000 + n - 1
    );
    sql(&state, &stop).await;
    assert!(tidy(&state, relay_of(&state)).await.is_err());
    assert_eq!(rows_here(&state).await, n - 2 * BATCH + 3);
    sql(&state, "DROP TRIGGER stop_it").await;
    assert_eq!(tidied(&state).await, (n - 2 * BATCH) as u64);
    assert_eq!(rows_here(&state).await, 3, "and only theirs");
}

#[tokio::test]
async fn someone_elses_row_cannot_be_hidden_or_deleted() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[(100, 8, "another's"), (101, 7, "bea's")]);
    acked(&mut ann, run, 601, None, 101, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let mut cal = standing(&state, "cal", 500, id).await;
    assert_eq!(
        mine_done(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await,
        0
    );
    assert_eq!(
        mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await,
        0
    );
    tidied(&state).await;
    assert_eq!(reads(&mut cal, id).await, ["bea's", "another's"]);
}

/// A name is what the importer sent; only a Discord id is who someone is.
#[tokio::test]
async fn the_same_name_is_not_the_same_person() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let row = ImportMessage {
        author_name: "bea".into(),
        ..a_row(100, 8, "says bea")
    };
    acked(&mut ann, run, 601, None, 100, vec![row]).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let (rows, _) = page(&mut bea, id, "").await;
    assert!(!rows[0].mine);
    assert_eq!(
        mine_done(&mut bea, ArchiveAction::Count, ArchiveScope::Everything).await,
        0
    );
}

#[tokio::test]
async fn no_linked_discord_no_rows() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    let id = lounge(&state).await;
    let (mut bea, _) = register(&state, "bea").await;
    enter(&mut bea, id).await;
    for action in [
        ArchiveAction::Count,
        ArchiveAction::Hide,
        ArchiveAction::Show,
        ArchiveAction::Delete,
    ] {
        let r = mine(&mut bea, action, ArchiveScope::Everything).await;
        assert!(refusal_of(&r).contains("Link your Discord"), "{r:?}");
    }
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes";
    assert_eq!(count(&state, q).await, 0);
}

/// Someone who lost a channel can still erase what they wrote in it; only that wide.
#[tokio::test]
async fn everything_reaches_a_channel_behind_a_lost_gate() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "bea's")]).await;
    let id = lounge(&state).await;
    let (mut bea, info) = register(&state, "bea").await;
    link_directly(&state, AccountId(info.id), "7").await;
    let r = mine(&mut bea, ArchiveAction::Delete, one_row(id, 100)).await;
    assert_eq!(refusal_of(&r), JOIN);
    let channel = ArchiveScope::Channel { channel_id: id };
    let r = mine(&mut bea, ArchiveAction::Delete, channel).await;
    assert_eq!(refusal_of(&r), JOIN);
    assert_eq!(tidied(&state).await, 0);
    assert_eq!(
        mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await,
        1
    );
    assert_eq!(tidied(&state).await, 1);
}

#[tokio::test]
async fn a_row_under_a_wider_hide_is_not_shown_alone() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "bea's")]).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    let mut cal = standing(&state, "cal", 500, id).await;
    let channel = ArchiveScope::Channel { channel_id: id };
    mine_done(&mut bea, ArchiveAction::Hide, channel.clone()).await;
    let r = mine(&mut bea, ArchiveAction::Show, one_row(id, 100)).await;
    assert!(refusal_of(&r).contains("Show those first"), "{r:?}");
    assert!(reads(&mut cal, id).await.is_empty());
    mine_done(&mut bea, ArchiveAction::Show, channel.clone()).await;
    assert_eq!(reads(&mut cal, id).await, ["bea's"]);
    // Show all takes every hide of theirs, whatever scope made it
    mine_done(&mut bea, ArchiveAction::Hide, one_row(id, 100)).await;
    mine_done(&mut bea, ArchiveAction::Hide, channel).await;
    mine_done(&mut bea, ArchiveAction::Hide, ArchiveScope::Everything).await;
    mine_done(&mut bea, ArchiveAction::Show, ArchiveScope::Everything).await;
    assert_eq!(reads(&mut cal, id).await, ["bea's"]);
}

#[tokio::test]
async fn a_thousand_wishes_then_only_everything() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, _) = filing(&state).await;
    let q = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000)
                 INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at)
                 SELECT 7, 601, i, i, FALSE, 1 FROM s";
    sql(&state, q).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 7, id).await;
    for action in [ArchiveAction::Hide, ArchiveAction::Delete] {
        let r = mine(&mut bea, action, one_row(id, 5000)).await;
        assert!(refusal_of(&r).contains("everything of yours"), "{r:?}");
    }
    mine_done(&mut bea, ArchiveAction::Delete, ArchiveScope::Everything).await;
    // Someone else is not held by hers
    let mut cal = standing(&state, "cal", 8, id).await;
    mine_done(&mut cal, ArchiveAction::Hide, one_row(id, 5000)).await;
}

// ── What the review of the move found ──

/// What every reader gets of a thread's opening row someone took back.
fn neutral(id: u64, replies: u32) -> ArchiveRow {
    ArchiveRow {
        id: id.to_string(),
        author: String::new(),
        author_id: String::new(),
        at_ms: discord::snowflake_ms(id as i64).max(0) as u64,
        body: String::new(),
        thread: String::new(),
        reply_to: String::new(),
        reactions: vec![],
        pinned: false,
        thread_name: "Thread".into(),
        replies,
        mine: false,
        hidden: false,
    }
}

#[tokio::test]
async fn who_named_a_thread_is_its_author_while_it_has_no_other() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = vec![owned(90, 601, 7, "lone", 1)];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
    assert_eq!(row_at(&state, 601, 0, 90).await.unwrap().author, Some(7));
    // Its message says who wrote it, whichever comes first
    let rows = vec![a_row(90, 8, "starts it")];
    acked(&mut ann, run, 601, None, 90, rows).await;
    assert_eq!(row_at(&state, 601, 0, 90).await.unwrap().author, Some(8));
    let rows = vec![a_row(91, 8, "starts another")];
    acked(&mut ann, run, 601, None, 91, rows).await;
    let rows = vec![owned(91, 601, 7, "another", 1)];
    threads(&mut ann, run, rows).await;
    assert_eq!(row_at(&state, 601, 0, 91).await.unwrap().author, Some(8));
    // Discord not saying, or anonymised on the importer
    threads(&mut ann, run, vec![a_thread(92, 601, "nobody's", 0)]).await;
    assert_eq!(row_at(&state, 601, 0, 92).await.unwrap().author, None);
    // Key 0 is whoever wrote it: no id of 0 gets near a table
    let r = op(
        &mut ann,
        AdminOp::ImportThreads {
            run,
            rows: vec![owned(93, 601, 0, "zero", 0)],
        },
        None,
    )
    .await;
    assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
}

/// Dan's wish reaches his thread's name, on every delta, and only his.
#[tokio::test]
async fn a_thread_name_someone_took_back_does_not_come_back() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    wish(&state, 7, 0, i64::MAX, true).await;
    let rows = vec![
        owned(90, 601, 7, "My diagnosis", 3),
        owned(91, 601, 8, "Movie night", 1),
    ];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 1));
    let row = row_at(&state, 601, 0, 90).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!((row.author, row.name.as_str(), row.replies), (None, "", 3));
    let control = row_at(&state, 601, 0, 91).await.unwrap();
    assert_eq!(control.thread_name.as_deref(), Some("Movie night"));
    assert_eq!(control.author, Some(8));
    // A span of the thread's own id, on another thread: only what it covers
    wish(&state, 8, 91, 91, true).await;
    let rows = vec![owned(92, 601, 8, "Still here", 1)];
    assert_eq!(threads(&mut ann, run, rows).await, (1, 0));
}

/// A wish made after the last run has no delta to wait for: the row knows its owner.
#[tokio::test]
async fn a_wish_after_the_last_run_reaches_a_thread_with_no_first_message() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = vec![owned(90, 601, 7, "My diagnosis", 3)];
    threads(&mut ann, run, rows).await;
    let id = lounge(&state).await;
    let mut dan = standing(&state, "dan", 7, id).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    assert!(page(&mut dan, id, "").await.0[0].mine, "his to take back");
    assert_eq!(
        mine_done(&mut dan, ArchiveAction::Delete, ArchiveScope::Everything).await,
        1
    );
    // Before the worker, for everybody
    for c in [&mut dan, &mut bea] {
        assert_eq!(page(c, id, "").await.0, [neutral(90, 3)]);
    }
    assert_eq!(tidied(&state).await, 0, "no row went");
    let row = row_at(&state, 601, 0, 90).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!((row.author, row.replies), (None, 3));
    // And a delta names it once more, for nothing but its count
    let rows = vec![owned(90, 601, 7, "My diagnosis", 5)];
    assert_eq!(threads(&mut ann, run, rows).await, (0, 1));
    let row = row_at(&state, 601, 0, 90).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!((row.author, row.replies), (None, 5));
    assert_eq!(page(&mut bea, id, "").await.0, [neutral(90, 5)]);
}

/// The thread's replies are other people's: a way in stays, and none of Dan's words.
#[tokio::test]
async fn taking_back_a_threads_first_post_leaves_a_way_in_and_none_of_its_words() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let first = ImportMessage {
        pinned: true,
        reply_to: Some(50),
        reactions: vec![ImportReaction {
            emoji: ":wave:".into(),
            count: 3,
        }],
        ..a_row(100, 7, "the first post")
    };
    acked(&mut ann, run, 601, None, 100, vec![first]).await;
    threads(&mut ann, run, vec![a_thread(100, 601, "Secret title", 1)]).await;
    let reply = vec![a_row(101, 8, "a reply"), a_row(102, 7, "dan again")];
    acked(&mut ann, run, 601, Some(100), 102, reply).await;
    let plain = vec![a_row(103, 7, "a plain one")];
    acked(&mut ann, run, 601, None, 103, plain).await;
    let id = lounge(&state).await;
    let mut dan = standing(&state, "dan", 7, id).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    enter(&mut ann, id).await;
    let in_thread = |pinned: bool, thread: &str| AccountRequest::ArchiveFetch {
        channel_id: id,
        thread: thread.into(),
        before: String::new(),
        pinned,
    };

    mine_done(&mut dan, ArchiveAction::Hide, one_row(id, 100)).await;
    mine_done(&mut dan, ArchiveAction::Hide, one_row(id, 103)).await;
    // For anyone else the first row is an opener and nothing more, and the row with no
    // thread on it goes, as it did
    for c in [&mut bea, &mut ann] {
        assert_eq!(page(c, id, "").await.0, [neutral(100, 1)]);
        let AccountReply::ArchivePage { rows, .. } = asks(c, in_thread(false, "100")).await else {
            panic!()
        };
        assert!(rows.iter().any(|r| r.body == "a reply"), "{rows:?}");
        // A search must not tell what is under it either
        for words in ["first", "Secret", "dan first", "thread"] {
            let hits = found(c, id, words).await;
            assert!(hits.is_empty(), "{words}: {hits:?}");
        }
        let AccountReply::ArchivePage { rows, .. } = asks(c, in_thread(true, "")).await else {
            panic!()
        };
        assert!(rows.is_empty(), "a pin of nothing: {rows:?}");
    }
    // Its author still has it all
    let (mine, _) = page(&mut dan, id, "").await;
    let row = mine.iter().find(|r| r.id == "100").unwrap();
    assert_eq!(
        (row.body.as_str(), row.thread_name.as_str()),
        ("the first post", "Secret title")
    );
    assert!(row.hidden && row.mine && row.pinned);
    assert_eq!(found(&mut dan, id, "secret").await.len(), 1);

    // Deleted, the worker leaves the same behind, and takes the plain row whole
    for one in [100, 103] {
        mine_done(&mut dan, ArchiveAction::Delete, one_row(id, one)).await;
    }
    assert_eq!(tidied(&state).await, 1, "the plain row");
    assert!(row_at(&state, 601, 0, 103).await.is_none());
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!(
        (row.author, row.name.as_str(), row.body.as_str()),
        (None, "", "")
    );
    assert_eq!(
        (row.reply_to, row.reactions, row.pinned),
        (None, None, false)
    );
    assert_eq!(row.replies, 1);
    // The others' replies are not touched: the control
    assert_eq!(row_at(&state, 601, 100, 101).await.unwrap().body, "a reply");
    assert_eq!(page(&mut bea, id, "").await.0, [neutral(100, 1)]);
}

/// Whoever wrote it: this wish goes on covering a row it has made neutral, and the
/// worker must see that it is done.
#[tokio::test]
async fn a_delete_of_whoever_wrote_it_settles_on_a_threads_first_post() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (_ann, _, run) = filing(&state).await;
    let first = 5000i64;
    // Past a batch, or a worker that matches them again never ends
    let n = crate::accounts::db::archive::BATCH + 1;
    sql(
        &state,
        &format!(
            "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i + 1 < {n})
                     INSERT INTO voipc_archive (channel, thread, dc_id, author_dc_id, author_name, body, thread_name, import_id)
                     SELECT 601, 0, {first} + i, 7, 'dan', 'words', 'a title', {run} FROM s"
        ),
    )
    .await;
    wish(&state, 0, first, first + n, true).await;
    let done = tokio::time::timeout(Duration::from_secs(60), tidied(&state)).await;
    assert_eq!(done.expect("the worker comes to an end"), 0);
    let row = row_at(&state, 601, 0, first + 1).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!((row.author, row.body.as_str()), (None, ""));
    assert_eq!(
        rows_here(&state).await,
        n,
        "all still there, for their replies"
    );
}

/// Dan's message, Carol's thread on it, and Discord fills in the title from his words.
/// His taking the row back holds on every delta, whoever the thread says started it.
#[tokio::test]
async fn a_title_taken_back_stays_back_when_someone_else_owns_the_thread() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let title = "My diagnosis is X";
    let rows = vec![a_row(100, 7, title), a_row(110, 7, "another of his")];
    acked(&mut ann, run, 601, None, 110, rows).await;
    let rows = vec![owned(100, 601, 8, title, 3), owned(110, 601, 8, title, 1)];
    threads(&mut ann, run, rows).await;
    let id = lounge(&state).await;
    let mut dan = standing(&state, "dan", 7, id).await;
    let mut carol = standing(&state, "carol", 8, id).await;
    assert_eq!(
        mine_done(&mut dan, ArchiveAction::Delete, ArchiveScope::Everything).await,
        2
    );
    // A delta that comes before the worker leaves it what the worker needs
    threads(&mut ann, run, vec![owned(110, 601, 8, title, 2)]).await;
    assert_eq!(tidied(&state).await, 0, "no row went");

    // Carol on the member list, and Carol anonymised
    for (owner, replies) in [(Some(8), 5), (None, 6)] {
        let rows = vec![
            ImportThread {
                owner,
                ..a_thread(100, 601, title, replies)
            },
            ImportThread {
                owner,
                ..a_thread(110, 601, title, replies)
            },
        ];
        threads(&mut ann, run, rows).await;
        for root in [100, 110] {
            let row = row_at(&state, 601, 0, root).await.unwrap();
            assert_eq!(row.thread_name.as_deref(), Some("Thread"));
            assert_eq!((row.author, row.name.as_str()), (None, ""));
            assert_eq!((row.body.as_str(), row.replies), ("", replies as i32));
        }
        for c in [&mut dan, &mut carol] {
            let want = [neutral(110, replies), neutral(100, replies)];
            assert_eq!(page(c, id, "").await.0, want);
            assert!(found(c, id, "diagnosis").await.is_empty());
        }
    }
}

/// The other order (W2-8): Dan's message goes, the worker takes its row, and only then
/// does Carol open a thread on it. The delta's frame names Carol, not Dan, and the
/// title Discord gives it may be his words.
#[tokio::test]
async fn a_title_on_a_message_taken_back_before_its_thread_opened_stays_back() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let title = "My diagnosis is X";
    let rows = vec![a_row(100, 7, title), a_row(300, 9, "a film")];
    acked(&mut ann, run, 601, None, 300, rows).await;
    let id = lounge(&state).await;
    let mut dan = standing(&state, "dan", 7, id).await;
    assert_eq!(
        mine_done(&mut dan, ArchiveAction::Delete, ArchiveScope::Everything).await,
        1
    );
    assert_eq!(
        tidied(&state).await,
        1,
        "his row, whole: no thread on it yet"
    );
    assert!(row_at(&state, 601, 0, 100).await.is_none());

    let rows = vec![
        owned(100, 601, 8, title, 2),
        // The controls: a thread on Bea's message, and one on a message this run has
        // not reached yet, which Dan's wish covers by its id alone
        owned(300, 601, 8, "Movie night", 1),
        owned(400, 601, 8, "New one", 1),
    ];
    assert_eq!(threads(&mut ann, run, rows).await, (2, 1));
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!(
        (row.author, row.name.as_str(), row.body.as_str()),
        (None, "", "")
    );
    assert_eq!(row.replies, 2);
    let control = row_at(&state, 601, 0, 300).await.unwrap();
    assert_eq!(control.thread_name.as_deref(), Some("Movie night"));
    acked(&mut ann, run, 601, None, 400, vec![a_row(400, 9, "new")]).await;
    let control = row_at(&state, 601, 0, 400).await.unwrap();
    assert_eq!(control.thread_name.as_deref(), Some("New one"));
    assert_eq!(control.author, Some(9));
    let mut bea = standing(&state, "bea", 9, id).await;
    assert!(found(&mut bea, id, "diagnosis").await.is_empty());
}

/// W2-25: a delta opens a thread on a message of the run before. Its undo takes the
/// thread off that message again, name and count, and leaves the message.
#[tokio::test]
async fn undoing_a_delta_takes_its_thread_off_an_earlier_runs_message() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, first) = filing(&state).await;
    let rows = vec![a_row(100, 8, "let's talk"), a_row(200, 8, "a film")];
    acked(&mut ann, first, 601, None, 200, rows).await;
    // The control: a thread the first run brought
    threads(&mut ann, first, vec![owned(200, 601, 8, "Movie night", 1)]).await;
    acked(
        &mut ann,
        first,
        601,
        Some(200),
        201,
        vec![a_row(201, 9, "yes")],
    )
    .await;
    end(&mut ann, first).await;

    let delta = begin(&mut ann, &secret).await;
    assert!(channels(&mut ann, delta, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    threads(&mut ann, delta, vec![owned(100, 601, 8, "Talk", 1)]).await;
    acked(
        &mut ann,
        delta,
        601,
        Some(100),
        101,
        vec![a_row(101, 9, "sure")],
    )
    .await;
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!((row.thread_name.as_deref(), row.replies), (Some("Talk"), 1));
    end(&mut ann, delta).await;
    undo_all(&mut ann, delta).await;
    tidied(&state).await;

    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!((row.thread_name.as_deref(), row.replies), (None, 0));
    assert_eq!(row.body, "let's talk");
    assert!(row_at(&state, 601, 100, 101).await.is_none());
    let control = row_at(&state, 601, 0, 200).await.unwrap();
    assert_eq!(
        (control.thread_name.as_deref(), control.replies),
        (Some("Movie night"), 1)
    );
    assert_eq!(row_at(&state, 601, 200, 201).await.unwrap().body, "yes");
}

/// A new run files every thread again, first: what its own message's frame then finds
/// has to go the same way as what the worker left, in a channel and in a forum post.
#[tokio::test]
async fn a_title_taken_back_stays_back_through_an_undo_and_a_new_run() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = filing(&state).await;
    let title = "My diagnosis is X";
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, title)]).await;
    threads(&mut ann, run, vec![owned(100, 601, 8, title, 3)]).await;
    wish(&state, 7, 0, i64::MAX, true).await;
    tidied(&state).await;
    end(&mut ann, run).await;
    undo_all(&mut ann, run).await;
    tidied(&state).await;
    assert_eq!(rows_here(&state).await, 0);

    let run = begin(&mut ann, &secret).await;
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    let filed = vec![
        owned(100, 601, 8, title, 3),
        owned(200, 601, 8, "A post by Dan", 1),
        owned(300, 601, 8, "Movie night", 1),
    ];
    threads(&mut ann, run, filed.clone()).await;
    let rows = vec![a_row(100, 7, title), a_row(300, 9, "a film")];
    assert_eq!(acked(&mut ann, run, 601, None, 300, rows).await, (1, 1));
    let rows = vec![a_row(200, 7, "the post"), a_row(201, 9, "a reply")];
    assert_eq!(
        acked(&mut ann, run, 601, Some(200), 201, rows).await,
        (1, 1)
    );
    // And so it stays, on a delta too
    for _ in 0..2 {
        for root in [100, 200] {
            let row = row_at(&state, 601, 0, root).await.unwrap();
            assert_eq!(row.thread_name.as_deref(), Some("Thread"));
            assert_eq!((row.author, row.body.as_str()), (None, ""));
        }
        threads(&mut ann, run, filed.clone()).await;
    }
    assert_eq!(row_at(&state, 601, 200, 201).await.unwrap().body, "a reply");
    let control = row_at(&state, 601, 0, 300).await.unwrap();
    assert_eq!(control.thread_name.as_deref(), Some("Movie night"));
    assert_eq!((control.author, control.body.as_str()), (Some(9), "a film"));
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 500, id).await;
    let rows = page(&mut bea, id, "").await.0;
    assert_eq!(rows[1..], [neutral(200, 1), neutral(100, 3)]);
    assert!(found(&mut bea, id, "diagnosis").await.is_empty());
    assert!(found(&mut bea, id, "post").await.is_empty());
}

/// The control for both of those: with nothing taken back, a title is Discord's to
/// change, and someone else's wish takes nothing that is not theirs.
#[tokio::test]
async fn a_thread_nobody_took_back_goes_on_following_discord() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "words")]).await;
    let rows = vec![
        owned(100, 601, 8, "First", 3),
        owned(90, 601, 8, "Bare", 1),
        // A name like the neutral one is no taking back while it has an owner
        owned(95, 601, 8, "Thread", 1),
    ];
    threads(&mut ann, run, rows).await;
    wish(&state, 9, 0, i64::MAX, true).await;
    let rows = vec![a_row(101, 9, "not a root")];
    assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (0, 1));
    assert!(row_at(&state, 601, 0, 101).await.is_none(), "none made");

    let rows = vec![
        owned(100, 601, 8, "Second", 4),
        owned(90, 601, 8, "Bare too", 2),
        owned(95, 601, 8, "Named now", 2),
    ];
    threads(&mut ann, run, rows).await;
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Second"));
    assert_eq!((row.author, row.body.as_str()), (Some(7), "words"));
    assert_eq!(row.replies, 4);
    for (root, name) in [(90, "Bare too"), (95, "Named now")] {
        let row = row_at(&state, 601, 0, root).await.unwrap();
        assert_eq!(row.thread_name.as_deref(), Some(name));
        assert_eq!((row.author, row.replies), (Some(8), 2));
    }
}

/// An anonymised row or a webhook's has no id on it, and words: not the thread owner's.
#[tokio::test]
async fn a_threads_owner_does_not_take_a_row_with_words_and_no_id() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let no_id = |id: u64, body: &str| ImportMessage {
        author: None,
        author_name: "Former member".into(),
        ..a_row(id, 1, body)
    };
    // The message first; the thread first, then a delta; a picture and no words
    acked(&mut ann, run, 601, None, 100, vec![no_id(100, "theirs")]).await;
    threads(&mut ann, run, vec![owned(100, 601, 8, "Title", 1)]).await;
    threads(&mut ann, run, vec![owned(110, 601, 8, "Title", 1)]).await;
    acked(&mut ann, run, 601, None, 110, vec![no_id(110, "theirs")]).await;
    threads(&mut ann, run, vec![owned(110, 601, 8, "Title", 1)]).await;
    acked(&mut ann, run, 601, None, 120, vec![no_id(120, "")]).await;
    threads(&mut ann, run, vec![owned(120, 601, 8, "Title", 1)]).await;
    // The control: a root with no message is hers
    threads(&mut ann, run, vec![owned(130, 601, 8, "Hers", 1)]).await;
    for (root, body) in [(100, "theirs"), (110, "theirs"), (120, "")] {
        let row = row_at(&state, 601, 0, root).await.unwrap();
        assert_eq!(row.author, None, "{root}");
        assert_eq!(
            (row.name.as_str(), row.body.as_str()),
            ("Former member", body)
        );
        assert_eq!(row.thread_name.as_deref(), Some("Title"));
    }
    assert_eq!(row_at(&state, 601, 0, 130).await.unwrap().author, Some(8));

    let id = lounge(&state).await;
    let mut carol = standing(&state, "carol", 8, id).await;
    let mine_here: Vec<(String, bool)> = page(&mut carol, id, "")
        .await
        .0
        .into_iter()
        .map(|r| (r.id, r.mine))
        .collect();
    let want = [
        ("130", true),
        ("120", false),
        ("110", false),
        ("100", false),
    ]
    .map(|(id, mine)| (id.to_string(), mine));
    assert_eq!(mine_here, want);
    // Her Delete all reaches her own and none of theirs
    assert_eq!(
        mine_done(&mut carol, ArchiveAction::Delete, ArchiveScope::Everything).await,
        1
    );
    tidied(&state).await;
    for root in [100, 110] {
        let row = row_at(&state, 601, 0, root).await.unwrap();
        assert_eq!(row.body, "theirs");
    }
    let row = row_at(&state, 601, 0, 130).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
}

/// How a driver takes back a title it cannot say the author of: a first message it did
/// not send, by someone who left. Filed neutral, a root with no words is that for good.
#[tokio::test]
async fn a_root_with_no_words_filed_neutral_stays_neutral() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    threads(&mut ann, run, vec![owned(100, 601, 8, "Their words", 3)]).await;
    threads(&mut ann, run, vec![a_thread(100, 601, "Thread", 3)]).await;
    threads(&mut ann, run, vec![owned(100, 601, 8, "Their words", 4)]).await;
    let row = row_at(&state, 601, 0, 100).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!((row.author, row.replies), (None, 4));
    // A row with words stays its author's: only the name goes
    acked(&mut ann, run, 601, None, 110, vec![a_row(110, 9, "words")]).await;
    threads(&mut ann, run, vec![owned(110, 601, 8, "Title", 1)]).await;
    threads(&mut ann, run, vec![a_thread(110, 601, "Thread", 1)]).await;
    let row = row_at(&state, 601, 0, 110).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!((row.author, row.body.as_str()), (Some(9), "words"));
}

/// A hide changes who reads, so nothing is to go; saying a thing twice changes nothing.
#[tokio::test]
async fn a_hide_wakes_no_worker_and_saying_it_again_writes_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "his")]).await;
    let id = lounge(&state).await;
    let mut dan = standing(&state, "dan", 7, id).await;
    let everything = || ArchiveScope::Everything;
    let relay = relay_of(&state);
    while kicked(relay) {}
    // What only a reload of the table would find
    let behind = |who: i64| {
        format!(
            "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) \
                     VALUES ({who}, 0, 0, 1, FALSE, 1)"
        )
    };
    let read_again = |who: i64| relay.wishes().contains_key(&who);

    mine_done(&mut dan, ArchiveAction::Hide, everything()).await;
    assert!(!kicked(relay), "nothing is to go");
    assert!(read_again(7), "and it holds at once");

    sql(&state, &behind(901)).await;
    mine_done(&mut dan, ArchiveAction::Hide, everything()).await;
    assert!(!read_again(901), "said already: nothing read again");
    assert!(!kicked(relay));
    // The control: something new is read
    mine_done(&mut dan, ArchiveAction::Hide, one_row(id, 100)).await;
    assert!(read_again(901));

    mine_done(&mut dan, ArchiveAction::Show, everything()).await;
    assert!(!kicked(relay));
    assert!(!relay.wishes().contains_key(&7), "and it holds at once");
    // Nothing left to take back
    sql(&state, &behind(902)).await;
    mine_done(&mut dan, ArchiveAction::Show, everything()).await;
    assert!(!read_again(902));

    mine_done(&mut dan, ArchiveAction::Delete, everything()).await;
    assert!(kicked(relay), "something is to go");
    mine_done(&mut dan, ArchiveAction::Delete, everything()).await;
    assert!(!kicked(relay), "said already");
    // A hide under a delete softens nothing, and so says nothing new either
    mine_done(&mut dan, ArchiveAction::Hide, everything()).await;
    assert!(!kicked(relay));
    assert!(relay.wishes()[&7].iter().any(|w| w.erase));
}

#[tokio::test]
async fn the_wishes_come_in_pages_that_fit_and_say_nothing_to_the_log() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let wishes = |r: AccountReply| match r {
        AccountReply::Admin(AdminReply::ArchiveWishes { rows, more }) => (rows, more),
        other => panic!("{other:?}"),
    };
    let none = op(&mut ann, AdminOp::ArchiveWishes { after: None }, None).await;
    assert_eq!(wishes(none), (vec![], false));
    let before = modlog(&mut ann).await.len();

    sql(
        &state,
        "INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at) VALUES
                 (0, 601, 15, 15, TRUE, 1),
                 (7, 0, 0, 9, FALSE, 1),
                 (7, 0, 5, 5, TRUE, 1),
                 (7, 601, 0, 9223372036854775807, FALSE, 1),
                 (8, 0, 0, 9223372036854775807, TRUE, 1)",
    )
    .await;
    let all = op(&mut ann, AdminOp::ArchiveWishes { after: None }, None).await;
    let (rows, more) = wishes(all);
    assert!(!more);
    let key = |r: &voipc_protocol::types::ArchiveWish| (r.author, r.channel, r.low, r.high);
    assert_eq!(
        rows.iter().map(key).collect::<Vec<_>>(),
        [
            (7, 0, 0, 9),
            (7, 0, 5, 5),
            (7, 601, 0, i64::MAX as u64),
            (8, 0, 0, i64::MAX as u64),
        ],
        "by author, and whoever-wrote-it is the relay's to hold"
    );
    assert_eq!(
        rows.iter().map(|r| r.erase).collect::<Vec<_>>(),
        [false, true, false, true]
    );
    // Past a row in the middle of one author's
    let after = Some(rows[1].clone());
    let past = op(&mut ann, AdminOp::ArchiveWishes { after }, None).await;
    assert_eq!(wishes(past).0, rows[2..]);

    // A worst page fits a frame, and nothing falls between two
    let top = i64::MAX - 5000;
    sql(
        &state,
        &format!(
            "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i < 1000)
                     INSERT INTO voipc_archive_wishes (author_dc_id, channel, low, high, erase, at)
                     SELECT {top} + i, {top} + i, {top} + i, {top} + i, TRUE, 1 FROM s"
        ),
    )
    .await;
    let after = rows.last().cloned();
    let r = op(&mut ann, AdminOp::ArchiveWishes { after }, None).await;
    let frame = ServerMessage::Account(r.clone());
    encode_server_msg(&frame).expect("fits a frame");
    let (page, more) = wishes(r);
    assert_eq!((page.len(), more), (1000, true));
    let after = page.last().cloned();
    let r = op(&mut ann, AdminOp::ArchiveWishes { after }, None).await;
    let (page, more) = wishes(r);
    assert_eq!((page.len(), more), (1, false));

    assert_eq!(modlog(&mut ann).await.len(), before, "a read, with no row");
}
