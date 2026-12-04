//! Someone who leaves (deletes their account, takes Discord off) stays out of later runs.

use super::*;

// ── Leaving ──

#[tokio::test]
async fn deleting_ones_account_stops_the_next_import() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!(excluded_rows(&state).await, 0);
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    prove_with_discord(&state, &mut c).await;
    delete_own(&mut c, None).await;
    assert_eq!(excluded_rows(&state).await, 1);
    let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!((done.left_out, done.made), (1, 0), "{done:?}");
    assert!(relay_of(&state)
        .store()
        .user_by_username("dee")
        .await
        .unwrap()
        .is_none());
}

/// They took Discord off, so only the move's table names it; or they linked it after
/// the import, so only the credential does. Each brief read one of the two.
#[tokio::test]
async fn unlinking_then_deleting_still_stops_the_next_import() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    prove_with_discord(&state, &mut c).await;
    sql(
        &state,
        "DELETE FROM acct_credentials WHERE kind = 'oauth:discord'",
    )
    .await;
    delete_own(&mut c, None).await;
    assert_eq!(excluded_rows(&state).await, 1);
    let done = members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    assert_eq!((done.left_out, done.made), (1, 0), "{done:?}");

    // Never imported, and linked here: an ex-member's rows are theirs too
    let (mut w, _, _) = register_with(&state, "wendy").await;
    let wid = account(&state, "wendy").await.id;
    link_directly(&state, wid, "2002").await;
    delete_own(&mut w, Some((&state, "wendy"))).await;
    assert_eq!(excluded_rows(&state).await, 2);
    let done = members(&mut ann, run, vec![member(2002, "wendy", &[])]).await;
    assert_eq!((done.left_out, done.made), (1, 0), "{done:?}");
}

/// W1-34: linked here, then unlinked, then deleted: the account's Discord id was
/// forgotten at the unlink, and the delete took none of their imported posts.
#[tokio::test]
async fn linking_unlinking_then_deleting_still_takes_their_posts() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut w, _, _) = register_with(&state, "wendy").await;
    let wid = account(&state, "wendy").await.id;
    link_directly(&state, wid, "2002").await;
    password_again(&mut w, &state, "wendy").await;
    w.send(&ClientMessage::Account(AccountRequest::ProviderUnlink {
        kind: ProviderKind::Discord,
        secret: None,
        totp: None,
        recovery_code: None,
    }))
    .await;
    let r = w.expect("unlinked", |m| reply(m).is_some()).await;
    assert!(
        matches!(
            r,
            ServerMessage::Account(AccountReply::ProviderUnlinked { .. })
        ),
        "{r:?}"
    );
    assert_eq!(excluded_rows(&state).await, 0, "nothing yet: they are here");
    // Kept in the open: their export names it
    let exported = state
        .accounts
        .as_ref()
        .unwrap()
        .accounts
        .export(wid)
        .await
        .unwrap()
        .to_string();
    assert!(
        exported.contains(r#""discord_unlinked":["2002"]"#),
        "{exported}"
    );
    delete_own(&mut w, Some((&state, "wendy"))).await;
    assert_eq!(excluded_rows(&state).await, 1);
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_excluded \
                     WHERE dc_id = 2002 AND own = TRUE AND erase = TRUE"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &state,
            "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_dc_unlinked"
        )
        .await,
        0,
        "it went with the account"
    );
}

/// W1-31: a ban lifted for someone who deleted their own account stays lifted: the
/// next run made their banned row anew.
#[tokio::test]
async fn a_ban_lifted_on_someone_who_left_by_themselves_stays_lifted() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    let (mut c, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    prove_with_discord(&state, &mut c).await;
    delete_own(&mut c, None).await;
    // Banned on Discord too: a run makes their banned row
    let (made, _, _) = bans(&mut ann, run, &[1001]).await;
    assert_eq!(made, 1);
    let relay = state.accounts.as_ref().unwrap();
    assert!(relay
        .store()
        .user_by_username("dc-1001")
        .await
        .unwrap()
        .is_some());
    // The owner lifts it: the row goes, and no later run makes it
    let r = left_out(&mut ann, "1001", true, false).await;
    assert_eq!(
        excluded_ids(&r),
        [("1001".to_string(), true, true)],
        "still their own exit, and their posts stay gone"
    );
    assert!(relay
        .store()
        .user_by_username("dc-1001")
        .await
        .unwrap()
        .is_none());
    let (made, _, _) = bans(&mut ann, run, &[1001]).await;
    assert_eq!(made, 0, "lifted for good");
    assert!(relay
        .store()
        .user_by_username("dc-1001")
        .await
        .unwrap()
        .is_none());
    // Leaving them out again changes nothing of that
    left_out(&mut ann, "1001", true, true).await;
    assert_eq!(bans(&mut ann, run, &[1001]).await.0, 0);
    // The control: someone else's own exit, not lifted, is banned again
    let (mut e, _) = {
        members(&mut ann, run, vec![member(1002, "eve", &[])]).await;
        come(&state, &subject, 1002, &["eve"]).await.unwrap()
    };
    prove_with_discord(&state, &mut e).await;
    delete_own(&mut e, None).await;
    assert_eq!(bans(&mut ann, run, &[1002]).await.0, 1);
}

#[tokio::test]
async fn someone_else_deleted_says_nothing_of_a_discord_id() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut w, _, _) = register_with(&state, "wendy").await;
    delete_own(&mut w, Some((&state, "wendy"))).await;
    assert_eq!(
        excluded_rows(&state).await,
        0,
        "no Discord, nothing to keep out"
    );
}

// ── What the review of the move found ──

/// An undo forgets a run, and not that someone took their Discord off on purpose.
#[tokio::test]
async fn an_undo_does_not_link_discord_back_to_someone_who_took_it_off() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (_w, _, _) = register_with(&state, "wendy").await;
    let wendy = account(&state, "wendy").await;
    link_directly(&state, wendy.id, "1003").await;
    let (mut ann, secret, run) = running(&state).await;
    let rows = vec![
        member(1001, "dee", &[]),
        member(1002, "eve", &[]),
        member(1003, "wendy", &[]),
    ];
    members(&mut ann, run, rows).await;
    let (_dee, _) = come(&state, &subject, 1001, &["dee"]).await.unwrap();
    let (_eve, _) = come(&state, &subject, 1002, &["eve"]).await.unwrap();
    unlink(&state, "dee", 1001).await;
    unlink(&state, "wendy", 1003).await;
    end(&mut ann, run).await;

    let all = undo_all(&mut ann, run).await;
    assert_eq!(all.kept_claimed, 3, "they all count");
    for dc_id in [1001, 1002, 1003] {
        assert!(marked(&state, dc_id).await, "{dc_id}");
    }
    tidied(&state).await;

    let run = begin(&mut ann, &secret).await;
    let accounts = "SELECT CAST(COUNT(*) AS BIGINT) FROM acct_users";
    let before = count(&state, accounts).await;
    let dee_now = ImportMember {
        shown_as: "Her Discord Nick".into(),
        ..member(1001, "dee", &[])
    };
    let done = members(
        &mut ann,
        run,
        vec![
            dee_now,
            member(1002, "eve", &[]),
            member(1003, "wendy", &[]),
        ],
    )
    .await;
    assert_eq!((done.unlinked, done.made), (2, 0), "{done:?}");
    assert_eq!(count(&state, accounts).await, before, "no second account");
    assert!(linked_to(&state, 1001).await.is_none());
    assert!(linked_to(&state, 1003).await.is_none());
    let dee = account(&state, "dee").await;
    let shown = relay_of(&state).profiles(&[dee.id.0]).await.unwrap();
    assert_ne!(shown[0].name.as_deref(), Some("Her Discord Nick"));
    assert!(marked(&state, 1002).await, "eve is found by her credential");

    // And on a ban: someone who opened an account is named and left alone
    let (made, converted, claimed) = bans(&mut ann, run, &[1001]).await;
    assert_eq!((made, converted), (0, 0));
    assert_eq!(claimed, ["dee"]);
    let dee = account(&state, "dee").await;
    assert_eq!(dee.status, l4f_accounts::model::UserStatus::Active);
    assert!(linked_to(&state, 1001).await.is_none());
}

/// The other order: still linked at the undo, and it comes off before the next run.
#[tokio::test]
async fn taking_discord_off_after_an_undo_does_not_link_it_back_either() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    end(&mut ann, run).await;
    let all = undo_all(&mut ann, run).await;
    assert_eq!(all.kept_claimed, 1);
    tidied(&state).await;
    unlink(&state, "dee", 1001).await;

    let run = begin(&mut ann, &secret).await;
    let dee_now = ImportMember {
        shown_as: "Her Discord Nick".into(),
        ..member(1001, "dee", &[])
    };
    let done = members(&mut ann, run, vec![dee_now]).await;
    assert_eq!((done.unlinked, done.made), (1, 0), "{done:?}");
    let dee = account(&state, "dee").await;
    let shown = relay_of(&state).profiles(&[dee.id.0]).await.unwrap();
    assert_ne!(shown[0].name.as_deref(), Some("Her Discord Nick"));
    let (made, converted, claimed) = bans(&mut ann, run, &[1001]).await;
    assert_eq!((made, converted), (0, 0));
    assert_eq!(claimed, ["dee"]);
    let dee = account(&state, "dee").await;
    assert_eq!(dee.status, l4f_accounts::model::UserStatus::Active);
    assert!(linked_to(&state, 1001).await.is_none());

    // And a ban's removal still knows which rows were hers
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    let recent = at_ms(now_ms() - 600_000);
    let rows = vec![
        a_row(recent, 1001, "hers"),
        a_row(recent + 1, 9, "another's"),
    ];
    acked(&mut ann, run, 601, None, recent + 1, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 500, id).await;
    crate::bans::add(
        &state,
        crate::bans::Target::Account(dee.id.0),
        "dee",
        "selling pills",
        "someone",
        None,
    )
    .await
    .unwrap();
    let step = AdminOp::RemovePosts {
        name: "dee".into(),
        window_secs: 3600,
    };
    let r = op(&mut ann, step, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
        "{r:?}"
    );
    assert_eq!(reads(&mut bea, id).await, ["another's"]);
}

/// However its mark went, an account someone opened is not one a run left behind:
/// `a_run_that_died_between_writes_heals` is the control, with no identity.
#[tokio::test]
async fn an_opened_account_with_no_mark_is_not_adopted() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    members(&mut ann, run, vec![member(1001, "dee", &[])]).await;
    come(&state, &subject, 1001, &["dee"]).await.unwrap();
    unlink(&state, "dee", 1001).await;
    sql(&state, "DELETE FROM voipc_placeholders").await;

    let dee_now = ImportMember {
        shown_as: "Her Discord Nick".into(),
        ..member(1001, "dee", &[])
    };
    let done = members(&mut ann, run, vec![dee_now]).await;
    assert_eq!(
        (done.unlinked, done.made, done.updated),
        (1, 0, 0),
        "{done:?}"
    );
    assert!(done.failed.is_empty(), "{done:?}");
    let dee = account(&state, "dee").await;
    let shown = relay_of(&state).profiles(&[dee.id.0]).await.unwrap();
    assert_ne!(shown[0].name.as_deref(), Some("Her Discord Nick"));
    assert!(linked_to(&state, 1001).await.is_none());
    assert!(!marked(&state, 1001).await, "nothing written");

    let (made, converted, claimed) = bans(&mut ann, run, &[1001]).await;
    assert_eq!((made, converted), (0, 0));
    assert_eq!(claimed, ["dee"]);
    let dee = account(&state, "dee").await;
    assert_eq!(dee.status, l4f_accounts::model::UserStatus::Active);
    assert!(linked_to(&state, 1001).await.is_none());
    assert!(!marked(&state, 1001).await, "nothing written");
}
