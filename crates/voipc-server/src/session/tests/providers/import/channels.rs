//! The channels, categories and emotes a run makes.

use super::*;

// ── Channels, categories, emotes ──

fn told_of(all: &[ServerMessage]) -> Vec<String> {
    all.iter()
        .filter_map(|m| match m {
            ServerMessage::ChannelCreated { channel } => Some(channel.name.clone()),
            _ => None,
        })
        .collect()
}

fn layouts_in(all: &[ServerMessage]) -> usize {
    all.iter()
        .filter(|m| matches!(m, ServerMessage::ChannelLayout { .. }))
        .count()
}

#[tokio::test]
async fn channels_land_in_order_with_their_options() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let budget = state.channel_budget.load(Ordering::Relaxed);
    let cats = vec![a_category(501, "  Talk "), a_category(502, "Rooms")];
    assert!(categories(&mut ann, run, cats).await.is_empty());
    let mut lounge = a_channel(601, "lounge");
    lounge.description = "a topic".into();
    lounge.category = Some(501);
    lounge.slow_mode_secs = 30;
    lounge.nsfw = true;
    let mut news = a_channel(602, "news");
    news.announce = true;
    news.category = Some(501);
    let mut room = a_channel(603, "Room");
    room.text = false;
    room.max_users = 5;
    room.screen_share = false;
    // No voice channel can have this: not refused for it, only not carried
    room.announce = true;
    room.category = Some(502);
    let mut stray = a_channel(604, "stray");
    stray.category = Some(999);
    let rows = vec![lounge, news, room, stray];
    assert!(channels(&mut ann, run, rows).await.is_empty());
    assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget + 4);

    let (id, i, gate, kept) = live(&state, 601).await.unwrap();
    assert!(kept, "the app's, so it can be edited and deleted");
    assert_eq!(gate, ChannelGate::default());
    assert_eq!(i.description, "a topic");
    assert_eq!((i.slow_mode_secs, i.nsfw, i.auto_join), (30, true, true));
    assert!(i.text && !i.announce);
    assert_eq!(i.log, "c:dc-601", "a log that outlives its name");
    assert!(live(&state, 602).await.unwrap().1.announce);
    let room = live(&state, 603).await.unwrap().1;
    assert!(!room.text && !room.screen_share && !room.announce);
    assert_eq!(room.max_users, 5);

    let sid = sid_of(&state, account(&state, "ann").await.id.0);
    let ServerMessage::ChannelLayout {
        categories: cats,
        channels: places,
    } = crate::layout::for_session(&state, sid).await
    else {
        unreachable!()
    };
    let names: Vec<&str> = cats.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Talk", "Rooms"], "trimmed, and in order");
    let order: Vec<u32> = places.iter().map(|p| p.channel_id).collect();
    let mut want = Vec::new();
    for dc_id in [601, 602, 603, 604] {
        want.push(live(&state, dc_id).await.unwrap().0);
    }
    assert_eq!(order, want);
    assert_eq!(places[0].channel_id, id);
    assert_eq!(places[0].category, Some(cats[0].id));
    assert_eq!(places[2].category, Some(cats[1].id));
    assert_eq!(places[3].category, None, "a category nobody made");

    // All of it again after a start
    let after = super::super::layouts::restart(&db, Vec::new()).await;
    for dc_id in [601, 602, 603, 604] {
        let (_, i, _, kept) = live(&after, dc_id).await.unwrap();
        assert!(kept, "{}", i.name);
    }
    assert_eq!(live(&after, 601).await.unwrap().1.slow_mode_secs, 30);
    assert_eq!(after.layout.read().await.categories.len(), 2);
}

/// Its gate, its row and the ledger's, all or none: a channel left half made could come
/// back open at the next start, or never be made at all.
#[tokio::test]
async fn a_channel_that_cannot_be_kept_is_not_there() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let mut row = a_channel(601, "staff");
    row.see = ImportGate::Closed;
    let budget = state.channel_budget.load(Ordering::Relaxed);
    // The last of its three writes fails
    sql(
        &state,
        "CREATE TRIGGER stop_it BEFORE INSERT ON voipc_import_items \
                 BEGIN SELECT RAISE(ABORT, 'stopped'); END",
    )
    .await;
    let step = AdminOp::ImportChannels {
        run,
        rows: vec![row],
    };
    let r = op(&mut ann, step.clone(), None).await;
    assert!(frame_refusal(&r).contains("could not keep"), "{r:?}");
    assert!(live(&state, 601).await.is_none());
    assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget);
    for table in ["voipc_gates", "voipc_channels"] {
        let q = format!("SELECT CAST(COUNT(*) AS BIGINT) FROM {table}");
        assert_eq!(count(&state, &q).await, 0, "{table}");
    }
    // The control: nothing else stopped it
    sql(&state, "DROP TRIGGER stop_it").await;
    assert!(refused_rows(op(&mut ann, step, None).await).is_empty());
    assert_eq!(gate_of(&state, 601).await.groups, strings(&["admin"]));
    assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget + 1);
}

#[tokio::test]
async fn a_moved_text_channel_asks_to_be_followed_and_a_later_run_leaves_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    roles(&mut ann, run, vec![role(12, "Mods", discord::KICK_MEMBERS)]).await;
    let open = || a_channel(601, "open");
    let gated = || {
        let mut gated = a_channel(602, "gated");
        gated.see = ImportGate::Roles(vec![12]);
        gated
    };
    let mut room = a_channel(603, "room");
    room.text = false;
    assert!(channels(&mut ann, run, vec![open(), gated(), room])
        .await
        .is_empty());
    assert!(live(&state, 601).await.unwrap().1.auto_join);
    assert!(
        live(&state, 602).await.unwrap().1.auto_join,
        "a gate says who may, not whether"
    );
    assert!(!live(&state, 603).await.unwrap().1.auto_join, "the control");

    let (id, info, _, _) = live(&state, 601).await.unwrap();
    let reply = op(
        &mut ann,
        AdminOp::ChannelSave {
            id: Some(id),
            name: info.name,
            description: info.description,
            text: true,
            auto_join: false,
            category: None,
            gate: None,
        },
        None,
    )
    .await;
    assert!(matches!(reply, AccountReply::Admin(_)), "{reply:?}");
    assert!(channels(&mut ann, run, vec![open()]).await.is_empty());
    assert!(
        !live(&state, 601).await.unwrap().1.auto_join,
        "an untick stays"
    );
}

#[tokio::test]
async fn a_gate_cannot_name_a_group() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let rows = vec![role(11, "Crew", 0), role(12, "Mods", discord::KICK_MEMBERS)];
    roles(&mut ann, run, rows).await;

    let mut listed = a_channel(601, "listed");
    listed.see = ImportGate::Roles(vec![12, 11, 11, 999]);
    listed.speak = ImportGate::Roles(vec![11]);
    let mut closed = a_channel(602, "closed");
    closed.see = ImportGate::Closed;
    closed.speak = ImportGate::Closed;
    let mut unknown = a_channel(603, "unknown");
    unknown.see = ImportGate::Roles(vec![999]);
    let mut empty = a_channel(604, "empty");
    empty.see = ImportGate::Roles(vec![]);
    let open = a_channel(605, "open");
    let mut muted = a_channel(606, "muted");
    muted.speak = ImportGate::Closed;
    let rows = vec![listed, closed, unknown, empty, open, muted];
    assert!(channels(&mut ann, run, rows).await.is_empty());

    let listed = gate_of(&state, 601).await;
    assert_eq!(
        listed.groups,
        strings(&["crew", "mods"]),
        "each once, and never its -power twin"
    );
    assert_eq!(listed.speakers, strings(&["crew"]));
    for dc_id in [602, 603, 604] {
        assert_eq!(gate_of(&state, dc_id).await.groups, strings(&["admin"]));
        assert!(is_private(&state, dc_id).await, "{dc_id}");
    }
    assert_eq!(gate_of(&state, 602).await.speakers, strings(&["admin"]));
    assert!(is_private(&state, 601).await);
    // The control: what Discord left open comes open, and a list closing speech is no
    // gate on who reads
    assert_eq!(gate_of(&state, 605).await, ChannelGate::default());
    assert!(!is_private(&state, 605).await);
    let muted = gate_of(&state, 606).await;
    assert!(muted.groups.is_empty());
    assert_eq!(muted.speakers, strings(&["admin"]));
    assert!(!is_private(&state, 606).await);

    // It holds for people: the closed one takes only `*`
    let (_bob, bob) = register(&state, "bob").await;
    let ann_id = account(&state, "ann").await.id.0;
    let groups = gate_of(&state, 603).await.groups;
    assert!(!state.passes(sid_of(&state, bob.id), &groups));
    assert!(state.passes(sid_of(&state, ann_id), &groups));
    // ... and it is kept, so a start does not open it
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gates \
                     WHERE conv = 'c:dc-603' AND may_join = 'admin'";
    assert_eq!(count(&state, q).await, 1);
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_gates WHERE conv = 'c:dc-605'";
    assert_eq!(count(&state, q).await, 0);
}

#[tokio::test]
async fn a_list_past_sixteen_is_narrower_and_never_wider() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let ids: Vec<u64> = (21..41).collect();
    let rows = ids
        .iter()
        .map(|id| role(*id, &format!("group{id}"), 0))
        .collect();
    roles(&mut ann, run, rows).await;
    let mut wide = a_channel(601, "wide");
    wide.see = ImportGate::Roles(ids);
    assert!(channels(&mut ann, run, vec![wide]).await.is_empty());
    let groups = gate_of(&state, 601).await.groups;
    assert_eq!(groups.len(), crate::gates::MAX_GROUPS);
    assert!(groups.contains(&"group21".to_string()));
    assert!(!groups.contains(&"group40".to_string()));
}

#[tokio::test]
async fn who_may_not_see_it_is_not_told() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let (mut bob, bob_info) = register(&state, "bob").await;
    settled(&mut bob).await;
    settled(&mut ann).await;
    let mut secret = a_channel(601, "secret");
    secret.see = ImportGate::Closed;
    let rows = vec![secret, a_channel(602, "open")];
    ann.send(&admin_op(AdminOp::ImportChannels { run, rows }, None))
        .await;
    let to_ann = heard(&mut ann).await;
    assert_eq!(told_of(&to_ann), ["secret", "open"]);
    let to_bob = heard(&mut bob).await;
    assert_eq!(told_of(&to_bob), ["open"]);
    assert_eq!(layouts_in(&to_bob), 1, "one a frame, not one a channel");
    let list = state.channel_list_for(sid_of(&state, bob_info.id)).await;
    assert!(list.iter().any(|c| c.name == "open"));
    assert!(!list.iter().any(|c| c.name == "secret"));
}

#[tokio::test]
async fn general_text_imports_and_can_be_edited() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let rows = vec![a_channel(601, "general"), a_channel(602, "other")];
    assert!(channels(&mut ann, run, rows).await.is_empty());
    let (id, ..) = live(&state, 601).await.unwrap();
    let step = AdminOp::ChannelSave {
        id: Some(id),
        name: "general".into(),
        description: "edited".into(),
        text: true,
        auto_join: false,
        category: None,
        gate: None,
    };
    saved(&op(&mut ann, step, None).await);
    assert_eq!(live(&state, 601).await.unwrap().1.description, "edited");
    let after = super::super::layouts::restart(&db, Vec::new()).await;
    let (_, i, _, kept) = live(&after, 601).await.unwrap();
    assert!(kept);
    assert_eq!(
        (i.name.as_str(), i.description.as_str()),
        ("general", "edited")
    );
}

#[tokio::test]
async fn a_second_general_is_refused() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let mut voice = a_channel(603, "General");
    voice.text = false;
    let rows = vec![
        a_channel(601, "general"),
        a_channel(602, "GENERAL"),
        voice,
        a_channel(604, "other"),
    ];
    let refused = channels(&mut ann, run, rows).await;
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert_eq!(refused[0].0, 602);
    assert!(refused[0].1.contains("already exists"), "{refused:?}");
    assert_eq!(refused[1].0, 603);
    assert!(refused[1].1.contains("reserved"), "{refused:?}");
    assert!(live(&state, 602).await.is_none() && live(&state, 603).await.is_none());

    // In the app too, by making one or by renaming into it
    let r = op(&mut ann, save_op(None, "General", true, None), None).await;
    assert!(refusal_of(&r).contains("already exists"), "{r:?}");
    let (other, ..) = live(&state, 604).await.unwrap();
    let r = op(&mut ann, save_op(Some(other), "general", true, None), None).await;
    assert!(refusal_of(&r).contains("already exists"), "{r:?}");
    let r = op(&mut ann, save_op(None, "general", false, None), None).await;
    assert!(refusal_of(&r).contains("reserved"), "{r:?}");
    // Only the lobby's name is shared: any other stays one channel's, either way
    let mut room = a_channel(605, "Room");
    room.text = false;
    assert!(channels(&mut ann, run, vec![room]).await.is_empty());
    let r = op(&mut ann, save_op(None, "room", true, None), None).await;
    assert!(refusal_of(&r).contains("already exists"), "{r:?}");
    let refused = channels(&mut ann, run, vec![a_channel(606, "ROOM")]).await;
    assert!(refused[0].1.contains("already exists"), "{refused:?}");
}

/// `validate_entries` turns a voice `General` away before this is asked, so only here
/// can it be seen that a voice channel gets no such pass.
#[tokio::test]
async fn only_a_text_channel_shares_the_lobbys_name() {
    use crate::layout::name_taken;
    let state = admin_state();
    let channels = state.channels.read().await;
    assert!(!name_taken(&channels, "general", true, None));
    assert!(name_taken(&channels, "general", false, None));
    // Nobody else's name is shared, and a channel does not clash with itself
    assert!(!name_taken(&channels, "lounge", true, None));
    assert!(!name_taken(&channels, "general", false, Some(0)));
}

#[tokio::test]
async fn what_the_ledger_holds_is_left_alone() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let rows = vec![a_channel(601, "lounge"), a_channel(602, "other")];
    assert!(channels(&mut ann, run, rows.clone()).await.is_empty());
    let (id, ..) = live(&state, 601).await.unwrap();
    let budget = state.channel_budget.load(Ordering::Relaxed);
    group(&state, "crew", None, &[]).await;
    let gate = ChannelGate {
        groups: strings(&["crew"]),
        speakers: vec![],
    };
    let step = save_op(Some(id), "renamed by hand", true, Some(gate.clone()));
    saved(&op(&mut ann, step, None).await);
    let held = live(&state, 602).await.unwrap();
    settled(&mut ann).await;

    // A delta sends what Discord says, and that changes nothing here
    ann.send(&admin_op(AdminOp::ImportChannels { run, rows }, None))
        .await;
    let all = heard(&mut ann).await;
    assert!(told_of(&all).is_empty());
    assert_eq!(layouts_in(&all), 0, "nothing new, nobody told");
    let (same, i, g, _) = live(&state, 601).await.unwrap();
    assert_eq!(same, id);
    assert_eq!(i.name, "renamed by hand");
    assert_eq!(g, gate);
    assert_eq!(live(&state, 602).await.unwrap().0, held.0);
    assert_eq!(state.channel_budget.load(Ordering::Relaxed), budget);
    let items = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items";
    assert_eq!(count(&state, items).await, 2);
}

/// Removed here, so nobody walks it and the delta goes on: no stop for every later run.
#[tokio::test]
async fn a_channel_deleted_by_hand_is_named_and_stays_gone() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let rows = vec![a_channel(601, "lounge"), a_channel(602, "other")];
    assert!(channels(&mut ann, run, rows.clone()).await.is_empty());
    let (id, ..) = live(&state, 601).await.unwrap();
    saved(&op(&mut ann, AdminOp::ChannelDelete { id }, None).await);
    let refused = channels(&mut ann, run, rows).await;
    assert_eq!(refused, [(601, "Removed here.".to_string())]);
    assert!(live(&state, 601).await.is_none(), "not made again");

    let r = op(
        &mut ann,
        messages_op(run, 601, None, 100, vec![a_row(100, 7, "hi")]),
        None,
    )
    .await;
    let AccountReply::Admin(AdminReply::ImportRefused { reason, channel }) = r else {
        panic!("{r:?}")
    };
    assert_eq!(channel, Some(601), "that channel, not the run: {reason}");
    assert_eq!(rows_here(&state).await, 0);
    // The run goes on
    let rows = vec![a_row(100, 7, "hi")];
    assert_eq!(acked(&mut ann, run, 602, None, 100, rows).await, (1, 0));
    end(&mut ann, run).await;
}

#[tokio::test]
async fn a_list_past_one_frame_is_made_and_a_restart_loads_all() {
    let (state, db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let mut made = Vec::new();
    for first in (1000u64..).step_by(32).take(12) {
        let rows: Vec<ImportChannel> = (first..first + 32)
            .map(|id| {
                let mut c = a_channel(id, &format!("channel {id}"));
                c.description = "d".repeat(250);
                c
            })
            .collect();
        assert!(channels(&mut ann, run, rows).await.is_empty());
        made.extend(first..first + 32);
    }
    // The control: it really would not fit one frame
    let one_frame = encode_server_msg(&ServerMessage::ChannelList {
        channels: state.channel_list().await,
    });
    assert!(one_frame.is_err() || one_frame.unwrap().len() > 60 * 1024);
    let n = made.len() as i64;
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_channels";
    assert_eq!(count(&state, q).await, n);
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items WHERE kind = 2";
    assert_eq!(count(&state, q).await, n);

    let after = super::super::layouts::restart(&db, Vec::new()).await;
    for id in &made {
        assert!(live(&after, *id).await.is_some(), "{id} left out");
    }
}

#[tokio::test]
async fn categories_past_the_cap_are_named_and_not_made() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, ann_info, secret) = admin_account(&state, "ann").await;
    let run = begin(&mut ann, &secret).await;
    let rows = (0..200u64)
        .map(|i| a_category(1000 + i, &format!("{i:0>64}")))
        .collect();
    assert!(categories(&mut ann, run, rows).await.is_empty());
    let again = vec![a_category(1200, "late"), a_category(1000, "again")];
    let refused = categories(&mut ann, run, again).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].0, 1200);
    assert!(refused[0].1.contains("200"), "{refused:?}");
    let held = state.layout.read().await.categories.clone();
    assert_eq!(held.len(), 200);
    assert_eq!(held[0].name, format!("{:0>64}", 0), "made once, as it came");
    let q = "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items WHERE kind = 1";
    assert_eq!(count(&state, q).await, 200);
    let sid = sid_of(&state, ann_info.id);
    assert!(encode_server_msg(&crate::layout::for_session(&state, sid).await).is_ok());
}

#[tokio::test]
async fn a_category_removed_by_hand_stays_removed() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    let bad = vec![
        a_category(502, "a\u{200B}b"),
        a_category(503, "   "),
        a_category(504, &"x".repeat(65)),
        a_category(0, "no id"),
    ];
    let refused = categories(&mut ann, run, bad).await;
    let ids: Vec<u64> = refused.iter().map(|r| r.0).collect();
    assert_eq!(ids, [502, 503, 504, 0], "{refused:?}");
    assert!(state.layout.read().await.categories.is_empty());

    assert!(categories(&mut ann, run, vec![a_category(501, "Talk")])
        .await
        .is_empty());
    let id = state.layout.read().await.categories[0].id;
    let r = op(&mut ann, AdminOp::CategoryDelete { id }, None).await;
    saved(&r);
    assert!(categories(&mut ann, run, vec![a_category(501, "Talk")])
        .await
        .is_empty());
    assert!(state.layout.read().await.categories.is_empty());
    let mut c = a_channel(601, "lounge");
    c.category = Some(501);
    assert!(channels(&mut ann, run, vec![c]).await.is_empty());
    let place = state.layout.read().await.places["c:dc-601"];
    assert_eq!(place.category, None);
    // The next one made may get its id, and is nobody's import
    let r = op(
        &mut ann,
        AdminOp::CategorySave {
            id: None,
            name: "By hand".into(),
        },
        None,
    )
    .await;
    saved(&r);
    assert_eq!(state.layout.read().await.categories[0].id, id, "the same");
    let mut c = a_channel(602, "other");
    c.category = Some(501);
    assert!(channels(&mut ann, run, vec![c]).await.is_empty());
    let place = state.layout.read().await.places["c:dc-602"];
    assert_eq!(place.category, None);
}

#[tokio::test]
async fn an_emote_is_in_the_ledger_once_and_a_delta_knows_it() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = running(&state).await;
    let step = |run, dc_id, name: &str| AdminOp::ImportEmote {
        run,
        dc_id,
        name: name.into(),
    };
    let r = op(&mut ann, step(run, 701, "wave"), None).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::ImportAcked {
                stored: 1,
                skipped: 0
            })
        ),
        "{r:?}"
    );
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(701, 1)]);
    for (id, name) in [
        (0, "wave"),
        (u64::MAX, "wave"),
        (702, "NOPE"),
        (702, "a"),
        (702, ""),
    ] {
        let r = op(&mut ann, step(run, id, name), None).await;
        assert!(frame_refusal(&r).contains("cannot be right"), "{r:?}");
    }
    assert_eq!(cursors_after(&mut ann, 0).await.0, [(701, 1)]);

    // Sent again by a later run: it stays the first run's, for that run's undo
    end(&mut ann, run).await;
    let run2 = begin(&mut ann, &secret).await;
    let r = op(&mut ann, step(run2, 701, "wave"), None).await;
    assert!(
        matches!(
            r,
            AccountReply::Admin(AdminReply::ImportAcked {
                stored: 0,
                skipped: 1
            })
        ),
        "{r:?}"
    );
    let q = format!(
        "SELECT CAST(COUNT(*) AS BIGINT) FROM voipc_import_items \
                 WHERE kind = 3 AND dc_id = 701 AND local = 'wave' AND import_id = {run}"
    );
    assert_eq!(count(&state, &q).await, 1);
}

#[tokio::test]
async fn cursors_say_how_far_and_what_was_never_walked() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, secret, run) = running(&state).await;
    let rows = vec![
        a_channel(601, "one"),
        a_channel(602, "two"),
        a_channel(603, "three"),
    ];
    assert!(channels(&mut ann, run, rows).await.is_empty());
    let never = vec![(601, 0), (602, 0), (603, 0)];
    assert_eq!(cursors_after(&mut ann, 0).await, (never, false));

    let one = vec![a_row(50, 7, "x")];
    assert_eq!(acked(&mut ann, run, 601, None, 50, one).await, (1, 0));
    // Walked and empty is 1, so 0 can only mean it never was
    assert_eq!(acked(&mut ann, run, 602, None, 1, vec![]).await, (0, 0));
    let thread = vec![a_row(90, 7, "x")];
    assert_eq!(
        acked(&mut ann, run, 601, Some(70), 90, thread).await,
        (1, 0)
    );
    let want = vec![(70, 90), (601, 50), (602, 1), (603, 0)];
    assert_eq!(cursors_after(&mut ann, 0).await.0, want);
    assert_eq!(
        cursors_after(&mut ann, 601).await.0,
        [(602, 1), (603, 0)],
        "past that uid"
    );

    // Only up, whatever comes again; the most of the runs not undone
    acked(&mut ann, run, 601, None, 40, vec![]).await;
    assert_eq!(cursors_after(&mut ann, 600).await.0[0], (601, 50));
    end(&mut ann, run).await;
    let run2 = begin(&mut ann, &secret).await;
    acked(&mut ann, run2, 601, None, 60, vec![]).await;
    assert_eq!(cursors_after(&mut ann, 600).await.0[0], (601, 60));
    let undo = format!("UPDATE voipc_imports SET undone_at = 5 WHERE id = {run2}");
    sql(&state, &undo).await;
    assert_eq!(cursors_after(&mut ann, 600).await.0[0], (601, 50));
    sql(&state, "UPDATE voipc_imports SET undone_at = 5").await;
    assert_eq!(cursors_after(&mut ann, 0).await, (vec![], false));
}

#[tokio::test]
async fn cursors_come_in_pages_that_fit_and_need_no_run() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    assert_eq!(cursors_after(&mut ann, 0).await, (vec![], false), "no run");
    let run = begin(&mut ann, &secret).await;
    let top = 1_454_987_148_113_234_751i64;
    let fill = format!(
        "INSERT INTO voipc_import_cursors (uid, import_id, high) \
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2001) \
                 SELECT {top} + i, {run}, {top} + i FROM n"
    );
    sql(&state, &fill).await;
    let (first, more) = cursors_after(&mut ann, 0).await;
    assert_eq!(first.len(), 2000);
    assert!(more);
    assert!(first.windows(2).all(|w| w[0].0 < w[1].0));
    let frame = ServerMessage::Account(AccountReply::Admin(AdminReply::ImportCursors {
        rows: first.clone(),
        more,
    }));
    assert!(encode_server_msg(&frame).is_ok());
    let last = first.last().unwrap().0;
    let (rest, more) = cursors_after(&mut ann, last).await;
    assert_eq!(rest.len(), 1);
    assert!(!more);
    assert_eq!(cursors_after(&mut ann, u64::MAX).await, (vec![], false));
}

#[tokio::test]
async fn a_group_save_that_would_not_fit_is_refused() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, secret) = admin_account(&state, "ann").await;
    let store = relay_of(&state).store();
    let long = "d".repeat(255);
    let frame = |groups: Vec<GroupInfo>| {
        let reply = AccountReply::Admin(AdminReply::Groups { groups });
        encode_server_msg(&ServerMessage::Account(reply)).map_or(usize::MAX, |b| b.len())
    };
    // Up to just under what one frame of the list is allowed
    let mut n = 0;
    loop {
        let held = relay_of(&state).groups_in_order().await.unwrap();
        let held = held
            .into_iter()
            .map(|(r, _)| GroupInfo {
                name: r.name,
                description: r.description,
                badge: r.badge.unwrap_or_default(),
                scopes: r.scopes,
                builtin: r.builtin,
            })
            .collect();
        if frame(held) > 60 * 1024 - 300 {
            break;
        }
        store
            .create_role_with_scopes(&format!("filler{n}"), &long, None, &[])
            .await
            .unwrap();
        n += 1;
    }
    let info = |name: &str, description: &str| GroupInfo {
        name: name.into(),
        description: description.into(),
        badge: String::new(),
        scopes: vec![],
        builtin: false,
    };
    let step = |create, group| AdminOp::GroupSave { create, group };
    let r = op(&mut ann, step(true, info("toolong", &long)), None).await;
    assert!(refusal_of(&r).contains("One group list"), "{r:?}");
    assert!(store.role_by_name("toolong").await.unwrap().is_none());
    // The control: one that fits passes, and the panel still gets its list
    let r = op(
        &mut ann,
        step(true, info("short", "s")),
        Some(code(&secret)),
    )
    .await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    // An edit can pass it just the same, and one that fits does not
    let r = op(&mut ann, step(false, info("short", &long)), None).await;
    assert!(refusal_of(&r).contains("One group list"), "{r:?}");
    let r = op(&mut ann, step(false, info("short", "still short")), None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::Groups { .. })),
        "{r:?}"
    );
    let edited = store.role_by_name("short").await.unwrap().unwrap();
    assert_eq!(edited.description, "still short");
}

#[tokio::test]
async fn too_many_rows_refuse_the_frame_whole() {
    let (state, _db, _) = relay(RegistrationMode::Open).await;
    let (mut ann, _, run) = running(&state).await;
    assert!(channels(&mut ann, run, vec![a_channel(601, "lounge")])
        .await
        .is_empty());
    let cats: Vec<ImportCategory> = (0..201).map(|i| a_category(1 + i, "c")).collect();
    let chans: Vec<ImportChannel> = (0..33)
        .map(|i| a_channel(1000 + i, &format!("c{i}")))
        .collect();
    let threads: Vec<ImportThread> = (0..201)
        .map(|i| ImportThread {
            id: 2000 + i,
            parent: 601,
            owner: None,
            name: "t".into(),
            replies: 0,
        })
        .collect();
    let msgs: Vec<ImportMessage> = (0..101).map(|i| a_row(3000 + i, 7, "m")).collect();
    for step in [
        AdminOp::ImportCategories { run, rows: cats },
        AdminOp::ImportChannels { run, rows: chans },
        AdminOp::ImportThreads { run, rows: threads },
        messages_op(run, 601, None, 3100, msgs),
    ] {
        let r = op(&mut ann, step, None).await;
        let why = frame_refusal(&r);
        assert!(
            why.contains("Too many") || why.contains("cannot be right"),
            "{why}"
        );
    }
    assert!(state.layout.read().await.categories.is_empty());
    assert!(live(&state, 1000).await.is_none());
    assert_eq!(rows_here(&state).await, 0);
}
