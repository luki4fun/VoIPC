use super::*;
use voipc_protocol::types::{ChannelCategory, ChannelGate, ChannelPlace};

fn sid_of(state: &ServerState, account: [u8; 16]) -> SessionId {
    *state.account_sessions.get(&account).unwrap()
}

async fn layout_of(
    state: &ServerState,
    sid: SessionId,
) -> (Vec<ChannelCategory>, Vec<ChannelPlace>) {
    let ServerMessage::ChannelLayout {
        categories,
        channels,
    } = crate::layout::for_session(state, sid).await
    else {
        unreachable!()
    };
    (categories, channels)
}

/// A kept channel gated to `board`, in a category of its own, and that category.
async fn hidden_channel(state: &Arc<ServerState>, sid: SessionId) -> (ChannelId, u32) {
    grant(state, sid, &["*"]);
    let id =
        crate::layout::channel_save(state, sid, None, "board-room", "", true, false, None, None)
            .await
            .unwrap();
    let category = crate::layout::category_save(state, sid, None, "Board talks")
        .await
        .unwrap();
    crate::layout::layout_set(state, sid, &[], &[(id, Some(category))])
        .await
        .unwrap();
    group(state, "board", None, &[]).await;
    state.channels.write().await.get_mut(&id).unwrap().gate = ChannelGate {
        groups: vec!["board".into()],
        speakers: vec![],
    };
    grant(state, sid, &["voipc:channels"]);
    (id, category)
}

#[tokio::test]
async fn one_layout_message_cannot_repeat_itself_into_the_list() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let a = crate::layout::category_save(&state, sid, None, "A")
        .await
        .unwrap();
    let b = crate::layout::category_save(&state, sid, None, "B")
        .await
        .unwrap();
    let id = crate::layout::channel_save(&state, sid, None, "news", "", true, false, None, None)
        .await
        .unwrap();
    crate::layout::layout_set(&state, sid, &[b, b, a, b], &[(id, Some(b)), (id, Some(a))])
        .await
        .unwrap();
    let (categories, channels) = layout_of(&state, sid).await;
    assert_eq!(categories.iter().map(|c| c.id).collect::<Vec<_>>(), [b, a]);
    let news: Vec<_> = channels.iter().filter(|p| p.channel_id == id).collect();
    assert_eq!(news.len(), 1);
    assert_eq!(news[0].category, Some(b), "the first naming counts");
    // And kept so: the next start reads that order (one write of what moved, W2-14)
    let kept = state
        .accounts
        .as_ref()
        .unwrap()
        .layout_rows()
        .await
        .unwrap();
    assert_eq!(
        kept.categories.iter().map(|c| c.id).collect::<Vec<_>>(),
        [b, a]
    );
}

#[tokio::test]
async fn categories_stop_where_one_message_still_holds_them() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let name = |i: usize| format!("{i:0>64}");
    for i in 0..200 {
        crate::layout::category_save(&state, sid, None, &name(i))
            .await
            .unwrap();
    }
    let e = crate::layout::category_save(&state, sid, None, "one more")
        .await
        .unwrap_err();
    assert!(e.contains("200"), "{e}");
    let msg = crate::layout::for_session(&state, sid).await;
    assert!(
        encode_server_msg(&msg).is_ok(),
        "or nobody could see them to delete one"
    );
}

/// W3-20: a category of `hidden` channels counted as seen by the gate alone, so every
/// member's sidebar drew its name over nothing.
#[tokio::test]
async fn a_category_of_hidden_channels_shows_only_where_one_is_listed() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let cat = crate::layout::category_save(&state, sid, None, "Staff")
        .await
        .unwrap();
    let id =
        crate::layout::channel_save(&state, sid, None, "back", "", true, false, Some(cat), None)
            .await
            .unwrap();
    let (_bea, bi) = register(&state, "bea").await;
    let bea = sid_of(&state, bi.id);
    let shows = |sid: SessionId| {
        let state = state.clone();
        async move {
            let (categories, _) = layout_of(&state, sid).await;
            categories.iter().any(|c| c.id == cat)
        }
    };
    assert!(shows(bea).await, "the control: listed, so shown");
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .hidden = true;
    assert!(!shows(bea).await, "nothing under it for her");
    assert!(shows(sid).await, "who manages channels sees it");
    state.sessions.get_mut(&bea).unwrap().channel_id = id;
    assert!(shows(bea).await, "and whoever stands in it");
}

/// 2026-12-01 (ivy): whoever hid their own channel lost it, and so did a member of a
/// hidden text channel, who is in it without standing in it. The app's sidebar
/// (roster-rules.ts `listsChannel`) lists it for both; so does this.
#[tokio::test]
async fn a_category_of_hidden_channels_shows_for_its_creator_and_who_joined_it() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let cat = crate::layout::category_save(&state, sid, None, "Side")
        .await
        .unwrap();
    let id =
        crate::layout::channel_save(&state, sid, None, "nook", "", true, false, Some(cat), None)
            .await
            .unwrap();
    let (_bea, bi) = register(&state, "bea").await;
    let bea = sid_of(&state, bi.id);
    let her = state.sessions.get(&bea).unwrap().user_id;
    let shows = || {
        let state = state.clone();
        async move {
            let (categories, _) = layout_of(&state, bea).await;
            categories.iter().any(|c| c.id == cat)
        }
    };
    let set = |creator: Option<UserId>, member: bool| {
        let state = state.clone();
        async move {
            let mut channels = state.channels.write().await;
            let nook = channels.get_mut(&id).unwrap();
            nook.info.hidden = true;
            nook.info.created_by = creator;
            if member {
                nook.members.insert(her);
            } else {
                nook.members.remove(&her);
            }
        }
    };
    set(None, false).await;
    assert!(!shows().await, "the control: hidden, and nothing of hers");
    set(Some(her), false).await;
    assert!(shows().await, "its creator, who could hide it");
    set(None, true).await;
    assert!(shows().await, "and who joined it, a text channel");
}

#[tokio::test]
async fn a_category_of_hidden_channels_does_not_exist_for_a_manager_outside_the_gate() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    let (_, hidden) = hidden_channel(&state, sid).await;
    let open = crate::layout::category_save(&state, sid, None, "Open")
        .await
        .unwrap();
    let empty = crate::layout::category_save(&state, sid, None, "Empty")
        .await
        .unwrap();

    let (categories, _) = layout_of(&state, sid).await;
    let ids: Vec<u32> = categories.iter().map(|c| c.id).collect();
    assert!(
        !ids.contains(&hidden),
        "its name says what the gate hides: {ids:?}"
    );
    assert!(
        ids.contains(&open) && ids.contains(&empty),
        "the really empty ones show: {ids:?}"
    );

    let no_such = "There is no such category.";
    assert_eq!(
        crate::layout::category_save(&state, sid, Some(hidden), "Mine")
            .await
            .unwrap_err(),
        no_such
    );
    assert_eq!(
        crate::layout::category_delete(&state, sid, hidden)
            .await
            .unwrap_err(),
        no_such
    );
    // Its slot stays its own, whatever they do to the others
    let before = state
        .layout
        .read()
        .await
        .categories
        .iter()
        .position(|c| c.id == hidden);
    crate::layout::layout_set(&state, sid, &[empty, open], &[])
        .await
        .unwrap();
    let after = state.layout.read().await.categories.clone();
    assert_eq!(after.iter().position(|c| c.id == hidden), before);
    let others: Vec<u32> = after
        .iter()
        .map(|c| c.id)
        .filter(|id| *id != hidden)
        .collect();
    assert_eq!(others, [empty, open]);
}

#[tokio::test]
async fn deleting_a_category_does_not_move_a_channel_the_editor_cannot_see() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    let (hidden_id, category) = hidden_channel(&state, sid).await;
    // Someone who sees everything put a channel the editor sees in there too
    grant(&state, sid, &["*"]);
    let seen =
        crate::layout::channel_save(&state, sid, None, "open-one", "", true, false, None, None)
            .await
            .unwrap();
    crate::layout::layout_set(&state, sid, &[], &[(seen, Some(category))])
        .await
        .unwrap();
    grant(&state, sid, &["voipc:channels"]);
    assert!(crate::layout::category_delete(&state, sid, category)
        .await
        .is_err());
    let conv = state.channels.read().await[&hidden_id].gate_key.clone();
    assert_eq!(
        state.layout.read().await.places[&conv].category,
        Some(category),
        "still in it"
    );
}

#[tokio::test]
async fn a_hidden_categorys_name_cannot_be_read_by_moving_something_into_it() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    let (_, hidden) = hidden_channel(&state, sid).await;
    let mine = crate::layout::channel_save(&state, sid, None, "mine", "", true, false, None, None)
        .await
        .unwrap();
    let no_such = "There is no such category.";
    assert_eq!(
        crate::layout::layout_set(&state, sid, &[], &[(mine, Some(hidden))])
            .await
            .unwrap_err(),
        no_such
    );
    assert_eq!(
        crate::layout::channel_save(
            &state,
            sid,
            Some(mine),
            "mine",
            "",
            true,
            false,
            Some(hidden),
            None
        )
        .await
        .unwrap_err(),
        no_such
    );
    assert_eq!(
        crate::layout::layout_set(&state, sid, &[], &[(mine, Some(9999))])
            .await
            .unwrap_err(),
        no_such,
        "the same as for one that does not exist"
    );
    assert_eq!(
        crate::layout::category_delete(&state, sid, 9999)
            .await
            .unwrap_err(),
        no_such
    );
}

/// W2-28: the three writes of a category's delete went one by one, so one that failed
/// or a crash between left part of it.
#[tokio::test]
async fn a_category_delete_that_fails_halfway_changes_nothing() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let cat = crate::layout::category_save(&state, sid, None, "Info")
        .await
        .unwrap();
    let id =
        crate::layout::channel_save(&state, sid, None, "news", "", true, false, Some(cat), None)
            .await
            .unwrap();
    let conv = state.channels.read().await[&id].gate_key.clone();
    let relay = state.accounts.as_ref().unwrap();
    let category_of = || async {
        relay
            .layout_rows()
            .await
            .unwrap()
            .rows
            .into_iter()
            .find(|r| r.conv == conv)
            .unwrap()
            .category
    };
    assert_eq!(category_of().await, Some(cat));
    crate::accounts::raw(
        relay,
        "CREATE TRIGGER held BEFORE DELETE ON voipc_categories BEGIN SELECT RAISE(ABORT, 'held'); END",
    )
    .await
    .unwrap();
    assert!(relay.category_delete(cat, &[]).await.is_err());
    assert_eq!(category_of().await, Some(cat), "the channel stays in it");
    crate::accounts::raw(relay, "DROP TRIGGER held")
        .await
        .unwrap();
    relay.category_delete(cat, &[]).await.unwrap();
    assert_eq!(category_of().await, None, "the control");
}

#[tokio::test]
async fn a_category_whose_channel_went_from_the_file_can_still_be_deleted() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let id = crate::layout::category_save(&state, sid, None, "Info")
        .await
        .unwrap();
    // A row left behind: a file channel renamed, removed, or a kept one left out
    state.layout.write().await.places.insert(
        "c:gone".into(),
        crate::layout::Place {
            position: 1,
            category: Some(id),
        },
    );
    let (categories, _) = layout_of(&state, sid).await;
    assert!(
        categories.iter().any(|c| c.id == id),
        "or nobody could ever see it, to delete it"
    );
    crate::layout::category_delete(&state, sid, id)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_channel_being_deleted_cannot_be_written_back_or_entered() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let id = crate::layout::channel_save(&state, sid, None, "going", "", true, false, None, None)
        .await
        .unwrap();
    let conv = state.channels.read().await[&id].gate_key.clone();
    crate::layout::channel_delete(&state, sid, id)
        .await
        .unwrap();
    assert!(!state.channels.read().await.contains_key(&id));
    let rows = state
        .accounts
        .as_ref()
        .unwrap()
        .layout_rows()
        .await
        .unwrap();
    assert!(!rows.rows.iter().any(|r| r.conv == conv));
}

/// W2-21: the deleting admin's connection ends while its members are put out, and its
/// handler is aborted. Stopped with `kept` off, the panel called it the file's and nobody
/// could delete it until a restart. The test stops it at the layout, its last step.
#[tokio::test]
async fn a_channel_delete_cut_short_still_ends() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let id = crate::layout::channel_save(&state, sid, None, "going", "", true, false, None, None)
        .await
        .unwrap();
    let conv = state.channels.read().await[&id].gate_key.clone();
    assert!(state.layout.read().await.places.contains_key(&conv));
    let held = state.layout.write().await;
    let handler = tokio::spawn({
        let state = state.clone();
        async move { crate::layout::channel_delete(&state, sid, id).await }
    });
    tokio::time::timeout(HANG, async {
        while state.channels.read().await.contains_key(&id) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!handler.is_finished(), "it waits on the layout");
    // As `web.rs` aborts it, 10 s after its connection ended
    handler.abort();
    drop(held);
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.layout.read().await.places.contains_key(&conv) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the delete ends all the same");
}

#[tokio::test]
async fn a_channels_id_says_nothing_about_a_gate_or_whether_it_exists() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    let (id, _) = hidden_channel(&state, sid).await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .anonymous = true;
    let answers = async |c: &mut Client, m: ClientMessage| {
        c.send(&m).await;
        let ServerMessage::ChannelError { reason } = c
            .expect("refused", |m| {
                matches!(m, ServerMessage::ChannelError { .. })
            })
            .await
        else {
            unreachable!()
        };
        reason
    };
    for channel_id in [id, 99_999] {
        let reason = answers(
            &mut kim,
            ClientMessage::SetChannelOptions {
                channel_id,
                options: ChannelOptions {
                    anonymous: Some(false),
                    ..Default::default()
                },
            },
        )
        .await;
        assert_eq!(reason, "channel does not exist", "{channel_id}");
    }
}

#[tokio::test]
async fn a_gate_holds_for_a_channels_password_and_options_too() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    let (id, _) = hidden_channel(&state, sid).await;
    kim.send(&ClientMessage::SetChannelPassword {
        channel_id: id,
        password: Some("mine".into()),
    })
    .await;
    let ServerMessage::ChannelError { reason } = kim
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(
        reason, "channel does not exist",
        "the same as for no channel at all"
    );
    assert!(!state.channels.read().await[&id].info.has_password);
    // W3-7: the proximity half had no test, and dropping its check left all green
    kim.send(&ClientMessage::SetChannelProximity {
        channel_id: id,
        proximity: ProximityMode::TwoD,
    })
    .await;
    let ServerMessage::ChannelError { reason } = kim
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert_eq!(reason, "channel does not exist");
    assert_eq!(
        state.channels.read().await[&id].info.proximity,
        ProximityMode::Off
    );
}

#[tokio::test]
async fn a_kept_post_outside_a_gate_answers_as_for_no_channel() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let (id, _) = hidden_channel(&state, sid_of(&state, ki.id)).await;
    state.channels.write().await.get_mut(&id).unwrap().info.log = "c:secret".into();
    let (mut out, oi) = register(&state, "out").await;
    for conv in ["c:secret", "c:missing"] {
        let r = append_raw(&mut out, conv, 8).await;
        assert!(
            matches!(&r, AccountReply::Error { reason, .. }
                if reason == "That channel keeps no messages."),
            "{conv}: {r:?}"
        );
    }
    // The control: inside the gate the channel is there, and they are not in it
    give(&state, oi.id, "board", true).await;
    settled(&mut out).await;
    let r = append_raw(&mut out, "c:secret", 8).await;
    assert!(
        matches!(&r, AccountReply::Error { reason, .. }
            if reason == "you are not in that channel"),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_refused_edit_changes_nothing() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let id = crate::layout::channel_save(&state, sid, None, "old", "", true, false, None, None)
        .await
        .unwrap();
    let bad = ChannelGate {
        groups: vec!["no-such-group".into()],
        speakers: vec![],
    };
    crate::layout::channel_save(
        &state,
        sid,
        Some(id),
        "new",
        "",
        true,
        false,
        None,
        Some(bad),
    )
    .await
    .unwrap_err();
    assert_eq!(state.channels.read().await[&id].info.name, "old");
}

#[tokio::test]
async fn a_channel_made_here_counts_towards_the_join_burst_of_who_comes_next() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let budget = || {
        state
            .channel_budget
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = budget();
    let id = crate::layout::channel_save(&state, sid, None, "news", "", true, false, None, None)
        .await
        .unwrap();
    assert_eq!(budget(), before + 1);
    crate::layout::channel_delete(&state, sid, id)
        .await
        .unwrap();
    assert_eq!(budget(), before);
}

#[tokio::test]
async fn who_comes_to_manage_channels_is_told_the_empty_categories() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "editors", None, &["voipc:channels"]).await;
    let (_ann, ai) = register(&state, "ann").await;
    let (mut kim, ki) = register(&state, "kim").await;
    totp_on(&mut kim).await;
    grant(&state, sid_of(&state, ai.id), &["voipc:channels"]);
    crate::layout::category_save(&state, sid_of(&state, ai.id), None, "Empty")
        .await
        .unwrap();
    give(&state, ki.id, "editors", true).await;
    loop {
        let ServerMessage::ChannelLayout { categories, .. } = kim
            .expect("the layout", |m| {
                matches!(m, ServerMessage::ChannelLayout { .. })
            })
            .await
        else {
            unreachable!()
        };
        if categories.iter().any(|c| c.name == "Empty") {
            break;
        }
    }
}
