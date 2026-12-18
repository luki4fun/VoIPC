//! Unclaimed placeholders swept when their time is up.

use super::*;

// ── Expiry ──

fn aged(days: i64) -> String {
    format!(
        "UPDATE voipc_placeholders SET imported_at = imported_at - {}",
        days * DAY
    )
}

#[tokio::test]
async fn the_sweep_removes_what_is_past_and_nothing_else() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let rows = vec![
        member(1001, "gone", &[]),
        member(1002, "younger", &[]),
        member(1003, "opened", &[]),
        member(1004, "reclaimed", &[]),
        member(1005, "held", &[]),
    ];
    members(&mut ann, run, rows).await;
    bans(&mut ann, run, &[1006]).await;
    come(&state, &subject, 1003, &["opened"]).await.unwrap();
    let (c, _) = come(&state, &subject, 1004, &["reclaimed"]).await.unwrap();
    drop(c);
    let relay = relay_of(&state);
    relay
        .reclaim(&relay.ctx(LO, "test"), &account(&state, "reclaimed").await)
        .await
        .unwrap();
    let (_w, _) = register(&state, "plain").await;
    // A moderator's ban of someone who never came: the row would cascade
    sql(
        &state,
        &format!(
            "INSERT INTO voipc_bans (id, account, label, reason, by_name, created_at)
                     VALUES (1, x'{}', 'held', '', 'ann', 1)",
            hex::encode(account(&state, "held").await.id.0)
        ),
    )
    .await;
    sql(&state, &aged(91)).await;
    sql(
        &state,
        "UPDATE acct_users SET created_at = 1 WHERE username = 'plain'",
    )
    .await;
    sql(
        &state,
        &format!(
            "UPDATE voipc_placeholders SET imported_at = {} WHERE dc_id = 1002",
            l4f_accounts::util::now() - 89 * DAY
        ),
    )
    .await;
    assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 1);
    assert!(relay
        .store()
        .user_by_username("gone")
        .await
        .unwrap()
        .is_none());
    for name in [
        "younger",
        "opened",
        "reclaimed",
        "held",
        "dc-1006",
        "plain",
        "ann",
    ] {
        account(&state, name).await;
    }
    let log = modlog(&mut ann).await;
    assert_eq!(log[0].action, "unclaimed_expired");
    assert_eq!(log[0].actor, "server");
    assert_eq!(log[0].detail, "1 account nobody opened in 90 days");
    // Nothing is left to do, and no row says otherwise
    assert_eq!(crate::accounts::placeholder::sweep(relay).await.unwrap(), 0);
    assert_eq!(
        modlog(&mut ann)
            .await
            .iter()
            .filter(|r| r.action == "unclaimed_expired")
            .count(),
        1
    );
}

#[tokio::test]
async fn a_claim_just_before_the_sweep_keeps_the_account() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(
        &mut ann,
        run,
        vec![member(1001, "dee", &[]), member(1002, "other", &[])],
    )
    .await;
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let relay = relay_of(&state);
    let dee = account(&state, "dee").await.id;
    assert!(!relay.drop_unclaimed(dee).await.unwrap());
    assert!(relay.store().user_by_id(dee).await.unwrap().is_some());
    // The control: nobody opened this one
    let other = account(&state, "other").await.id;
    assert!(relay.drop_unclaimed(other).await.unwrap());
    assert!(relay.store().user_by_id(other).await.unwrap().is_none());
}

#[tokio::test]
async fn a_sweep_just_before_a_claim_fails_the_claim_cleanly() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (mut c, mut m, _, _) = at_the_name(&state, &subject, 1001).await;
    c.send(&m.provider_signup("dee").unwrap()).await;
    let msg = c.next().await.unwrap();
    m.on_message(&msg).unwrap();
    let id = account(&state, "dee").await.id;

    sql(&state, &aged(91)).await;
    assert_eq!(
        crate::accounts::placeholder::sweep(relay_of(&state))
            .await
            .unwrap(),
        1
    );
    m.provider_claim_key().unwrap();
    let Step::Send(claim) = m.provider_claim().unwrap().remove(0) else {
        panic!("no claim")
    };
    c.send(&claim).await;
    let Some(ServerMessage::AuthError { reason }) = c.next().await else {
        panic!("claimed something gone")
    };
    assert!(reason.contains("Something went wrong"), "{reason}");
    assert!(relay_of(&state).vault(id).await.unwrap().is_empty());
}

#[tokio::test]
async fn zero_means_never() {
    let (state, _db, _) = relay_then(RegistrationMode::Open, |c, _| {
        c.accounts.unclaimed_days = 0;
    })
    .await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    sql(&state, &aged(3650)).await;
    assert_eq!(
        crate::accounts::placeholder::sweep(relay_of(&state))
            .await
            .unwrap(),
        0
    );
    account(&state, "dee").await;
}

#[tokio::test]
async fn a_delta_does_not_restart_the_clock() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    sql(&state, &aged(91)).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!(
        crate::accounts::placeholder::sweep(relay_of(&state))
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn expiry_writes_no_exclusion_and_a_row_per_batch() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    for from in [0u64, 200] {
        let rows = (1..=200)
            .map(|i| member(5000 + from + i, "x", &[]))
            .collect();
        let done = members(&mut ann, run, rows).await;
        assert_eq!(done.made, 200, "{done:?}");
    }
    let rows = (1..=20).map(|i| member(6000 + i, "x", &[])).collect();
    members(&mut ann, run, rows).await;
    sql(&state, &aged(91)).await;
    assert_eq!(
        crate::accounts::placeholder::sweep(relay_of(&state))
            .await
            .unwrap(),
        420
    );
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_excluded"
        )
        .await,
        0,
        "expiry is nobody asking to be left out"
    );
    let log = modlog(&mut ann).await;
    let rows: Vec<&str> = log
        .iter()
        .filter(|r| r.action == "unclaimed_expired")
        .map(|r| r.detail.as_str())
        .collect();
    assert_eq!(
        rows,
        [
            "20 accounts nobody opened in 90 days",
            "200 accounts nobody opened in 90 days",
            "200 accounts nobody opened in 90 days",
        ]
    );
    // A delta makes them again
    let done = members(&mut ann, run, vec![member(5001, "x", &[])]).await;
    assert_eq!(done.made, 1, "{done:?}");
}
