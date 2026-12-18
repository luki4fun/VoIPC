//! A channel private on Discord stays narrow here.

use super::*;

// ── What was private stays narrow ──

/// Its whole archive goes with it and no later run brings it back, so it takes what
/// `ArchiveDelete` takes. Asked before the code: nothing asks for what it will refuse.
#[tokio::test]
async fn a_channel_holding_an_archive_takes_an_admin_to_delete() {
    const ONLY_AN_ADMIN: &str =
        "This channel holds what came from Discord: only an admin can delete it.";
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    assert!(categories(&mut ann, run, vec![a_category(801, "Talk")])
        .await
        .is_empty());
    let empty = a_channel(602, "empty");
    let hidden = a_channel(603, "hidden");
    let inside = ImportChannel {
        category: Some(801),
        ..a_channel(604, "inside")
    };
    assert!(channels(&mut ann, run, vec![empty, hidden, inside])
        .await
        .is_empty());
    for channel in [601, 603, 604] {
        let row = a_row(100, 7, "hi");
        let stored = acked(&mut ann, run, channel, None, 100, vec![row]).await;
        assert_eq!(stored, (1, 0));
    }
    let (hidden_id, ..) = live(&state, 603).await.unwrap();
    let gate = ChannelGate {
        groups: strings(&["crew"]),
        speakers: vec![],
    };
    let r = op(
        &mut ann,
        AdminOp::GateSet {
            channel_id: hidden_id,
            gate,
        },
        None,
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    let (mut chan, _, secret) = holder(&state, "chan", &["voipc:channels"]).await;
    let delete = |id| AdminOp::ChannelDelete { id };

    let (lounge_id, ..) = live(&state, 601).await.unwrap();
    let r = op(&mut chan, delete(lounge_id), None).await;
    assert_eq!(refusal_of(&r), ONLY_AN_ADMIN);
    assert!(live(&state, 601).await.is_some());
    assert_eq!(tidied(&state).await, 0);
    assert_eq!(rows_here(&state).await, 3);
    assert!(
        !modlog(&mut ann)
            .await
            .iter()
            .any(|m| m.action == "channel_delete"),
        "nothing happened"
    );
    // Behind a gate they do not pass, it answers as one that does not exist
    let behind = op(&mut chan, delete(hidden_id), None).await;
    let random = op(&mut chan, delete(987_654), None).await;
    assert_eq!(refusal_of(&behind), "channel does not exist");
    assert_eq!(refusal_of(&behind), refusal_of(&random));

    // No rows under it: theirs to delete, with a code
    let (empty_id, ..) = live(&state, 602).await.unwrap();
    let r = op(&mut chan, delete(empty_id), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::StepUp)),
        "{r:?}"
    );
    assert!(live(&state, 602).await.is_some());
    let r = op(&mut chan, delete(empty_id), Some(code(&secret))).await;
    saved(&r);
    assert!(live(&state, 602).await.is_none());
    // One made in the app: the same
    let r = op(&mut chan, save_op(None, "made", true, None), None).await;
    let AccountReply::Admin(AdminReply::ChannelDone {
        channel_id: Some(made),
    }) = r
    else {
        panic!("{r:?}")
    };
    saved(&op(&mut chan, delete(made), None).await);

    // Its category going takes nothing from it
    let category = state.layout.read().await.categories[0].id;
    let step = AdminOp::CategoryDelete { id: category };
    saved(&op(&mut chan, step, None).await);
    assert!(live(&state, 604).await.is_some());
    assert_eq!(tidied(&state).await, 0);
    assert_eq!(rows_here(&state).await, 3);

    // `*` may, and then the rows go
    saved(&op(&mut ann, delete(lounge_id), None).await);
    assert!(live(&state, 601).await.is_none());
    assert_eq!(tidied(&state).await, 1);
    assert_eq!(rows_here(&state).await, 2);
}

#[tokio::test]
async fn opening_a_private_archive_takes_an_admin() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Crew", 0), role(12, "Core", 0)],
    )
    .await;
    let private = ImportChannel {
        see: ImportGate::Roles(vec![11, 12]),
        ..a_channel(602, "staff")
    };
    assert!(
        channels(&mut ann, run, vec![private, a_channel(603, "open")])
            .await
            .is_empty()
    );
    let staff = live(&state, 602).await.unwrap().0;
    let open = live(&state, 603).await.unwrap().0;
    let (mut chan, info, _) = holder(&state, "chan", &["voipc:channels"]).await;
    give(&state, info.id, "crew", true).await;

    let gate_set = |channel_id, groups: &[&str]| AdminOp::GateSet {
        channel_id,
        gate: ChannelGate {
            groups: strings(groups),
            speakers: vec![],
        },
    };
    let saved_gate = |id, groups: &[&str]| {
        save_op(
            Some(id),
            "staff",
            true,
            Some(ChannelGate {
                groups: strings(groups),
                speakers: vec![],
            }),
        )
    };
    // Empty is open, and every account holds `user`: neither is narrower
    for groups in [&[][..], &["user"][..], &["crew", "user"][..]] {
        let r = op(&mut chan, gate_set(staff, groups), None).await;
        assert!(
            refusal_of(&r).contains("only an admin"),
            "{groups:?}: {r:?}"
        );
        let r = op(&mut chan, saved_gate(staff, groups), None).await;
        assert!(
            refusal_of(&r).contains("only an admin"),
            "{groups:?}: {r:?}"
        );
    }
    assert_eq!(gate_of(&state, 602).await.groups, ["core", "crew"]);
    // The speakers are not who reads
    let speakers = AdminOp::GateSet {
        channel_id: staff,
        gate: ChannelGate {
            groups: strings(&["core", "crew"]),
            speakers: strings(&["crew"]),
        },
    };
    let r = op(&mut chan, speakers, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    // Taking one group away is narrower, and allowed
    let r = op(&mut chan, gate_set(staff, &["crew"]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    assert_eq!(gate_of(&state, 602).await.groups, ["crew"]);
    // The way back up is not
    let r = op(&mut chan, gate_set(staff, &["core", "crew"]), None).await;
    assert!(refusal_of(&r).contains("only an admin"), "{r:?}");

    // A channel that was open on Discord: the control
    for groups in [&["user"][..], &[][..]] {
        let r = op(&mut chan, gate_set(open, groups), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
    }

    // `*` may, and then who edits it may close it again, since open was everyone
    let r = op(&mut ann, gate_set(staff, &[]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    let r = op(&mut chan, gate_set(staff, &["crew"]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
}

// ── What the review of the move found ──

const PRIVATE_NOW: &str = "Private on Discord now and open here. Give it a gate, then run again.";

/// No new state: `archive_private` only goes one way, so a brief closure on Discord
/// would block the channel for good.
#[tokio::test]
async fn a_channel_closed_on_discord_since_is_named_while_it_is_open_here() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    for see in [ImportGate::Closed, ImportGate::Roles(vec![11])] {
        let row = ImportChannel {
            see,
            ..a_channel(601, "lounge")
        };
        let named = channels(&mut ann, run, vec![row]).await;
        assert_eq!(named, [(601, PRIVATE_NOW.to_string())]);
    }
    assert!(!is_private(&state, 601).await, "nothing was stored");
    assert!(gate_of(&state, 601).await.groups.is_empty());
    // Open on Discord again: the control, and it goes on as if nothing happened
    let open = a_channel(601, "lounge");
    assert!(channels(&mut ann, run, vec![open]).await.is_empty());

    // A gate set by hand is what the words ask for, and it stays that gate
    let (id, ..) = live(&state, 601).await.unwrap();
    let gate = ChannelGate {
        groups: strings(&["crew"]),
        speakers: vec![],
    };
    let step = AdminOp::GateSet {
        channel_id: id,
        gate,
    };
    let r = op(&mut ann, step, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    let closed = ImportChannel {
        see: ImportGate::Closed,
        ..a_channel(601, "lounge")
    };
    assert!(channels(&mut ann, run, vec![closed]).await.is_empty());
    assert_eq!(gate_of(&state, 601).await.groups, ["crew"]);
}

/// The gate those words asked for is what keeps its new rows from everyone: past `*`
/// it may only narrow from then on. Open there too, nothing changes.
#[tokio::test]
async fn a_channel_closed_since_and_gated_by_hand_is_private_from_then_on() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    roles(
        &mut ann,
        run,
        vec![role(11, "Crew", 0), role(12, "Core", 0)],
    )
    .await;
    assert!(channels(&mut ann, run, vec![a_channel(602, "open")])
        .await
        .is_empty());
    let gate_set = |channel_id, groups: &[&str]| AdminOp::GateSet {
        channel_id,
        gate: ChannelGate {
            groups: strings(groups),
            speakers: vec![],
        },
    };
    let (closed_there, ..) = live(&state, 601).await.unwrap();
    let (open_there, ..) = live(&state, 602).await.unwrap();
    for id in [closed_there, open_there] {
        let r = op(&mut ann, gate_set(id, &["core", "crew"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
    }
    let rows = vec![
        ImportChannel {
            see: ImportGate::Closed,
            ..a_channel(601, "lounge")
        },
        a_channel(602, "open"),
    ];
    assert!(channels(&mut ann, run, rows).await.is_empty());
    assert!(is_private(&state, 601).await);
    assert!(!is_private(&state, 602).await);

    let (mut chan, info, _) = holder(&state, "chan", &["voipc:channels"]).await;
    give(&state, info.id, "crew", true).await;
    for groups in [&[][..], &["user"][..], &["core", "crew", "user"][..]] {
        let r = op(&mut chan, gate_set(closed_there, groups), None).await;
        assert!(
            refusal_of(&r).contains("only an admin"),
            "{groups:?}: {r:?}"
        );
    }
    assert_eq!(gate_of(&state, 601).await.groups, ["core", "crew"]);
    let r = op(&mut chan, gate_set(closed_there, &["crew"]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    // The control: the same gate on a channel Discord still has open
    let r = op(&mut chan, gate_set(open_there, &[]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
}

/// Every account holds `user`, so a gate of it keeps nobody with an account out.
#[tokio::test]
async fn a_gate_of_user_counts_as_open_for_what_was_private() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = filing(&state).await;
    roles(&mut ann, run, vec![role(11, "Crew", 0)]).await;
    let gate_set = |channel_id, groups: &[&str]| AdminOp::GateSet {
        channel_id,
        gate: ChannelGate {
            groups: strings(groups),
            speakers: vec![],
        },
    };
    let (lounge, ..) = live(&state, 601).await.unwrap();
    let r = op(&mut ann, gate_set(lounge, &["user"]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    let closed = |dc_id, name| ImportChannel {
        see: ImportGate::Closed,
        ..a_channel(dc_id, name)
    };
    let named = channels(&mut ann, run, vec![closed(601, "lounge")]).await;
    assert_eq!(named, [(601, PRIVATE_NOW.to_string())]);
    assert!(!is_private(&state, 601).await, "nothing was stored");

    // One already flagged takes no rows behind it
    assert!(channels(&mut ann, run, vec![closed(602, "staff")])
        .await
        .is_empty());
    assert!(is_private(&state, 602).await);
    let (staff, ..) = live(&state, 602).await.unwrap();
    let r = op(&mut ann, gate_set(staff, &["user"]), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
        "{r:?}"
    );
    let filable = crate::accounts::archive::filing::may_file(&state, relay_of(&state), 602)
        .await
        .unwrap();
    assert!(filable.is_err(), "{filable:?}");

    // The control: a gate that keeps someone out passes both
    for id in [lounge, staff] {
        let r = op(&mut ann, gate_set(id, &["crew"]), None).await;
        assert!(
            matches!(r, AccountReply::Admin(AdminReply::Gate { .. })),
            "{r:?}"
        );
    }
    assert!(channels(&mut ann, run, vec![closed(601, "lounge")])
        .await
        .is_empty());
    assert!(is_private(&state, 601).await);
    let filable = crate::accounts::archive::filing::may_file(&state, relay_of(&state), 602)
        .await
        .unwrap();
    assert!(filable.is_ok(), "{filable:?}");
}
