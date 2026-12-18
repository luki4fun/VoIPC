//! Leaving someone out of the move, and holding them.

use super::*;

// ── Leaving someone out ──

#[tokio::test]
async fn leaving_out_takes_them() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    members(
        &mut ann,
        run,
        vec![member(1001, "dee", &[]), member(1002, "eve", &[])],
    )
    .await;
    let rows = text_rows(&[(100, 1001, "dee's"), (101, 1002, "eve's")]);
    acked(&mut ann, run, 601, None, 101, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    let r = left_out(&mut ann, "1001", true, true).await;
    assert_eq!(excluded_ids(&r), [("1001".to_string(), false, true)]);
    // Their account, at once; what they wrote, for everyone at once and then for good
    assert!(relay_of(&state)
        .store()
        .user_by_username("dee")
        .await
        .unwrap()
        .is_none());
    account(&state, "eve").await;
    assert_eq!(reads(&mut bea, id).await, ["eve's"]);
    assert!(kicked(relay_of(&state)));
    assert_eq!(tidied(&state).await, 1);
    assert_eq!(rows_here(&state).await, 1);
    // A delta brings none of it back
    let frame = vec![a_row(100, 1001, "dee's"), a_row(110, 1001, "more")];
    assert_eq!(acked(&mut ann, run, 601, None, 110, frame).await, (0, 2));
    let again = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!((again.left_out, again.made), (1, 0));
}

/// While someone links an old account, or a ban was lifted: no account, and their posts
/// stay through the worker and keep arriving.
#[tokio::test]
async fn holding_someone_keeps_their_posts_through_the_worker() {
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
    let r = left_out(&mut ann, "1001", true, false).await;
    assert_eq!(excluded_ids(&r), [("1001".to_string(), false, false)]);
    assert!(relay_of(&state)
        .store()
        .user_by_username("dee")
        .await
        .unwrap()
        .is_none());
    assert_eq!(tidied(&state).await, 0);
    assert!(row_at(&state, 601, 0, 100).await.is_some());
    let frame = vec![a_row(110, 1001, "more")];
    assert_eq!(acked(&mut ann, run, 601, None, 110, frame).await, (1, 0));
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    assert_eq!(reads(&mut bea, id).await, ["more", "dee's"]);

    // They link their old account meanwhile, and are let back in: the next delta
    // finds them by that, and nothing of theirs went
    let (_old, info) = register(&state, "olddee").await;
    link_directly(&state, AccountId(info.id), "1001").await;
    assert!(excluded_ids(&left_out(&mut ann, "1001", false, false).await).is_empty());
    let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!((done.left_out, done.made), (0, 0), "{done:?}");
    assert_eq!(tidied(&state).await, 0);
    assert_eq!(rows_here(&state).await, 2);
}

#[tokio::test]
async fn lifting_a_ban_keeps_their_posts_and_stays_lifted() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    bans(&mut ann, run, &[1003]).await;
    acked(
        &mut ann,
        run,
        601,
        None,
        100,
        vec![a_row(100, 1003, "theirs")],
    )
    .await;
    account(&state, "dc-1003").await;
    let r = left_out(&mut ann, "1003", true, false).await;
    assert_eq!(excluded_ids(&r), [("1003".to_string(), false, false)]);
    assert!(relay_of(&state)
        .store()
        .user_by_username("dc-1003")
        .await
        .unwrap()
        .is_none());
    assert_eq!(tidied(&state).await, 0);
    assert!(row_at(&state, 601, 0, 100).await.is_some());
    // A delta does not ban them again
    assert_eq!(bans(&mut ann, run, &[1003]).await.0, 0);
    assert!(relay_of(&state)
        .store()
        .user_by_username("dc-1003")
        .await
        .unwrap()
        .is_none());
    // Let back in, they may be banned again: their choice is the owner's
    left_out(&mut ann, "1003", false, false).await;
    assert_eq!(bans(&mut ann, run, &[1003]).await.0, 1);
}

/// Taken for good means that: new posts come, old ones do not, not even from a run
/// that starts over.
#[tokio::test]
async fn letting_someone_back_in_brings_nothing_back() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let old = at_ms(now_ms() - 86_400_000);
    acked(&mut ann, run, 601, None, old, vec![a_row(old, 1001, "old")]).await;
    left_out(&mut ann, "1001", true, true).await;
    assert_eq!(tidied(&state).await, 1);
    let r = left_out(&mut ann, "1001", false, false).await;
    assert!(excluded_ids(&r).is_empty());
    // Not yet gone would not come back either
    let frame = vec![a_row(old, 1001, "old again")];
    assert_eq!(acked(&mut ann, run, 601, None, old, frame).await, (0, 1));
    let new = at_ms(now_ms() + 60_000);
    let frame = vec![a_row(new, 1001, "new")];
    assert_eq!(acked(&mut ann, run, 601, None, new, frame).await, (1, 0));
    // The control: holding wrote no such thing
    let frame = vec![a_row(old + 1, 1002, "held")];
    left_out(&mut ann, "1002", true, false).await;
    left_out(&mut ann, "1002", false, false).await;
    assert_eq!(
        acked(&mut ann, run, 601, None, old + 1, frame).await,
        (1, 0)
    );
}

/// The notice tells members they can ask before the date: no run, no row needed.
#[tokio::test]
async fn an_id_left_out_before_any_run_gets_no_account_and_no_rows() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let step = |dc_id: &str| AdminOp::MoveExclude {
        dc_id: dc_id.into(),
        on: true,
        erase: true,
    };
    let r = op(&mut ann, step("1001"), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::StepUp)),
        "{r:?}"
    );
    let r = op(&mut ann, step("1001"), Some(code(&secret))).await;
    assert_eq!(excluded_ids(&r), [("1001".to_string(), false, true)]);
    for bad in ["0", "", "x", "-1", "18446744073709551615"] {
        let r = op(&mut ann, step(bad), None).await;
        assert!(refusal_of(&r).contains("Discord id"), "{bad}");
    }

    let run = begin(&mut ann, &secret).await;
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    let done = members(
        &mut ann,
        run,
        vec![member(1001, "out", &[]), member(1002, "next", &[])],
    )
    .await;
    assert_eq!((done.left_out, done.made), (1, 1), "{done:?}");
    assert!(relay_of(&state)
        .store()
        .user_by_username("out")
        .await
        .unwrap()
        .is_none());
    account(&state, "next").await;
    let rows = text_rows(&[(100, 1001, "out's"), (101, 1002, "next's")]);
    assert_eq!(acked(&mut ann, run, 601, None, 101, rows).await, (1, 1));
    assert!(row_at(&state, 601, 0, 100).await.is_none());
    assert!(row_at(&state, 601, 0, 101).await.is_some());
}

#[tokio::test]
async fn excluding_a_claimed_account_is_refused_and_so_is_letting_back_who_deleted_theirs() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let r = left_out(&mut ann, "1001", true, true).await;
    assert!(refusal_of(&r).contains("opened their account"), "{r:?}");
    account(&state, "dee").await;
    prove_with_discord(&state, &mut c).await;
    delete_own(&mut c, None).await;
    let r = left_out(&mut ann, "1001", false, false).await;
    assert!(refusal_of(&r).contains("nobody can let them back"), "{r:?}");
    // Nothing asked of someone never left out, and no row in the log for it
    let before = modlog(&mut ann).await.len();
    assert!(excluded_ids(&left_out(&mut ann, "4242", false, false).await).len() == 1);
    assert_eq!(modlog(&mut ann).await.len(), before);
}

/// A row in the log outlives the person, and the point of being left out is not to be
/// named: no target, no id.
#[tokio::test]
async fn an_excluded_row_names_nobody_in_the_log() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    left_out(&mut ann, "1001", true, false).await;
    left_out(&mut ann, "1001", false, false).await;
    let rows = modlog(&mut ann).await;
    for (row, action) in rows.iter().zip(["import_include", "import_exclude"]) {
        assert_eq!(row.action, action);
        assert_eq!(
            (row.target.as_str(), row.detail.as_str()),
            ("", "one member")
        );
        assert_eq!(row.reason, "");
    }
    let raw = format!("{rows:?}");
    assert!(!raw.contains("1001") && !raw.contains("dee"), "{raw}");
}

#[tokio::test]
async fn excluded_rows_come_in_pages_that_fit() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let top = i64::MAX - 5000;
    let q = format!(
        "WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i < 1000)
                 INSERT INTO voipc_import_excluded (dc_id, own, erase, at)
                 SELECT {top} + i, TRUE, TRUE, 9000000000000000 FROM s"
    );
    sql(&state, &q).await;
    let r = op(
        &mut ann,
        AdminOp::MoveExcluded {
            after: String::new(),
        },
        None,
    )
    .await;
    let AccountReply::Admin(AdminReply::MoveExcluded { ids, more }) = &r else {
        panic!("{r:?}")
    };
    assert_eq!((ids.len(), *more), (1000, true));
    assert!(
        ids[0].0 == top.to_string(),
        "as text: a JS number would change it"
    );
    let frame = ServerMessage::Account(r.clone());
    voipc_protocol::codec::encode_server_msg(&frame).expect("fits a frame");
    let last = ids.last().unwrap().0.clone();
    let r = op(&mut ann, AdminOp::MoveExcluded { after: last }, None).await;
    let AccountReply::Admin(AdminReply::MoveExcluded { ids, more }) = &r else {
        panic!("{r:?}")
    };
    assert_eq!((ids.len(), *more), (1, false));
}

// ── What the review of the move found ──

#[tokio::test]
async fn holding_the_name_of_a_banned_row_does_not_stop_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    chose_before(&state, "dc-1001").await;
    let squatter = account(&state, "dc-1001").await;
    assert_eq!(bans(&mut ann, run, &[1001]).await, (1, 0, vec![]));
    let id = relay_of(&state).placeholder_id(1001);
    assert_eq!(linked_to(&state, 1001).await, Some(id));
    let row = relay_of(&state)
        .store()
        .user_by_id(id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, l4f_accounts::model::UserStatus::Disabled);
    assert!(row.username.starts_with("dc-1001-"), "{}", row.username);
    assert!(row.username.len() <= 27);
    // The one who got there first keeps theirs: this names nobody and bans nobody
    let still = account(&state, "dc-1001").await;
    assert_eq!(still.id, squatter.id);
    assert_eq!(still.status, l4f_accounts::model::UserStatus::Active);
    // The longest a snowflake makes still fits a name
    let at_most = relay_of(&state).placeholder_id(i64::MAX as u64).0;
    let name = format!("dc-{}-{:02x}{:02x}", i64::MAX, at_most[0], at_most[1]);
    assert!(name.len() <= 27 && name.len() <= 32, "{name}");
}
