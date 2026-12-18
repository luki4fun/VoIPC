//! Archive rows when their channel or account goes, and archive days.

use super::*;

// ── Channels and accounts that go, and time ──

#[tokio::test]
async fn deleting_a_channel_takes_its_archive() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    assert!(channels(&mut ann, run, vec![a_channel(602, "other")])
        .await
        .is_empty());
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "goes")]).await;
    acked(&mut ann, run, 602, None, 101, vec![a_row(101, 7, "stays")]).await;
    let id = lounge(&state).await;
    assert!(!kicked(relay_of(&state)));
    let r = op(&mut ann, AdminOp::ChannelDelete { id }, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ChannelDone { .. })),
        "{r:?}"
    );
    assert!(kicked(relay_of(&state)));
    assert_eq!(tidied(&state).await, 1);
    assert!(row_at(&state, 601, 0, 100).await.is_none());
    assert!(row_at(&state, 602, 0, 101).await.is_some());
}

/// Its uid looks like one of ours, and it comes from the file with no row.
#[tokio::test]
async fn a_channels_json_channel_with_such_a_uid_is_no_orphan() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let entry = crate::channels::ChannelEntry {
        name: "from-file".into(),
        text: true,
        uid: Some("dc-777".into()),
        ..Default::default()
    };
    let id = state.next_channel_id();
    let channel = crate::state::Channel::from_entry(&entry, id, true, false);
    state.channels.write().await.insert(id, channel);
    seed(&state, 777, 0, 100, 2, 7).await;
    seed(&state, 778, 0, 200, 2, 7).await;
    // And one with a row that a start left out of the list: it is back when there is room
    seed(&state, 779, 0, 300, 2, 7).await;
    let q = "INSERT INTO voipc_channels (conv, position) VALUES ('c:dc-779', 0)";
    sql(&state, q).await;
    assert_eq!(tidied(&state).await, 2, "778 has no channel at all");
    assert_eq!(rows_here(&state).await, 4);
    assert!(row_at(&state, 777, 0, 100).await.is_some());
    assert!(row_at(&state, 779, 0, 300).await.is_some());
}

#[tokio::test]
async fn deleting_an_account_erases_its_rows_and_a_later_link_counts() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let rows = text_rows(&[
        (100, 1001, "dee's"),
        (101, 2002, "wendy's"),
        (102, 3003, "another's"),
    ]);
    acked(&mut ann, run, 601, None, 102, rows).await;
    let id = lounge(&state).await;
    let mut cal = standing(&state, "cal", 500, id).await;

    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    prove_with_discord(&state, &mut c).await;
    while kicked(relay_of(&state)) {}
    delete_own(&mut c, None).await;
    assert!(kicked(relay_of(&state)));
    assert_eq!(reads(&mut cal, id).await, ["another's", "wendy's"]);

    // Never imported, and linked here later
    let (mut w, _, _) = register_with(&state, "wendy").await;
    let wid = account(&state, "wendy").await.id;
    link_directly(&state, wid, "2002").await;
    delete_own(&mut w, Some((&state, "wendy"))).await;
    assert_eq!(reads(&mut cal, id).await, ["another's"]);

    assert_eq!(tidied(&state).await, 2);
    assert_eq!(rows_here(&state).await, 1);
}

/// Nobody asked: an account nobody opened goes, and what they wrote stays history.
#[tokio::test]
async fn expiry_does_not_erase_what_a_person_never_asked_about() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    acked(
        &mut ann,
        run,
        601,
        None,
        100,
        vec![a_row(100, 1001, "dee's")],
    )
    .await;
    sql(&state, "UPDATE voipc_placeholders SET imported_at = 1").await;
    let relay = relay_of(&state);
    assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 1);
    assert_eq!(excluded_rows(&state).await, 0);
    crate::accounts::db::archive::load(relay).await.unwrap();
    assert_eq!(tidied(&state).await, 0);
    assert_eq!(rows_here(&state).await, 1);
}

#[tokio::test]
async fn archive_days_0_keeps_everything_and_days_go_by_message_time() {
    let old = at_ms(now_ms() - 40 * 86_400_000);
    let young = at_ms(now_ms() - 86_400_000);
    for (days, left) in [(0, 2), (30, 1)] {
        let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| {
            c.accounts.archive_days = days
        })
        .await;
        let (mut ann, _, run) = filing(&state).await;
        let rows = vec![a_row(old, 7, "old"), a_row(young, 7, "young")];
        acked(&mut ann, run, 601, None, young, rows).await;
        // Filed just now, both: it goes by when it was written
        tidied(&state).await;
        assert_eq!(rows_here(&state).await, left, "{days} days");
        assert!(row_at(&state, 601, 0, young as i64).await.is_some());
    }
}

/// W2-7: a forum post opened before the window with replies inside it. Its opening row
/// is the only way in to them, so it stays while they do, with none of its old words.
#[tokio::test]
async fn a_thread_past_archive_days_keeps_a_way_in_while_its_replies_are_inside() {
    let (state, _db, _) =
        relay_then(RegistrationMode::Open, |c, _| c.accounts.archive_days = 30).await;
    let (mut ann, _, run) = filing(&state).await;
    let (old, dead) = (
        at_ms(now_ms() - 40 * 86_400_000),
        at_ms(now_ms() - 50 * 86_400_000),
    );
    let young = at_ms(now_ms() - 86_400_000);
    let rows = vec![a_row(dead, 7, "dead words"), a_row(old, 7, "old words")];
    acked(&mut ann, run, 601, None, old, rows).await;
    let rows = vec![
        owned(dead, 601, 7, "Dead title", 1),
        owned(old, 601, 7, "Old title", 2),
    ];
    threads(&mut ann, run, rows).await;
    acked(
        &mut ann,
        run,
        601,
        Some(dead),
        dead + 1,
        vec![a_row(dead + 1, 9, "dead reply")],
    )
    .await;
    let rows = vec![a_row(old + 1, 9, "old reply"), a_row(young, 9, "new reply")];
    acked(&mut ann, run, 601, Some(old), young, rows).await;

    assert_eq!(
        tidied(&state).await,
        3,
        "the dead thread whole, and the old reply"
    );
    let row = row_at(&state, 601, 0, old as i64).await.unwrap();
    assert_eq!(row.thread_name.as_deref(), Some("Thread"));
    assert_eq!(
        (row.author, row.name.as_str(), row.body.as_str()),
        (None, "", "")
    );
    assert_eq!(row.replies, 2);
    assert_eq!(
        row_at(&state, 601, old as i64, young as i64)
            .await
            .unwrap()
            .body,
        "new reply"
    );
    assert!(row_at(&state, 601, old as i64, old as i64 + 1)
        .await
        .is_none());
    assert!(row_at(&state, 601, 0, dead as i64).await.is_none());
    assert_eq!(rows_here(&state).await, 2);
    // Settled: the next pass finds nothing, and a delta does not name it again
    assert_eq!(tidied(&state).await, 0);
    threads(&mut ann, run, vec![owned(old, 601, 7, "Old title", 3)]).await;
    let row = row_at(&state, 601, 0, old as i64).await.unwrap();
    assert_eq!(
        (row.thread_name.as_deref(), row.replies),
        (Some("Thread"), 3)
    );
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    assert!(found(&mut bea, id, "old").await.is_empty());
}

#[tokio::test]
async fn an_empty_archive_asks_for_nothing_and_nothing_is_lost_by_a_tidy() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    assert_eq!(tidied(&state).await, 0);
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "hi")]).await;
    assert_eq!(tidied(&state).await, 0);
    assert_eq!(rows_here(&state).await, 1);
}
