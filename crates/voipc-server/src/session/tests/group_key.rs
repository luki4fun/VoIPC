use super::*;
use crate::gk_e2e_r2::{gk_state, lounge_group, Conn, World, LOUNGE};
use voipc_protocol::gk::{refused_what, refused_why, wait, GkMember, GkWriter, NamesRef};
use voipc_relay_rate::RateLimiter;

fn ik() -> voipc_crypto::IdentityKeyPair {
    voipc_crypto::generate_identity_key_pair()
}

/// `EpochRefused`'s `(what, why)`, each one `frames` holds.
fn refusals(frames: &[ServerMessage]) -> Vec<(u8, u8)> {
    frames
        .iter()
        .filter_map(|f| match f {
            ServerMessage::EpochRefused { what, why, .. } => Some((*what, *why)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn with_the_key_on_group_keys_comes_right_after_authenticated_and_says_on() {
    let state = gk_state();
    // `Conn::open` takes `Authenticated`, then `GroupKeys` as the very next frame
    let c = Conn::open(&state, "ann", &ik()).await;
    assert!(c.on);
    assert_eq!(c.run, state.gk.run);
}

#[tokio::test]
async fn a_followers_fetch_is_answered_and_once_it_left_or_never_followed_it_is_not() {
    let state = gk_state();
    let mut ann = Conn::open(&state, "ann", &ik()).await;
    let mut bob = Conn::open(&state, "bob", &ik()).await;
    let group = lounge_group(&state, &ann.run).await;
    let fetch = ClientMessage::EpochFetch {
        group: group.clone(),
        have: None,
        at: vec![],
        seat: None,
    };
    ann.follow().await;
    ann.send(&fetch).await;
    // Following made it a member: its fetch is answered (with no seat pair, it waits)
    ann.expect(|m| {
        matches!(m, ServerMessage::EpochWait { group: g, why, .. }
            if *g == group && *why == wait::NO_SEAT_KEYS)
    })
    .await;
    let not_member = |m: &ServerMessage| {
        matches!(m, ServerMessage::EpochRefused { what, why, .. }
            if *what == refused_what::FETCH && *why == refused_why::NOT_MEMBER)
    };
    bob.send(&fetch).await;
    bob.expect(not_member).await;
    ann.send(&ClientMessage::LeaveChannel { channel_id: LOUNGE })
        .await;
    ann.send(&fetch).await;
    ann.expect(not_member).await;
}

#[tokio::test]
async fn an_epoch_post_goes_to_the_channels_other_followers_under_its_channel_id() {
    let mut w = World::new(gk_state()).await;
    w.member("ann").await;
    assert!(
        w.until(20_000, |w| w.holder.head().is_some()).await,
        "the keyholder's Genesis was taken"
    );
    let (gen, epoch) = w.holder.head().unwrap();
    let state = w.state.clone();
    let mut writer = Conn::open(&state, "wes", &ik()).await;
    let mut reader = Conn::open(&state, "rae", &ik()).await;
    writer.follow().await;
    reader.follow().await;
    let group = lounge_group(&state, &writer.run).await;
    let post = |group: &str, epoch: u32| ClientMessage::EpochPost {
        channel_id: LOUNGE,
        group: group.to_string(),
        gen,
        epoch,
        blob: None,
        ciphertext: b"sealed".to_vec(),
    };
    writer.send(&post(&group, epoch)).await;
    let got = reader
        .expect(|m| matches!(m, ServerMessage::EpochPostIn { .. }))
        .await;
    let ServerMessage::EpochPostIn {
        channel_id,
        group: g,
        user_id,
        writer: m,
        ciphertext,
        account,
        ..
    } = got
    else {
        unreachable!()
    };
    assert_eq!(channel_id, LOUNGE);
    assert_eq!(g, group);
    assert_eq!(user_id, writer.sid);
    assert_eq!(
        m,
        GkMember::Conn(writer.sid),
        "a guest writes as its connection"
    );
    assert_eq!(account, None);
    assert_eq!(ciphertext, b"sealed");
    // Under an epoch the head is past, or another group's id: refused to the writer, the
    // second (no blob, the relay's own rule) as the old path refuses
    writer.send(&post(&group, epoch + 5)).await;
    writer.send(&post("r:00:9", epoch)).await;
    let frames = writer.settled().await;
    assert!(
        !frames
            .iter()
            .any(|f| matches!(f, ServerMessage::EpochPostIn { .. })),
        "no echo to the writer"
    );
    assert_eq!(
        refusals(&frames),
        vec![(refused_what::POST, refused_why::OLD_EPOCH)]
    );
    assert!(frames
        .iter()
        .any(|f| matches!(f, ServerMessage::ChannelError { .. })));
    let later = reader.settled().await;
    assert!(
        !later
            .iter()
            .any(|f| matches!(f, ServerMessage::EpochPostIn { .. })),
        "a refused post reaches nobody"
    );
}

/// J9: the writer is told each post the relay took (`EpochPostTaken`, named by its
/// ciphertext's digest), the moment it went to the readers, and never one refused: under
/// too old an epoch (`OLD_EPOCH`), by the channel's rules with a blob (`EpochRefused`) and
/// without (`ChannelError`, which names no group: the app's copy waited a settle and was
/// filed for a post that went to nobody).
#[tokio::test]
async fn the_writer_is_told_each_post_taken_and_never_one_refused() {
    let mut w = World::new(gk_state()).await;
    w.member("ann").await;
    assert!(
        w.until(20_000, |w| w.holder.head().is_some()).await,
        "the keyholder's Genesis was taken"
    );
    let (gen, epoch) = w.holder.head().unwrap();
    let state = w.state.clone();
    let mut writer = Conn::open(&state, "wes", &ik()).await;
    let mut reader = Conn::open(&state, "rae", &ik()).await;
    writer.follow().await;
    reader.follow().await;
    writer.settled().await;
    let group = lounge_group(&state, &writer.run).await;
    let post = |epoch: u32, blob: Option<Vec<u8>>, ct: &[u8]| ClientMessage::EpochPost {
        channel_id: LOUNGE,
        group: group.clone(),
        gen,
        epoch,
        blob,
        ciphertext: ct.to_vec(),
    };
    let taken = |frames: &[ServerMessage]| -> Vec<(String, [u8; 16])> {
        frames
            .iter()
            .filter_map(|f| match f {
                ServerMessage::EpochPostTaken { group, post } => Some((group.clone(), *post)),
                _ => None,
            })
            .collect()
    };
    writer.send(&post(epoch, None, b"one")).await;
    writer.send(&post(epoch, None, b"two")).await;
    reader
        .expect(
            |m| matches!(m, ServerMessage::EpochPostIn { ciphertext, .. } if ciphertext == b"two"),
        )
        .await;
    let frames = writer.settled().await;
    assert_eq!(
        taken(&frames),
        vec![
            (
                group.clone(),
                voipc_crypto::group_key::wire::post_digest(b"one")
            ),
            (
                group.clone(),
                voipc_crypto::group_key::wire::post_digest(b"two")
            )
        ],
        "each post taken, in order: {frames:?}"
    );
    // Refused: under an epoch the head is past, and by the channel's rules
    writer.send(&post(epoch + 5, None, b"old")).await;
    let frames = writer.settled().await;
    assert_eq!(
        refusals(&frames),
        vec![(refused_what::POST, refused_why::OLD_EPOCH)]
    );
    assert_eq!(taken(&frames), vec![], "an old epoch's post");
    state
        .sessions
        .get_mut(&writer.sid)
        .unwrap()
        .listen_only
        .insert(LOUNGE);
    writer.send(&post(epoch, None, b"ruled")).await;
    let frames = writer.settled().await;
    assert!(frames
        .iter()
        .any(|f| matches!(f, ServerMessage::ChannelError { .. })));
    assert_eq!(taken(&frames), vec![], "a blobless post the rules refused");
    // One with a blob goes behind the group's task, so a ping may come back first
    writer
        .send(&post(epoch, Some(vec![1; 64]), b"ruled blob"))
        .await;
    let mut frames = vec![];
    while refusals(&frames).is_empty() {
        frames.push(writer.next().await);
    }
    frames.extend(writer.settled().await);
    assert_eq!(
        refusals(&frames),
        vec![(refused_what::POST, refused_why::NOT_MEMBER)]
    );
    assert_eq!(
        taken(&frames),
        vec![],
        "a post with a blob the rules refused"
    );
    let later = reader.settled().await;
    assert!(
        !later
            .iter()
            .any(|f| matches!(f, ServerMessage::EpochPostIn { .. })),
        "the refused posts reached nobody"
    );
    assert_eq!(taken(&later), vec![], "a reader is told nothing taken");
}

#[tokio::test]
async fn fetches_blob_asks_and_name_lists_over_their_budget_are_refused_rate() {
    let state = gk_state();
    let mut ann = Conn::open(&state, "ann", &ik()).await;
    ann.follow().await;
    let group = lounge_group(&state, &ann.run).await;
    {
        let mut s = state.sessions.get_mut(&ann.sid).unwrap();
        s.gk_fetch_rate = RateLimiter::new(0.0, 0.0);
        s.gk_blob_rate = RateLimiter::new(0.0, 0.0);
        s.gk_names_rate = RateLimiter::new(0.0, 0.0);
    }
    let at = NamesRef {
        gen: [1; 16],
        epoch: 1,
        join: 0,
    };
    for msg in [
        ClientMessage::EpochFetch {
            group: group.clone(),
            have: None,
            at: vec![],
            seat: None,
        },
        ClientMessage::EpochBlobWanted {
            group: group.clone(),
            gen: [1; 16],
            epoch: 1,
            writer: GkWriter {
                m: GkMember::Conn(9),
                u: 9,
            },
        },
        ClientMessage::EpochNames {
            group: group.clone(),
            from: at,
            to: at,
        },
    ] {
        ann.send(&msg).await;
    }
    let frames = ann.settled().await;
    assert_eq!(
        refusals(&frames),
        vec![
            (refused_what::FETCH, refused_why::RATE),
            (refused_what::BLOB, refused_why::RATE),
            (refused_what::NAMES, refused_why::RATE)
        ]
    );
    assert!(
        !frames
            .iter()
            .any(|f| matches!(f, ServerMessage::EpochWait { .. })),
        "nothing reached the group"
    );
}

#[tokio::test]
async fn volunteer_offers_go_once_a_minute_after_four_then_are_held_and_an_off_only_after_an_offer()
{
    let state = gk_state();
    let (uid, _) = crate::state::test_support::add_user(&state, "ann");
    let mut s = state.sessions.get_mut(&uid).unwrap();
    let vol = |on| ClientMessage::KeyholdVolunteer {
        on,
        platform: voipc_protocol::gk::platform::BROWSER,
        pair: None,
    };
    assert_eq!(gk_budget(&mut s, &vol(false)), Err(None), "nothing offered");
    for _ in 0..4 {
        assert_eq!(gk_budget(&mut s, &vol(true)), Ok(()));
    }
    assert_eq!(
        gk_budget(&mut s, &vol(true)),
        Err(None),
        "held, not refused"
    );
    assert!(matches!(
        s.gk_volunteer_held,
        Some(ClientMessage::KeyholdVolunteer { on: true, .. })
    ));
    assert_eq!(gk_budget(&mut s, &vol(false)), Ok(()), "taken back");
    assert!(s.gk_volunteer_held.is_none(), "the held offer with it");
    assert_eq!(gk_budget(&mut s, &vol(false)), Err(None));
}

#[tokio::test]
async fn a_floor_ahead_notice_goes_once_a_minute_a_group() {
    let state = gk_state();
    let (uid, _) = crate::state::test_support::add_user(&state, "ann");
    let mut s = state.sessions.get_mut(&uid).unwrap();
    let ahead = |group: &str| ClientMessage::EpochFloorAhead {
        group: group.to_string(),
        header: voipc_protocol::gk::HeaderIn {
            body: vec![],
            sig: vec![],
        },
    };
    assert_eq!(gk_budget(&mut s, &ahead("g")), Ok(()));
    assert_eq!(
        gk_budget(&mut s, &ahead("g")),
        Err(None),
        "within the minute"
    );
    for i in 1..FLOOR_AHEAD_GROUPS {
        assert_eq!(gk_budget(&mut s, &ahead(&format!("g{i}"))), Ok(()));
    }
    assert_eq!(
        gk_budget(&mut s, &ahead("one more")),
        Err(None),
        "groups at once"
    );
    for at in s.gk_ahead.values_mut() {
        *at = at.checked_sub(FLOOR_AHEAD_GAP).unwrap();
    }
    assert_eq!(gk_budget(&mut s, &ahead("g")), Ok(()), "a minute on");
}

#[tokio::test]
async fn a_post_waiting_on_its_group_holds_no_other_frame_up_and_the_next_goes_after_it() {
    let mut w = World::new(gk_state()).await;
    w.member("ann").await;
    assert!(
        w.until(20_000, |w| w.holder.head().is_some()).await,
        "the keyholder's Genesis was taken"
    );
    let (gen, epoch) = w.holder.head().unwrap();
    let state = w.state.clone();
    let mut writer = Conn::open(&state, "wes", &ik()).await;
    let mut reader = Conn::open(&state, "rae", &ik()).await;
    writer.follow().await;
    reader.follow().await;
    let group = lounge_group(&state, &writer.run).await;
    // As if the writer's last post still waited on the group's task to store its blob
    let (stored, waiting) = tokio::sync::oneshot::channel();
    state.sessions.get_mut(&writer.sid).unwrap().gk_post_tail = Some(waiting);
    writer
        .send(&ClientMessage::EpochPost {
            channel_id: LOUNGE,
            group,
            gen,
            epoch,
            blob: None,
            ciphertext: b"after".to_vec(),
        })
        .await;
    // Its ping is answered meanwhile; the post waits behind the last
    assert!(refusals(&writer.settled().await).is_empty());
    let posted = |f: &ServerMessage| matches!(f, ServerMessage::EpochPostIn { .. });
    assert!(!reader.settled().await.iter().any(posted));
    stored.send(()).unwrap();
    reader.expect(posted).await;
}

#[tokio::test]
async fn with_the_key_on_a_text_channels_old_key_path_is_refused_once_and_a_rooms_is_not() {
    let state = gk_state();
    let mut ann = Conn::open(&state, "ann", &ik()).await;
    let mut bob = Conn::open(&state, "bob", &ik()).await;
    ann.follow().await;
    bob.follow().await;
    for msg in [
        ClientMessage::KeyCheck {
            channel_id: LOUNGE,
            restart: true,
        },
        ClientMessage::OpenSessions {
            channel_id: LOUNGE,
            targets: vec![bob.sid],
        },
        ClientMessage::DistributeSenderKeys {
            channel_id: LOUNGE,
            keys: vec![],
        },
        ClientMessage::SendEncryptedChannelMessage {
            channel_id: LOUNGE,
            ciphertext: b"old".to_vec(),
        },
        // General is a voice room: its path is not the text channels' (V2 builds its own)
        ClientMessage::KeyCheck {
            channel_id: 0,
            restart: true,
        },
    ] {
        ann.send(&msg).await;
    }
    let frames = ann.settled().await;
    assert_eq!(
        refusals(&frames),
        vec![(refused_what::LEGACY, refused_why::LEGACY_PATH)],
        "told once a connection"
    );
    let owed: Vec<ChannelId> = frames
        .iter()
        .filter_map(|f| match f {
            ServerMessage::KeysOwed { channel_id, .. } => Some(*channel_id),
            _ => None,
        })
        .collect();
    assert_eq!(owed, vec![0], "only the room's key check was answered");
    assert!(
        !bob.settled().await.iter().any(|f| matches!(
            f,
            ServerMessage::TextPost { .. } | ServerMessage::EncryptedChannelChatMessage { .. }
        )),
        "the old post reached nobody"
    );
}

#[tokio::test]
async fn with_the_key_off_the_old_paths_work_and_the_keys_messages_go_nowhere() {
    let state = Arc::new(ServerState::new(
        &legacy_config(),
        ServerSettings::default(),
        vec![crate::channels::ChannelEntry {
            name: "lounge".into(),
            text: true,
            ..Default::default()
        }],
        "test-admin-token".into(),
    ));
    let mut ann = Conn::open(&state, "ann", &ik()).await;
    assert!(!ann.on);
    ann.follow().await;
    let group = lounge_group(&state, &ann.run).await;
    for msg in [
        ClientMessage::KeyCheck {
            channel_id: LOUNGE,
            restart: true,
        },
        ClientMessage::KeyholdVolunteer {
            on: true,
            platform: voipc_protocol::gk::platform::DESKTOP,
            pair: None,
        },
        ClientMessage::EpochNames {
            group: group.clone(),
            from: NamesRef {
                gen: [1; 16],
                epoch: 1,
                join: 0,
            },
            to: NamesRef {
                gen: [1; 16],
                epoch: 1,
                join: 0,
            },
        },
        ClientMessage::EpochFetch {
            group: group.clone(),
            have: None,
            at: vec![],
            seat: None,
        },
        ClientMessage::EpochPost {
            channel_id: LOUNGE,
            group: group.clone(),
            gen: [1; 16],
            epoch: 1,
            blob: None,
            ciphertext: b"x".to_vec(),
        },
    ] {
        ann.send(&msg).await;
    }
    let frames = ann.settled().await;
    assert!(
        frames.iter().any(|f| matches!(
            f,
            ServerMessage::KeysOwed {
                channel_id: LOUNGE,
                refused: false,
                ..
            }
        )),
        "the old key path answers as before"
    );
    // The volunteer and the names ask are dropped; a fetch (kept reads stay, 2i) and a
    // post are told the key is off
    assert_eq!(
        refusals(&frames),
        vec![
            (refused_what::FETCH, refused_why::OFF),
            (refused_what::POST, refused_why::OFF)
        ]
    );
    assert!(state.gk.stats().is_empty(), "no group started");
}

/// `KeyholdVolunteer{on}` with `conn`'s own pair, as a guest desktop offers.
fn volunteer(ik: &voipc_crypto::IdentityKeyPair, sid: UserId) -> ClientMessage {
    let (_, wire) = crate::gk_e2e_r2::conn_pair(ik, sid);
    ClientMessage::KeyholdVolunteer {
        on: true,
        platform: voipc_protocol::gk::platform::DESKTOP,
        pair: Some((&wire).into()),
    }
}

/// `conn`'s fetch of `group` with its own seat pair: unseated, it is told why it waits.
async fn fetch_waits(conn: &mut Conn, ik: &voipc_crypto::IdentityKeyPair, group: &str) -> u8 {
    let (_, wire) = crate::gk_e2e_r2::conn_pair(ik, conn.sid);
    conn.send(&ClientMessage::EpochFetch {
        group: group.to_string(),
        have: None,
        at: vec![],
        seat: Some((&wire).into()),
    })
    .await;
    match conn
        .expect(|m| matches!(m, ServerMessage::EpochWait { group: g, .. } if g == group))
        .await
    {
        ServerMessage::EpochWait { why, .. } => why,
        _ => unreachable!(),
    }
}

/// Whichever path starts a gated channel's group (a hook before the gate reached the
/// group key, a hook after it did, a sweep or an account hook naming no channel), the
/// group holds the gate before its first due: no guest is asked an ungated Genesis.
#[tokio::test]
async fn a_gated_channels_group_asks_no_due_ungated_whichever_path_started_it() {
    for path in ["before the gate", "after the gate", "naming no channel"] {
        let state = gk_state();
        let (keys_ik, ann_ik) = (ik(), ik());
        let mut keys = Conn::open(&state, "keys", &keys_ik).await;
        let mut ann = Conn::open(&state, "ann", &ann_ik).await;
        let group = lounge_group(&state, &ann.run).await;
        // Started with no follow here, as an eager seat or a sweep starts a group
        let start = |channel| {
            state.gk.on_follow(
                channel,
                &group,
                voipc_crypto::group_key::GroupKind::Text,
                9_999,
                None,
            )
        };
        match path {
            "before the gate" => start(LOUNGE),
            "naming no channel" => start(0),
            _ => {}
        }
        {
            let mut channels = state.channels.write().await;
            let c = channels.get_mut(&LOUNGE).unwrap();
            c.gate.groups = vec!["crew".into()];
            c.members.extend([keys.sid, ann.sid]);
        }
        // A gate set later tells the group key (gates.rs); a channel loaded or made with
        // its gate does not, and its first follow here does
        if path != "before the gate" {
            state.gk.on_gate(LOUNGE, true);
        }
        if path == "after the gate" {
            start(LOUNGE);
        }
        keys.follow().await;
        keys.send(&volunteer(&keys_ik, keys.sid)).await;
        keys.settled().await;
        ann.follow().await;
        // Gated, no guest may start its keys: the group has no keyholder
        assert_eq!(
            fetch_waits(&mut ann, &ann_ik, &group).await,
            wait::NO_KEYHOLDER,
            "{path}"
        );
        assert!(
            !keys
                .settled()
                .await
                .iter()
                .any(|f| matches!(f, ServerMessage::EpochDue { .. })),
            "{path}"
        );
    }
}

#[tokio::test]
async fn an_offer_past_its_budget_is_held_not_refused_and_goes_at_a_tick_unless_taken_back() {
    let state = gk_state();
    let (keys_ik, ann_ik) = (ik(), ik());
    let mut keys = Conn::open(&state, "keys", &keys_ik).await;
    let mut ann = Conn::open(&state, "ann", &ann_ik).await;
    let group = lounge_group(&state, &ann.run).await;
    keys.follow().await;
    ann.follow().await;
    let tx = state.sessions.get(&keys.sid).unwrap().control_tx.clone();
    let sid = keys.sid;
    let budget = |tokens: f64| {
        state.sessions.get_mut(&sid).unwrap().gk_volunteer_rate = RateLimiter::new(tokens, 0.0);
    };
    // Over the budget, taken back before a token came: nothing goes
    budget(0.0);
    keys.send(&volunteer(&keys_ik, keys.sid)).await;
    assert!(refusals(&keys.settled().await).is_empty(), "never refused");
    keys.send(&ClientMessage::KeyholdVolunteer {
        on: false,
        platform: voipc_protocol::gk::platform::DESKTOP,
        pair: None,
    })
    .await;
    keys.settled().await;
    budget(1.0);
    gk_volunteer_late(&state, keys.sid, &tx).await;
    assert_eq!(
        fetch_waits(&mut ann, &ann_ik, &group).await,
        wait::NO_KEYHOLDER
    );
    // Over the budget again: held, and at a tick with a token it goes
    budget(0.0);
    keys.send(&volunteer(&keys_ik, keys.sid)).await;
    assert!(refusals(&keys.settled().await).is_empty(), "never refused");
    gk_volunteer_late(&state, keys.sid, &tx).await;
    assert_eq!(
        fetch_waits(&mut ann, &ann_ik, &group).await,
        wait::NO_KEYHOLDER
    );
    budget(1.0);
    gk_volunteer_late(&state, keys.sid, &tx).await;
    keys.expect(|m| matches!(m, ServerMessage::EpochDue { group: g, .. } if *g == group))
        .await;
}

#[tokio::test]
async fn a_removed_text_channels_group_stops_and_its_followers_taken_out_in_bulk_follow_it_no_more()
{
    let state = gk_state();
    let mut ann = Conn::open(&state, "ann", &ik()).await;
    ann.follow().await;
    let group = lounge_group(&state, &ann.run).await;
    assert!(state.gk.get(&group).is_some());
    {
        // As layout's delete does: the followers out in bulk, then the channel
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&LOUNGE).unwrap();
        c.follow = Default::default();
        c.members.clear();
        state.remove_channel(&mut channels, LOUNGE);
    }
    assert!(state.gk.get(&group).is_none(), "its group stopped");
    ann.send(&ClientMessage::EpochFetch {
        group: group.clone(),
        have: None,
        at: vec![],
        seat: None,
    })
    .await;
    ann.expect(|m| {
        matches!(m, ServerMessage::EpochRefused { what, why, .. }
            if *what == refused_what::FETCH && *why == refused_why::NOT_MEMBER)
    })
    .await;
}

#[tokio::test]
async fn with_the_key_off_a_relay_that_had_it_on_still_attaches_its_database_for_kept_reads() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let store = state.accounts.as_ref().unwrap().store();
    let start = || {
        ServerState::new(
            &ServerConfig::default(),
            ServerSettings::default(),
            vec![],
            "test-admin-token".into(),
        )
    };
    // Never on: no incarnation, nothing kept to read, nothing attached
    crate::startup::gk_switch(&state, store, false)
        .await
        .unwrap();
    assert!(state.gk.id_for(LOUNGE, Some("conv")).starts_with("r:"));
    // On once, then off: the next start still reads kept groups from the database (1h)
    crate::startup::gk_switch(&start(), store, true)
        .await
        .unwrap();
    let off = start();
    crate::startup::gk_switch(&off, store, false).await.unwrap();
    assert_eq!(off.gk.id_for(LOUNGE, Some("conv")), "c:conv");
}

/// A group's name is 1 to 128 bytes, looked at before anything is kept of a message or comes
/// back in a refusal; and what a fetch names past 16 epochs is refused once, not each.
#[tokio::test]
async fn a_message_for_no_groups_name_is_dropped_and_a_long_fetch_answered_once_for_the_rest() {
    let state = crate::gk_e2e_r2::gk_state();
    let ik = voipc_crypto::generate_identity_key_pair();
    let mut ann = Conn::open(&state, "ann", &ik).await;
    let long = "x".repeat(40_000);
    let fetch = |group: &str, at: usize| ClientMessage::EpochFetch {
        group: group.to_string(),
        have: None,
        at: vec![
            voipc_protocol::gk::EpochRef {
                gen: [1; 16],
                epoch: 1
            };
            at
        ],
        seat: None,
    };
    let blob = ClientMessage::EpochBlobWanted {
        group: long.clone(),
        gen: [1; 16],
        epoch: 1,
        writer: voipc_protocol::gk::GkWriter {
            m: voipc_protocol::gk::GkMember::Conn(1),
            u: 1,
        },
    };
    for msg in [fetch(&long, 0), fetch("", 0), blob] {
        ann.send(&msg).await;
    }
    ann.send(&fetch("r:1", 1000)).await;
    let frames = ann.settled().await;
    assert_eq!(
        refusals(&frames),
        vec![(refused_what::FETCH, refused_why::NOT_STORED); 17]
    );
}

/// What waits for a group's task is counted by the message, not by what it names, and each of
/// these costs the task a walk of the lists or a read of the keyring.
#[tokio::test]
async fn a_keyholders_asks_name_so_many_lists_at_most_and_have_a_budget() {
    use voipc_protocol::gk::LISTS_WANTED_MAX;
    let state = gk_state();
    let mut ann = Conn::open(&state, "ann", &ik()).await;
    ann.follow().await;
    let group = lounge_group(&state, &ann.run).await;
    let lists = |n: usize| ClientMessage::EpochListsWanted {
        group: group.clone(),
        gen: [1; 16],
        versions: vec![(1, 1); n],
    };
    let keyring = ClientMessage::KeyringWanted {
        group: group.clone(),
        gen: [1; 16],
        have: None,
    };
    let mut asked = Vec::new();
    for (msg, budget) in [
        (lists(LISTS_WANTED_MAX), true),
        (lists(LISTS_WANTED_MAX + 1), true),
        (lists(1), false),
        (keyring, false),
    ] {
        if !budget {
            state.sessions.get_mut(&ann.sid).unwrap().gk_keyholder_rate =
                RateLimiter::new(0.0, 0.0);
        }
        ann.send(&msg).await;
        let m = ann
            .expect(|m| matches!(m, ServerMessage::EpochRefused { .. }))
            .await;
        asked.extend(refusals(&[m]));
    }
    assert_eq!(
        asked,
        [
            // The control: it reached the group, which knows her for no keyholder
            (refused_what::COMMIT, refused_why::NOT_MEMBER),
            (refused_what::COMMIT, refused_why::TOO_LARGE),
            (refused_what::COMMIT, refused_why::RATE),
            (refused_what::COMMIT, refused_why::RATE),
        ]
    );
}
