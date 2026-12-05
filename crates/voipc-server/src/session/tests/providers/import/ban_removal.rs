//! A ban's removal of imported rows in its span.

use super::*;

// ── A ban's removal ──

async fn banned_and_removed(
    state: &Arc<ServerState>,
    c: &mut Client,
    info: &AccountInfo,
    name: &str,
    window_secs: u32,
) {
    crate::bans::add(
        state,
        crate::bans::Target::Account(info.id),
        name,
        "selling pills",
        "someone",
        None,
    )
    .await
    .unwrap();
    let step = AdminOp::RemovePosts {
        name: name.into(),
        window_secs,
    };
    let r = op(c, step, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
        "{r:?}"
    );
}

/// By when it was written: filed a minute ago makes no difference to something old.
#[tokio::test]
async fn a_bans_removal_takes_imported_rows_in_its_span_by_message_time() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let (recent, old) = (at_ms(now_ms() - 600_000), at_ms(now_ms() - 7_200_000));
    let rows = vec![
        a_row(old, 7, "old"),
        a_row(recent, 7, "recent"),
        a_row(recent + 1, 8, "another's"),
    ];
    acked(&mut ann, run, 601, None, recent + 1, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 9, id).await;
    let (_dan, dan) = register(&state, "dan").await;
    link_directly(&state, AccountId(dan.id), "7").await;
    while kicked(relay_of(&state)) {}
    banned_and_removed(&state, &mut ann, &dan, "dan", 3600).await;
    assert!(kicked(relay_of(&state)));

    // Before the worker, for everyone, and the row says how many
    assert_eq!(reads(&mut bea, id).await, ["another's", "old"]);
    let rows = modlog(&mut ann).await;
    let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
    assert_eq!(row.detail, "0 kept messages, last hour, 1 imported");
    assert_eq!(tidied(&state).await, 1);
    assert_eq!(rows_here(&state).await, 2);
}

#[tokio::test]
async fn everything_takes_all_of_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let (recent, old) = (at_ms(now_ms() - 600_000), at_ms(now_ms() - 7_200_000));
    let rows = vec![
        a_row(old, 7, "old"),
        a_row(recent, 7, "recent"),
        a_row(recent + 1, 8, "another's"),
    ];
    acked(&mut ann, run, 601, None, recent + 1, rows).await;
    let (_dan, dan) = register(&state, "dan").await;
    link_directly(&state, AccountId(dan.id), "7").await;
    banned_and_removed(&state, &mut ann, &dan, "dan", 0).await;
    assert_eq!(tidied(&state).await, 2);
    assert_eq!(rows_here(&state).await, 1);
    let rows = modlog(&mut ann).await;
    let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
    assert_eq!(row.detail, "0 kept messages, everything kept, 2 imported");
    // And what a later run sends of theirs goes the same way
    let later = at_ms(now_ms() + 60_000);
    let frame = vec![a_row(later, 7, "later")];
    assert_eq!(acked(&mut ann, run, 601, None, later, frame).await, (0, 1));
}

/// A guest has no account, so no Discord; a name behind a pseudonym resolves to none.
#[tokio::test]
async fn a_guest_or_a_pseudonym_takes_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "theirs")]).await;
    crate::bans::add(
        &state,
        crate::bans::Target::Addr("203.0.113.9".parse().unwrap()),
        "Guest-1234",
        "selling pills",
        "someone",
        None,
    )
    .await
    .unwrap();
    let step = AdminOp::RemovePosts {
        name: "Guest-1234".into(),
        window_secs: 3600,
    };
    let r = op(&mut ann, step, None).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::PostsRemoved { entries: 0, .. })
        ),
        "{r:?}"
    );
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes";
    assert_eq!(count(&state, q).await, 0);
    let rows = modlog(&mut ann).await;
    assert_eq!(rows[0].detail, "0 kept messages, last hour");
}

/// A count beside a pseudonym says something about who it is. The wish still holds.
#[tokio::test]
async fn a_pseudonyms_row_holds_no_count() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let recent = at_ms(now_ms() - 600_000);
    acked(
        &mut ann,
        run,
        601,
        None,
        recent,
        vec![a_row(recent, 7, "theirs")],
    )
    .await;
    let (_dan, dan) = register(&state, "dan").await;
    link_directly(&state, AccountId(dan.id), "7").await;
    crate::bans::add_as(
        &state,
        crate::bans::Target::Account(dan.id),
        "dan",
        Some("Guest-1234"),
        "selling pills",
        "someone",
        None,
    )
    .await
    .unwrap();
    let step = AdminOp::RemovePosts {
        name: "dan".into(),
        window_secs: 3600,
    };
    let r = op(&mut ann, step, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
        "{r:?}"
    );
    let rows = modlog(&mut ann).await;
    let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
    assert_eq!(row.target, "Guest-1234");
    assert_eq!(row.detail, "0 kept messages, last hour");
    assert_eq!(
        tidied(&state).await,
        1,
        "it went, and nobody can count it there"
    );
}

// ── What the review of the move found ──

/// `ArchiveMine` goes by what is linked: this only widens what a ban takes.
#[tokio::test]
async fn a_bans_removal_reaches_the_rows_of_someone_who_took_discord_off() {
    let (state, _db, subject) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = vec![member(7, "eve", &[]), member(8, "dee", &[])];
    members(&mut ann, run, rows).await;
    let (mut eve, _) = come(&state, &subject, 7, &["eve"]).await.unwrap();
    come(&state, &subject, 8, &["dee"]).await.unwrap();
    let recent = at_ms(now_ms() - 600_000);
    let rows = vec![
        a_row(recent, 7, "hers"),
        a_row(recent + 1, 8, "dee's"),
        a_row(recent + 2, 9, "another's"),
    ];
    acked(&mut ann, run, 601, None, recent + 2, rows).await;
    let id = lounge(&state).await;
    let mut bea = standing(&state, "bea", 500, id).await;
    unlink(&state, "eve", 7).await;
    let r = mine(&mut eve, ArchiveAction::Hide, ArchiveScope::Everything).await;
    assert!(refusal_of(&r).contains("Link your Discord"), "{r:?}");

    let removed = |name: &str| AdminOp::RemovePosts {
        name: name.into(),
        window_secs: 3600,
    };
    let ban = |who: [u8; 16], name: &'static str| {
        let state = state.clone();
        async move {
            crate::bans::add(
                &state,
                crate::bans::Target::Account(who),
                name,
                "selling pills",
                "someone",
                None,
            )
            .await
            .unwrap();
        }
    };
    ban(account(&state, "eve").await.id.0, "eve").await;
    let r = op(&mut ann, removed("eve"), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
        "{r:?}"
    );
    assert_eq!(reads(&mut bea, id).await, ["another's", "dee's"]);
    let rows = modlog(&mut ann).await;
    let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
    assert_eq!(row.detail, "0 kept messages, last hour, 1 imported");

    // Still linked, both say the same id: counted once
    ban(account(&state, "dee").await.id.0, "dee").await;
    let r = op(&mut ann, removed("dee"), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::PostsRemoved { .. })),
        "{r:?}"
    );
    assert_eq!(reads(&mut bea, id).await, ["another's"]);
    let rows = modlog(&mut ann).await;
    let row = rows.iter().find(|r| r.action == "remove_posts").unwrap();
    assert_eq!(row.detail, "0 kept messages, last hour, 1 imported");
}
