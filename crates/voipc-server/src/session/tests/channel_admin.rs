//! Changing channels (`session/channel_admin.rs`): their making, names and options.

use super::*;

/// A channel is created and then joined, and the join can be refused —
/// the creator is out of join budget, or their password is wrong for the
/// channel they have just made. Before 0.9.0 the timer that removes an
/// empty channel was started only by a *leave*, so a channel nobody ever
/// joined stayed in the map for the life of the server. Enough of them, at
/// one channel per five seconds, and nobody on the server can create one
/// again.
#[tokio::test]
async fn a_channel_whose_creator_never_joined_it_goes_away_on_its_own() {
    let state = Arc::new(ServerState::new(
        &ServerConfig::default(),
        ServerSettings {
            empty_channel_timeout_secs: 0,
            ..ServerSettings::default()
        },
        Vec::new(),
        "test-admin-token".into(),
    ));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;

    // Spend the joins, so the auto-join that follows the creation cannot.
    {
        let mut session = state.sessions.get_mut(&1).unwrap();
        while session.join_rate.try_consume() {}
    }

    alice
        .send(&ClientMessage::CreateChannel {
            name: "Orphan".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: true,
        })
        .await;
    alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await;

    // The timer is spawned with a zero timeout, so it only needs the
    // scheduler to come round to it.
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(10)).await;
        if state.channel_list().await.len() == 1 {
            break;
        }
    }
    let names: Vec<String> = state
        .channel_list()
        .await
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(
        names,
        vec!["General".to_string()],
        "the orphan stayed behind"
    );
}

/// W1-36: a name of only what draws nothing (U+2800, the usual blank Discord name) would
/// be a blank row in everyone's channel list.
#[tokio::test]
async fn a_channel_name_that_shows_nothing_is_refused() {
    let state = admin_state();
    // One each: making channels has a budget of its own
    for (who, name) in [("ann", "\u{2800}"), ("bob", "\u{fe0f}\u{34f} \u{2800}")] {
        let mut ann = connect(&state, who, IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
        ann.send(&ClientMessage::CreateChannel {
            name: name.into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: true,
        })
        .await;
        let ServerMessage::ChannelError { reason } = ann
            .expect("refused", |m| {
                matches!(m, ServerMessage::ChannelError { .. })
            })
            .await
        else {
            unreachable!()
        };
        assert!(reason.contains("invalid characters"), "{reason}");
    }
    assert!(!state
        .channels
        .read()
        .await
        .values()
        .any(|c| c.info.name.contains('\u{2800}')));
}

/// `voipc:channels` changes any channel's options, but showing real names
/// behind a pseudonym is an admin's or the creator's alone.
#[tokio::test]
async fn a_channel_editor_cannot_switch_anonymity_off() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut owner = connect(&state, "owner", lo).await; // user 1
    let mut editor = connect(&state, "editor", lo).await; // user 2
    grant(&state, 2, &["voipc:channels"]);
    owner
        .send(&ClientMessage::CreateChannel {
            name: "masks".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: true,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = owner
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let id = channel.channel_id;
    let set = |options: ChannelOptions| ClientMessage::SetChannelOptions {
        channel_id: id,
        options,
    };
    editor
        .send(&set(ChannelOptions {
            anonymous: Some(false),
            ..Default::default()
        }))
        .await;
    let ServerMessage::ChannelError { reason } = editor
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("anonymity off"), "{reason}");
    assert!(state.channels.read().await[&id].info.anonymous);
    // Another option of someone else's channel is fine
    editor
        .send(&set(ChannelOptions {
            hide_members: Some(true),
            ..Default::default()
        }))
        .await;
    editor
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.hide_members),
        )
        .await;
    // Showing a hidden member list again is the creator's too (W1-26): switched off for a
    // moment, it would hand the list to someone standing outside, with no row in the log
    editor
        .send(&set(ChannelOptions {
            hide_members: Some(false),
            ..Default::default()
        }))
        .await;
    let ServerMessage::ChannelError { reason } = editor
        .expect("refused", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(reason.contains("member list"), "{reason}");
    assert!(state.channels.read().await[&id].info.hide_members);
    // The creator may
    owner
        .send(&set(ChannelOptions {
            anonymous: Some(false),
            ..Default::default()
        }))
        .await;
    owner
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if !channel.anonymous),
        )
        .await;
    owner
        .send(&set(ChannelOptions {
            hide_members: Some(false),
            ..Default::default()
        }))
        .await;
    owner
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if !channel.hide_members),
        )
        .await;
}

/// A start on `path` as channels.json: with accounts on `db`, or without.
async fn start_on(path: &std::path::Path, db: Option<&TempDb>) -> Arc<ServerState> {
    let entries = crate::channels::load_and_prepare_channels(path).unwrap();
    let mut state = match db {
        Some(db) => layouts::restart(db, entries).await,
        None => Arc::new(ServerState::new(
            &legacy_config(),
            ServerSettings::default(),
            entries,
            "test-admin-token".into(),
        )),
    };
    crate::layout::keep_in(Arc::get_mut(&mut state).unwrap(), path.to_path_buf()).await;
    state
}

/// REL-1: a password and an option set in the app on a channel from channels.json were gone
/// with the next restart, and the room stood open with nobody told. Where the file cannot be
/// written, whoever changed it hears that.
#[tokio::test]
async fn a_change_on_a_channel_from_the_file_survives_a_restart() {
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    for db in [None, Some(&db)] {
        let path = std::env::temp_dir().join(format!(
            "voipc-channels-{}.json",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::write(&path, r#"[{"name": "staff"}]"#).unwrap();
        let state = start_on(&path, db).await;
        let mut ann = connect(&state, "ann#1234", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
        settled(&mut ann).await;
        grant(&state, 1, &["voipc:channels"]);
        ann.send(&ClientMessage::SetChannelPassword {
            channel_id: 1,
            password: Some("secret".into()),
        })
        .await;
        let slower = |secs| ClientMessage::SetChannelOptions {
            channel_id: 1,
            options: ChannelOptions {
                slow_mode_secs: Some(secs),
                ..Default::default()
            },
        };
        ann.send(&slower(30)).await;
        ann.expect(
            "both changes",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.slow_mode_secs == 30),
        )
        .await;
        // Read-only from here on: said, and not kept
        let mut only_read = std::fs::metadata(&path).unwrap().permissions();
        only_read.set_readonly(true);
        std::fs::set_permissions(&path, only_read).unwrap();
        ann.send(&slower(60)).await;
        let ServerMessage::ChannelError { reason } = ann
            .expect("the notice", |m| {
                matches!(m, ServerMessage::ChannelError { .. })
            })
            .await
        else {
            unreachable!()
        };
        assert!(reason.starts_with("This change lasts only until the server restarts"));

        let again = start_on(&path, db).await;
        let staff = again.channels.read().await[&1].info.clone();
        assert!(staff.has_password, "the room stands open");
        assert_eq!(staff.slow_mode_secs, 30);
        let hash = again.channels.read().await[&1].password.clone().unwrap();
        assert!(crate::channels::verify_password("secret", &hash));
        std::fs::remove_file(&path).unwrap();
    }
}

/// Outside its gate a channel is not there, so its end is not told there either: it would say
/// that there was one.
#[tokio::test]
async fn the_end_of_an_empty_channel_is_told_only_inside_its_gate() {
    let state = Arc::new(ServerState::new(
        &ServerConfig::default(),
        ServerSettings {
            empty_channel_timeout_secs: 0,
            ..ServerSettings::default()
        },
        Vec::new(),
        "test-admin-token".into(),
    ));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut bob = connect(&state, "bob", lo).await;
    // One each: making channels has a budget of its own
    for (maker, gated) in [("alice", true), ("carol", false)] {
        let mut alice = connect(&state, maker, lo).await;
        let alice_id = *state.username_to_session.get(maker).unwrap();
        grant(&state, alice_id, &["*"]);
        let den = create(&mut alice, "den", false).await;
        settled(&mut alice).await;
        if gated {
            let mut channels = state.channels.write().await;
            channels.get_mut(&den).unwrap().gate.groups = vec!["crew".into()];
        }
        alice
            .send(&ClientMessage::JoinChannel {
                channel_id: 0,
                password: None,
            })
            .await;
        let ended = |m: &ServerMessage| matches!(m, ServerMessage::ChannelDeleted { channel_id } if *channel_id == den);
        alice.expect("its end", ended).await;
        let stamp = u64::from(den);
        bob.send(&ClientMessage::Ping { timestamp: stamp }).await;
        let mut heard = false;
        loop {
            match bob.next().await.expect("the connection stays") {
                ServerMessage::Pong { timestamp } if timestamp == stamp => break,
                m => heard |= ended(&m),
            }
        }
        assert_eq!(heard, !gated);
    }
}
