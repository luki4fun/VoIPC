//! What an operator deletes from the archive.

use super::*;

// ── What an operator takes ──

#[tokio::test]
async fn an_operator_deletes_by_author_with_a_code_and_a_nameless_row() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = text_rows(&[
        (100, 7, "theirs"),
        (101, 7, "theirs too"),
        (102, 8, "another's"),
    ]);
    acked(&mut ann, run, 601, None, 102, rows).await;
    let (mut boss, _, secret) = admin_account(&state, "boss").await;
    let step = || AdminOp::ArchiveDelete {
        target: ArchiveTarget::Author { id: "7".into() },
    };
    let (mut ban, _, ban_secret) = holder(&state, "ban", &["voipc:ban", "voipc:modlog"]).await;
    let r = op(&mut ban, step(), Some(code(&ban_secret))).await;
    assert!(refusal_of(&r).contains("Only an admin"), "{r:?}");
    let r = op(&mut boss, step(), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::StepUp)),
        "{r:?}"
    );
    assert_eq!(tidied(&state).await, 0, "nothing without the code");

    let r = op(&mut boss, step(), Some(code(&secret))).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::ArchiveDeleted { rows: 2 })
        ),
        "{r:?}"
    );
    assert!(kicked(relay_of(&state)));
    let rows = modlog(&mut boss).await;
    assert_eq!(
        (
            rows[0].action.as_str(),
            rows[0].target.as_str(),
            rows[0].detail.as_str()
        ),
        ("archive_delete", "", "2 imported posts")
    );
    assert_eq!(tidied(&state).await, 2);
    assert!(row_at(&state, 601, 0, 102).await.is_some());

    // No id of nobody: 0 would be a wish about whoever wrote anything
    for id in ["0", "", "-1", "18446744073709551615", "x"] {
        let bad = AdminOp::ArchiveDelete {
            target: ArchiveTarget::Author { id: id.into() },
        };
        let r = op(&mut boss, bad, None).await;
        assert!(refusal_of(&r).contains("Discord id"), "{id}: {r:?}");
    }
}

/// No row, no step: the log says everything that went.
#[tokio::test]
async fn what_cannot_be_kept_deletes_nothing() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    acked(&mut ann, run, 601, None, 100, vec![a_row(100, 7, "theirs")]).await;
    sql(
        &state,
        "CREATE TRIGGER stop_it BEFORE INSERT ON voipc_modlog BEGIN SELECT RAISE(ABORT, 'stopped'); END",
    )
    .await;
    let step = AdminOp::ArchiveDelete {
        target: ArchiveTarget::Author { id: "7".into() },
    };
    let r = op(&mut ann, step, None).await;
    assert!(refusal_of(&r).contains("could not be kept"), "{r:?}");
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_archive_wishes";
    assert_eq!(count(&state, q).await, 0);
    let wishes = relay_of(&state).wishes();
    use crate::accounts::db::archive::{verdict, Verdict};
    assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Shown);
}

#[tokio::test]
async fn one_message_of_an_anonymised_author_can_go() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    let rows = vec![
        ImportMessage {
            author: None,
            author_name: "Former member".into(),
            ..a_row(100, 1, "doxxes someone")
        },
        ImportMessage {
            author: None,
            author_name: "Former member".into(),
            ..a_row(101, 1, "harmless")
        },
        a_row(102, 7, "named"),
    ];
    acked(&mut ann, run, 601, None, 102, rows).await;
    let id = lounge(&state).await;
    let step = AdminOp::ArchiveDelete {
        target: ArchiveTarget::Message {
            channel_id: id,
            id: "100".into(),
        },
    };
    let r = op(&mut ann, step, None).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::ArchiveDeleted { rows: 1 })
        ),
        "{r:?}"
    );
    let rows = modlog(&mut ann).await;
    assert_eq!(
        (rows[0].detail.as_str(), rows[0].target.as_str()),
        ("one imported post", "")
    );
    let mut bea = standing(&state, "bea", 9, id).await;
    assert_eq!(reads(&mut bea, id).await, ["named", "harmless"]);
    assert_eq!(tidied(&state).await, 1);
    assert_eq!(rows_here(&state).await, 2);

    let bad = AdminOp::ArchiveDelete {
        target: ArchiveTarget::Message {
            channel_id: 9_999,
            id: "100".into(),
        },
    };
    let r = op(&mut ann, bad, None).await;
    assert!(refusal_of(&r).contains("nothing from Discord"), "{r:?}");
}

/// A wish keyed 0 means whoever wrote it. An id of 0 must never get there.
#[tokio::test]
async fn an_excluded_id_of_0_erases_nobody() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    sql(
        &state,
        "INSERT INTO voipc_import_excluded (dc_id, own, erase, at) VALUES (0, TRUE, TRUE, 1)",
    )
    .await;
    crate::accounts::db::archive::load(relay_of(&state))
        .await
        .unwrap();
    let wishes = relay_of(&state).wishes();
    use crate::accounts::db::archive::{verdict, Verdict};
    assert_eq!(verdict(&wishes, Some(7), 601, 100), Verdict::Shown);
    assert_eq!(verdict(&wishes, None, 601, 100), Verdict::Shown);
}
