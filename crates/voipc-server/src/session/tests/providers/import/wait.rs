//! The new-member wait for imported accounts: who serves it, who is exempt.

use super::*;

// ── The wait ──

async fn with_wait(mins: u32) -> (Arc<ServerState>, TempDb, Arc<Mutex<String>>) {
    relay_then(RegistrationMode::Open, |_, s| {
        s.new_member_wait_mins = mins;
    })
    .await
}

fn is_held(state: &ServerState, name: &str) -> bool {
    let sid = *state.username_to_session.get(name).unwrap();
    let s = state.sessions.get(&sid).unwrap();
    s.silence.voice() && s.silence.text() && s.silence.direct()
}

#[tokio::test]
async fn a_long_standing_member_does_not_wait() {
    let (state, _db, subject) = with_wait(7 * 24 * 60).await;
    let (mut ann, _, run) = running(&state).await;
    members(
        &mut ann,
        run,
        vec![
            joined(1001, "old", 3650 * DAY, &[]),
            joined(1002, "new", DAY, &[]),
        ],
    )
    .await;
    let (mut o, _) = come(&state, &subject, 1001, &["old"]).await.unwrap();
    settled(&mut o).await;
    assert!(!is_held(&state, "old"), "years in the Discord: served");
    // The control: the same row, joined a day before the import
    let (mut n, _) = come(&state, &subject, 1002, &["new"]).await.unwrap();
    settled(&mut n).await;
    assert!(is_held(&state, "new"));
}

#[tokio::test]
async fn an_old_row_does_not_exempt_whoever_claims_it() {
    let (state, _db, subject) = with_wait(7 * 24 * 60).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![joined(1001, "dee", 31 * DAY, &[])]).await;
    // The row is 30 days old, the person joined a day before it was made
    sql(
        &state,
        &format!(
            "UPDATE voipc_placeholders SET imported_at = imported_at - {}",
            30 * DAY
        ),
    )
    .await;
    sql(
        &state,
        &format!(
            "UPDATE acct_users SET created_at = created_at - {} WHERE username = 'dee'",
            30 * DAY
        ),
    )
    .await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    settled(&mut c).await;
    assert!(is_held(&state, "dee"), "from the claim, not from the row");
}

#[tokio::test]
async fn an_autorole_does_not_exempt_and_a_group_given_here_does() {
    let (state, _db, subject) = with_wait(60).await;
    let (mut ann, _, run) = running(&state).await;
    group(&state, "crew", None, &[]).await;
    roles(&mut ann, run, vec![role(11, "Newcomers", 0)]).await;
    members(&mut ann, run, vec![joined(1001, "dee", 60, &[11])]).await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    settled(&mut c).await;
    let id = account(&state, "dee").await.id.0;
    let sid = *state.account_sessions.get(&id).unwrap();
    {
        let s = state.sessions.get(&sid).unwrap();
        let groups = &s.account.as_ref().unwrap().standing.groups;
        assert!(groups.contains(&"newcomers".to_string()), "{groups:?}");
    }
    assert!(is_held(&state, "dee"), "any bot gives that one");
    give(&state, id, "crew", true).await;
    settled(&mut c).await;
    assert!(!is_held(&state, "dee"), "somebody here chose them");
}

#[tokio::test]
async fn a_group_deleted_and_made_anew_lifts_the_wait_again() {
    let (state, _db, _) = with_wait(60).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    let relay = relay_of(&state);
    assert!(relay.imported_groups.contains_key("crew"));
    let r = op(
        &mut ann,
        AdminOp::GroupDelete {
            name: "crew".into(),
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    assert!(
        !relay.imported_groups.contains_key("crew"),
        "no longer from the move"
    );
}

#[tokio::test]
async fn a_granted_twin_exempts() {
    let (state, _db, subject) = with_wait(60).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(11, "Mods", discord::KICK_MEMBERS)]).await;
    members(&mut ann, run, vec![joined(1001, "dee", 60, &[11])]).await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    settled(&mut c).await;
    assert!(is_held(&state, "dee"));
    totp_on(&mut c).await;
    let id = account(&state, "dee").await.id.0;
    let r = op(
        &mut ann,
        AdminOp::PowerAnswer {
            id,
            group: "mods-power".into(),
            grant: true,
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PowerWaiting { .. })),
        "{r:?}"
    );
    settled(&mut c).await;
    assert!(!is_held(&state, "dee"), "the owner said OK");
}

#[tokio::test]
async fn a_reclaimed_placeholder_waits_from_the_new_claim() {
    let (state, _db, subject) = with_wait(60).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![joined(1001, "dee", 3650 * DAY, &[])]).await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    settled(&mut c).await;
    assert!(!is_held(&state, "dee"), "the control: served, on Discord");
    drop(c);
    let relay = relay_of(&state);
    let user = account(&state, "dee").await;
    relay.reclaim(&relay.ctx(LO, "test"), &user).await.unwrap();
    let (mut again, _) = come(&state, &subject, 1001, &[]).await.unwrap();
    settled(&mut again).await;
    assert!(is_held(&state, "dee"), "the next may be someone else");
}

#[tokio::test]
async fn wait_off_reads_nothing() {
    let (state, _db, subject) = with_wait(0).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![joined(1001, "dee", 60, &[])]).await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    settled(&mut c).await;
    let id = account(&state, "dee").await.id.0;
    let sid = *state.account_sessions.get(&id).unwrap();
    let s = state.sessions.get(&sid).unwrap();
    assert_eq!(s.account.as_ref().unwrap().wait_from, None);
    assert!(!s.silence.voice());
}

#[tokio::test]
async fn ordinary_accounts_still_count_from_created_at() {
    let (state, _db, _) = with_wait(60).await;
    let (mut w, wi) = register(&state, "wendy").await;
    settled(&mut w).await;
    assert!(is_held(&state, "wendy"));
    let sid = *state.account_sessions.get(&wi.id).unwrap();
    let s = state.sessions.get(&sid).unwrap();
    assert_eq!(
        s.account.as_ref().unwrap().wait_from,
        None,
        "the move does not know them"
    );
}

/// A failed read says so: it never quietly counts from `created_at`, which would
/// free a row imported long ago.
#[tokio::test]
async fn a_failed_read_of_the_wait_refuses_the_sign_in() {
    let (state, _db, subject) = with_wait(60).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![joined(1001, "dee", 60, &[])]).await;
    let (c, signed) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let key = voipc_crypto::account::recovery_parse(signed.recovery.as_ref().unwrap()).unwrap();
    drop(c);
    tokio::time::sleep(Duration::from_millis(100)).await;
    sql(&state, "ALTER TABLE voipc_placeholders RENAME TO gone").await;
    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let refused = sign_in(&state, ticket, Choice::Recovery(key)).await;
    sql(&state, "ALTER TABLE gone RENAME TO voipc_placeholders").await;
    assert!(
        refused.err().unwrap().contains("Something went wrong"),
        "signed in with no idea of their wait"
    );
    // The control: with the table back, the same key gets in
    let (url, code, ticket) = open_page(&state).await;
    browser(&state, &url, &code).await;
    let (mut c, _) = sign_in(&state, ticket, Choice::Recovery(key))
        .await
        .unwrap();
    settled(&mut c).await;
    assert!(is_held(&state, "dee"));
}
