use super::*;
use crate::channels::ChannelEntry;
use voipc_protocol::messages::{AdminOp, AdminReply};
use voipc_protocol::types::{ChannelCategory, ChannelGate, ChannelPlace};

/// A manager of channels: an account holding `voipc:channels`.
async fn manager(state: &Arc<ServerState>, name: &str) -> Client {
    let (c, _) = register(state, name).await;
    let sid = state
        .account_sessions
        .iter()
        .max_by_key(|e| *e.value())
        .map(|e| *e.value())
        .unwrap();
    grant(state, sid, &["voipc:channels"]);
    c
}

/// What the layout says to this account's connection right now.
async fn layout_of(
    state: &Arc<ServerState>,
    name: &str,
) -> (Vec<ChannelCategory>, Vec<ChannelPlace>) {
    let sid = state
        .sessions
        .iter()
        .find(|s| s.value().username == name)
        .map(|s| *s.key())
        .unwrap();
    let ServerMessage::ChannelLayout {
        categories,
        channels,
    } = crate::layout::for_session(state, sid).await
    else {
        unreachable!()
    };
    (categories, channels)
}

async fn relay_op(c: &mut Client, op: AdminOp, code: Option<String>) -> AccountReply {
    c.send(&ClientMessage::Account(AccountRequest::Admin { op, code }))
        .await;
    let ServerMessage::Account(r) = c
        .expect("the answer", |m| {
            matches!(
                m,
                ServerMessage::Account(AccountReply::Admin(_))
                    | ServerMessage::Account(AccountReply::Error { .. })
            )
        })
        .await
    else {
        unreachable!()
    };
    r
}

fn save(id: Option<u32>, name: &str, text: bool, category: Option<u32>) -> AdminOp {
    AdminOp::ChannelSave {
        id,
        name: name.into(),
        description: String::new(),
        text,
        auto_join: false,
        category,
        gate: None,
    }
}

async fn made(c: &mut Client, op: AdminOp) -> u32 {
    match relay_op(c, op, None).await {
        AccountReply::Admin(AdminReply::ChannelDone {
            channel_id: Some(id),
        }) => id,
        other => panic!("{other:?}"),
    }
}

async fn ok(c: &mut Client, op: AdminOp) {
    let r = relay_op(c, op, None).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ChannelDone { .. })),
        "{r:?}"
    );
}

async fn refused(c: &mut Client, op: AdminOp) -> String {
    match relay_op(c, op, None).await {
        AccountReply::Error { reason, .. } => reason,
        other => panic!("not refused: {other:?}"),
    }
}

/// The next layout this client hears.
async fn layout(c: &mut Client) -> (Vec<ChannelCategory>, Vec<ChannelPlace>) {
    let ServerMessage::ChannelLayout {
        categories,
        channels,
    } = c
        .expect("the layout", |m| {
            matches!(m, ServerMessage::ChannelLayout { .. })
        })
        .await
    else {
        unreachable!()
    };
    (categories, channels)
}

/// What a start does, on the same database, with `file` as channels.json.
pub(super) async fn restart(db: &TempDb, file: Vec<ChannelEntry>) -> Arc<ServerState> {
    let mut config = ServerConfig::default();
    config.accounts.mode = AccountsMode::Optional;
    config.accounts.registration = RegistrationMode::Open;
    // As `relay_state` started it: the key off
    config.group_key = false;
    let store = l4f_accounts::store::Store::connect(&format!("sqlite://{}", db.0.display()))
        .await
        .unwrap();
    let relay = crate::accounts::Relay::open_with(&config.accounts, store, &[9u8; 32])
        .await
        .unwrap();
    let kept = relay.layout_rows().await.unwrap();
    let mut entries = file;
    let apps = crate::layout::merge_kept(&kept, &mut entries);
    let mut state = ServerState::new(
        &config,
        ServerSettings::default(),
        entries,
        "test-admin-token".into(),
    );
    state.accounts = Some(Arc::new(relay));
    crate::layout::load(&state, kept, &apps).await;
    crate::accounts::locked_logs_at_boot(&state).await.unwrap();
    crate::gates::load(&state).await.unwrap();
    Arc::new(state)
}

/// W3-23: the file's channels had no place until someone used the arrows, and sorted after
/// every channel with one, so the newest channel made in the app came first.
#[tokio::test]
async fn a_channel_made_in_the_app_goes_below_the_files() {
    let db = TempDb(std::env::temp_dir().join(format!(
        "voipc-relay-{}.db",
        hex::encode(rand::random::<[u8; 8]>())
    )));
    let file = || {
        ["rules", "news"]
            .map(|name| ChannelEntry {
                name: name.into(),
                text: true,
                ..ChannelEntry::default()
            })
            .to_vec()
    };
    let state = restart(&db, file()).await;
    let (_kim, _) = register(&state, "kim").await;
    let sid = state.sessions.iter().map(|s| *s.key()).next().unwrap();
    grant(&state, sid, &["voipc:channels"]);
    crate::layout::channel_save(&state, sid, None, "later", "", true, false, None, None)
        .await
        .unwrap();
    let order = |state: Arc<ServerState>| async move {
        let ServerMessage::ChannelLayout { channels, .. } =
            crate::layout::for_session(&state, sid).await
        else {
            unreachable!()
        };
        let all = state.channels.read().await;
        channels
            .iter()
            .map(|p| all[&p.channel_id].info.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(order(state.clone()).await, ["rules", "news", "later"]);
    // Each row its own place: a tie is decided by the conversation's name at the next start
    let rows = state
        .accounts
        .as_ref()
        .unwrap()
        .layout_rows()
        .await
        .unwrap();
    let places: Vec<i64> = rows.rows.iter().map(|r| r.position).collect();
    let mut unique = places.clone();
    unique.dedup();
    assert_eq!(unique, places, "no two rows share a place");
    drop(state);
    let again = restart(&db, file()).await;
    let (_kim2, _) = register(&again, "kim2").await;
    let sid = again.sessions.iter().map(|s| *s.key()).next().unwrap();
    let ServerMessage::ChannelLayout { channels, .. } =
        crate::layout::for_session(&again, sid).await
    else {
        unreachable!()
    };
    let all = again.channels.read().await;
    let names: Vec<_> = channels
        .iter()
        .map(|p| all[&p.channel_id].info.name.clone())
        .collect();
    assert_eq!(
        names,
        ["rules", "news", "later"],
        "and the same at the next start"
    );
}

async fn named(state: &ServerState, name: &str) -> Option<(u32, String, ChannelGate, bool)> {
    let channels = state.channels.read().await;
    channels.values().find(|c| c.info.name == name).map(|c| {
        (
            c.info.channel_id,
            c.gate_key.clone(),
            c.gate.clone(),
            c.kept,
        )
    })
}

#[tokio::test]
async fn a_channel_made_in_the_app_survives_a_restart_with_its_place_and_its_log() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    ok(
        &mut m,
        AdminOp::CategorySave {
            id: None,
            name: "Games".into(),
        },
    )
    .await;
    let id = made(&mut m, save(None, "news", true, Some(1))).await;
    let (_, conv, _, kept) = named(&state, "news").await.unwrap();
    assert!(kept);
    assert!(
        conv.starts_with("c:") && conv.len() == 34,
        "its own uid, not its name's hash: {conv}"
    );

    let (categories, places) = layout_of(&state, "mona").await;
    assert_eq!(categories[0].name, "Games");
    let place = places.iter().find(|p| p.channel_id == id).unwrap();
    assert_eq!((place.category, place.kept), (Some(1), true));

    let again = restart(&db, Vec::new()).await;
    let (_, conv2, _, kept2) = named(&again, "news").await.expect("back after a restart");
    assert_eq!(conv2, conv, "the same log");
    assert!(kept2);
    let l = again.layout.read().await;
    assert_eq!(l.categories[0].name, "Games");
    assert_eq!(l.places.get(&conv).unwrap().category, Some(1));
}

/// A rename keeps the channel's log and gate: they go by its uid.
#[tokio::test]
async fn a_rename_keeps_the_log_and_reaches_the_row() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let id = made(&mut m, save(None, "news", true, None)).await;
    let (_, conv, _, _) = named(&state, "news").await.unwrap();
    ok(&mut m, save(Some(id), "headlines", true, None)).await;
    assert!(named(&state, "news").await.is_none());
    let (_, renamed, _, _) = named(&state, "headlines").await.unwrap();
    assert_eq!(renamed, conv);
    let again = restart(&db, Vec::new()).await;
    assert_eq!(named(&again, "headlines").await.unwrap().1, conv);
}

/// `SetChannelOptions` was written with the file's channels in mind, which
/// forget at a restart: a channel made in the app must not.
#[tokio::test]
async fn an_option_changed_in_the_ordinary_way_survives_a_restart() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let id = made(&mut m, save(None, "news", true, None)).await;
    crate::session::channel_updated(&state, {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&id).unwrap();
        c.info.slow_mode_secs = 30;
        c.info.clone()
    })
    .await;
    let again = restart(&db, Vec::new()).await;
    let (id2, ..) = named(&again, "news").await.unwrap();
    assert_eq!(again.channels.read().await[&id2].info.slow_mode_secs, 30);
}

/// An admin who switched a kept room's cameras off finds them off after a restart, as its
/// screen share option is (cam-a review F2: it came back on).
#[tokio::test]
async fn a_rooms_cameras_switched_off_stay_off_after_a_restart() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let id = made(&mut m, save(None, "stage", false, None)).await;
    assert!(state.channels.read().await[&id].info.cameras);
    crate::session::channel_updated(&state, {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&id).unwrap();
        c.info.cameras = false;
        c.info.clone()
    })
    .await;
    let again = restart(&db, Vec::new()).await;
    let (id2, ..) = named(&again, "stage").await.unwrap();
    let info = again.channels.read().await[&id2].info.clone();
    assert!(!info.cameras, "the cameras option came back on");
    assert!(info.screen_share, "only the cameras were switched off");
}

#[tokio::test]
async fn only_who_manages_channels_may_change_them() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut plain, _) = register(&state, "pete").await;
    for op in [
        save(None, "news", true, None),
        AdminOp::CategorySave {
            id: None,
            name: "x".into(),
        },
        AdminOp::LayoutSet {
            categories: vec![],
            channels: vec![],
        },
        AdminOp::WelcomeSet { channel_id: None },
    ] {
        let why = refused(&mut plain, op).await;
        assert!(why.contains("may not"), "{why}");
    }
}

/// W3-8: these four were tested only as their holders, so dropping a guard left all green.
/// The layout's own deletes check only what the person can see.
#[tokio::test]
async fn the_deletes_the_icon_and_a_link_revoke_are_not_a_plain_members() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let id = made(&mut m, save(None, "news", true, None)).await;
    ok(
        &mut m,
        AdminOp::CategorySave {
            id: None,
            name: "Info".into(),
        },
    )
    .await;
    let cat = state.layout.read().await.categories[0].id;
    let (mut plain, _) = register(&state, "pete").await;
    for (op, says) in [
        (AdminOp::ChannelDelete { id }, "may not"),
        (AdminOp::CategoryDelete { id: cat }, "may not"),
        (AdminOp::ServerIconSet { image: None }, "Only an admin"),
        (AdminOp::InviteLinkRevoke { id: "any".into() }, "may not"),
    ] {
        let why = refused(&mut plain, op.clone()).await;
        assert!(why.contains(says), "{op:?}: {why}");
    }
    assert!(state.channels.read().await.contains_key(&id));
    assert!(state
        .layout
        .read()
        .await
        .categories
        .iter()
        .any(|c| c.id == cat));
}

/// Telling people first and gating after would say the channel exists, and a
/// category named after what is gated says it just the same.
#[tokio::test]
async fn a_gated_channel_and_its_category_stay_hidden() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let (mut outsider, _) = register(&state, "pete").await;
    ok(
        &mut m,
        AdminOp::CategorySave {
            id: None,
            name: "Staff".into(),
        },
    )
    .await;
    // The manager has to pass the gate it sets
    grant(
        &state,
        state
            .account_sessions
            .iter()
            .min_by_key(|e| *e.value())
            .map(|e| *e.value())
            .unwrap(),
        &["*"],
    );
    let id = made(
        &mut m,
        AdminOp::ChannelSave {
            id: None,
            name: "secret".into(),
            description: String::new(),
            text: true,
            auto_join: false,
            category: Some(1),
            gate: Some(ChannelGate {
                groups: vec!["moderator".into()],
                speakers: vec![],
            }),
        },
    )
    .await;
    let (categories, places) = layout(&mut outsider).await;
    let (categories2, places2) = layout(&mut outsider).await;
    for (cats, seen) in [(&categories, &places), (&categories2, &places2)] {
        assert!(cats.is_empty(), "a category says what is hidden: {cats:?}");
        assert!(!seen.iter().any(|p| p.channel_id == id));
    }
    // And nothing else has told it
    outsider.send(&ClientMessage::Ping { timestamp: 5 }).await;
    loop {
        match outsider.next().await.unwrap() {
            ServerMessage::ChannelCreated { channel } => {
                assert_ne!(channel.name, "secret", "told an outsider")
            }
            ServerMessage::Pong { timestamp: 5 } => break,
            _ => {}
        }
    }
}

#[tokio::test]
async fn the_files_channels_are_placed_but_not_renamed_or_removed() {
    let (state, _db) = relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |s| {
        let entry = ChannelEntry {
            name: "lobby".into(),
            text: true,
            ..ChannelEntry::default()
        };
        let mut c = crate::state::Channel::from_entry(&entry, 7, true, true);
        c.kept = false;
        s.channels.get_mut().insert(7, c);
    })
    .await;
    let mut m = manager(&state, "mona").await;
    let why = refused(&mut m, save(Some(7), "renamed", true, None)).await;
    assert!(why.contains("channels.json"), "{why}");
    ok(
        &mut m,
        AdminOp::CategorySave {
            id: None,
            name: "Cat".into(),
        },
    )
    .await;
    ok(
        &mut m,
        AdminOp::LayoutSet {
            categories: vec![1],
            channels: vec![(7, Some(1))],
        },
    )
    .await;
    let conv = state.channels.read().await[&7].gate_key.clone();
    assert_eq!(state.layout.read().await.places[&conv].category, Some(1));
}

/// Everything kept in it goes, and it takes a fresh code.
#[tokio::test]
async fn deleting_takes_a_code_and_everything_kept_goes_with_it() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut m, _) = register(&state, "mona").await;
    // Before the grant: turning codes on reads the account's roles again
    let secret = totp_on(&mut m).await;
    m.send(&ClientMessage::Ping { timestamp: 1 }).await;
    m.expect("that done", |r| {
        matches!(r, ServerMessage::Pong { timestamp: 1 })
    })
    .await;
    let sid = state
        .account_sessions
        .iter()
        .next()
        .map(|e| *e.value())
        .unwrap();
    grant(&state, sid, &["voipc:channels"]);
    let id = made(&mut m, save(None, "news", true, None)).await;
    let (_, conv, _, _) = named(&state, "news").await.unwrap();
    let relay = state.accounts.as_deref().unwrap();
    crate::accounts::raw(
        relay,
        &format!("INSERT INTO voipc_gates (conv, may_join, may_speak) VALUES ('{conv}', 'crew', '') RETURNING 1"),
    )
    .await
    .unwrap();

    let asked = relay_op(&mut m, AdminOp::ChannelDelete { id }, None).await;
    assert!(
        matches!(asked, AccountReply::Admin(AdminReply::StepUp)),
        "{asked:?}"
    );
    assert!(
        named(&state, "news").await.is_some(),
        "nothing happened yet"
    );

    let code = format!(
        "{:06}",
        l4f_accounts::totp::code_at(&secret, l4f_accounts::util::now() / 30 + 1)
    );
    let r = relay_op(&mut m, AdminOp::ChannelDelete { id }, Some(code)).await;
    assert!(
        matches!(r, AccountReply::Admin(AdminReply::ChannelDone { .. })),
        "{r:?}"
    );
    assert!(named(&state, "news").await.is_none());
    for table in ["voipc_channels", "voipc_gates"] {
        let n = crate::accounts::raw(
            relay,
            &format!("SELECT COUNT(*) FROM {table} WHERE conv = '{conv}'"),
        )
        .await
        .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

/// A file edited since must not stop the relay, and its row is not thrown away:
/// take the clash out of the file and the channel is back.
#[tokio::test]
async fn a_kept_channel_that_clashes_with_the_file_waits_and_stops_nothing() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    made(&mut m, save(None, "news", true, None)).await;
    let (_, conv, ..) = named(&state, "news").await.unwrap();
    let file = vec![ChannelEntry {
        name: "NEWS".into(),
        text: true,
        ..ChannelEntry::default()
    }];
    let clashed = restart(&db, file).await;
    let (_, theirs, _, kept) = named(&clashed, "NEWS").await.unwrap();
    assert!(!kept && theirs != conv, "the file's own");
    assert!(named(&clashed, "news").await.is_none());
    let back = restart(&db, Vec::new()).await;
    assert!(named(&back, "news").await.is_some());
}

/// A row that does not read is the same: left out, and the start goes on.
#[tokio::test]
async fn a_row_that_does_not_read_stops_nothing() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.as_deref().unwrap();
    crate::accounts::raw(
        relay,
        "INSERT INTO voipc_channels (conv, entry, position) VALUES ('c:x', 'not json', 1) RETURNING 1",
    )
    .await
    .unwrap();
    let again = restart(&db, Vec::new()).await;
    assert_eq!(again.channels.read().await.len(), 1, "General alone");
}

/// The fingerprint at a start compares what only a start writes: a password set
/// in the app would look changed, and every stored member would be dropped.
#[tokio::test]
async fn a_restart_keeps_the_members_of_a_kept_channel_with_a_password() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let id = made(&mut m, save(None, "news", true, None)).await;
    let (_, conv, ..) = named(&state, "news").await.unwrap();
    crate::session::channel_updated(&state, {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&id).unwrap();
        // A hash a start accepts: an invalid one leaves the channel out, and then
        // nothing here would be testing the rule
        let hash = format!("sha256:{}", "ab".repeat(32));
        c.password = Some(zeroize::Zeroizing::new(hash));
        c.info.has_password = true;
        c.info.clone()
    })
    .await;
    let relay = state.accounts.as_deref().unwrap();
    let account = state
        .account_sessions
        .iter()
        .next()
        .map(|e| hex::encode(e.key()))
        .unwrap();
    crate::accounts::raw(
        relay,
        &format!(
            "INSERT INTO voipc_members (conv, account, joined_at) VALUES ('{conv}', X'{account}', 1) RETURNING 1"
        ),
    )
    .await
    .unwrap();
    let again = restart(&db, Vec::new()).await;
    assert!(
        named(&again, "news").await.is_some_and(|c| c.3),
        "it came back, as the app's"
    );
    let n = crate::accounts::raw(
        again.accounts.as_deref().unwrap(),
        &format!("SELECT COUNT(*) FROM voipc_members WHERE conv = '{conv}'"),
    )
    .await
    .unwrap();
    assert_eq!(n, 1);
}

/// One who cannot see a gated channel cannot move it, and reordering what they
/// can see leaves it where it was.
#[tokio::test]
async fn a_reorder_leaves_what_the_editor_cannot_see_in_place() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let a = made(&mut m, save(None, "aa", true, None)).await;
    let hidden = made(&mut m, save(None, "hidden", true, None)).await;
    let b = made(&mut m, save(None, "bb", true, None)).await;
    let (_, hidden_conv, ..) = named(&state, "hidden").await.unwrap();
    let before = state.layout.read().await.places[&hidden_conv].position;
    state
        .channels
        .write()
        .await
        .get_mut(&hidden)
        .unwrap()
        .gate
        .groups = vec!["crew".into()];
    ok(
        &mut m,
        AdminOp::LayoutSet {
            categories: vec![],
            channels: vec![(b, None), (a, None), (hidden, None)],
        },
    )
    .await;
    let l = state.layout.read().await;
    assert_eq!(l.places[&hidden_conv].position, before, "not touched");
    let channels = state.channels.read().await;
    let pos = |id: u32| l.places[&channels[&id].gate_key].position;
    assert!(pos(b) < pos(a), "swapped");
}

#[tokio::test]
async fn the_welcome_channel_is_a_kept_text_channel_anyone_can_open() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let voice = made(&mut m, save(None, "talk", false, None)).await;
    let text = made(&mut m, save(None, "rules", true, None)).await;
    let why = refused(
        &mut m,
        AdminOp::WelcomeSet {
            channel_id: Some(voice),
        },
    )
    .await;
    assert!(why.contains("text channel"), "{why}");
    ok(
        &mut m,
        AdminOp::WelcomeSet {
            channel_id: Some(text),
        },
    )
    .await;
    let (_, places) = layout_of(&state, "mona").await;
    assert_eq!(places.iter().find(|p| p.welcome).unwrap().channel_id, text);
}

/// W3-19: a password set on the welcome channel left it the welcome, so new devices landed
/// on a channel they could not open, and the panel had no button to unset it.
#[tokio::test]
async fn a_password_on_the_welcome_channel_ends_it_as_the_welcome() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    let text = made(&mut m, save(None, "rules", true, None)).await;
    let other = made(&mut m, save(None, "chat", true, None)).await;
    ok(
        &mut m,
        AdminOp::WelcomeSet {
            channel_id: Some(text),
        },
    )
    .await;
    async fn lock(m: &mut Client, id: ChannelId) {
        m.send(&ClientMessage::SetChannelPassword {
            channel_id: id,
            password: Some("pw".into()),
        })
        .await;
    }
    // The control: another channel's password leaves it
    lock(&mut m, other).await;
    m.expect(
        "locked",
        |x| matches!(x, ServerMessage::ChannelUpdated { channel } if channel.channel_id == other),
    )
    .await;
    assert!(state.layout.read().await.welcome.is_some());
    lock(&mut m, text).await;
    m.expect(
        "locked",
        |x| matches!(x, ServerMessage::ChannelUpdated { channel } if channel.channel_id == text),
    )
    .await;
    tokio::time::timeout(HANG, async {
        while state.layout.read().await.welcome.is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("no welcome now");
    let kept = state
        .accounts
        .as_ref()
        .unwrap()
        .layout_rows()
        .await
        .unwrap();
    assert_eq!(kept.welcome, None, "and none at the next start");
}

/// R2 F10: nothing capped the channels a holder of `voipc:channels` could make, and past
/// some 7,000 the layout framed no more for anyone.
#[tokio::test]
async fn a_server_full_of_channels_takes_no_more() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    {
        let mut channels = state.channels.write().await;
        let mut i = 0u32;
        while channels.values().filter(|c| c.persistent).count()
            < crate::layout::MAX_KEPT_CHANNELS - 1
        {
            let entry = ChannelEntry {
                name: format!("filler-{i}"),
                ..ChannelEntry::default()
            };
            channels.insert(
                5000 + i,
                crate::state::Channel::from_entry(&entry, 5000 + i, true, true),
            );
            i += 1;
        }
    }
    made(&mut m, save(None, "last-one", true, None)).await;
    let why = refused(&mut m, save(None, "one-too-many", true, None)).await;
    assert!(why.contains("channels at most"), "{why}");
    assert!(!state
        .channels
        .read()
        .await
        .values()
        .any(|c| c.info.name == "one-too-many"));
}

#[tokio::test]
async fn a_channel_past_what_one_frame_of_list_holds_is_made() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let mut m = manager(&state, "mona").await;
    // Past the 60 KiB one list holds: full descriptions, directly
    {
        let mut channels = state.channels.write().await;
        for i in 0..250u32 {
            let entry = ChannelEntry {
                name: format!("filler-{i}"),
                description: "d".repeat(256),
                ..ChannelEntry::default()
            };
            channels.insert(
                1000 + i,
                crate::state::Channel::from_entry(&entry, 1000 + i, true, true),
            );
        }
    }
    m.send(&admin_op(save(None, "one-more", true, None), None))
        .await;
    m.expect("the channel", |m| {
        matches!(
            m,
            ServerMessage::Account(AccountReply::Admin(AdminReply::ChannelDone {
                channel_id: Some(_)
            }))
        )
    })
    .await;
    assert!(state
        .channel_list()
        .await
        .iter()
        .any(|c| c.name == "one-more"));
}

/// A list comes in as many frames as it takes: nobody waits for room.
#[tokio::test]
async fn a_start_past_what_one_frame_of_list_holds_serves_every_channel() {
    let (state, db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let relay = state.accounts.as_deref().unwrap();
    for i in 0..250i64 {
        let entry = ChannelEntry {
            name: format!("kept-{i}"),
            description: "d".repeat(256),
            uid: Some(format!("u{i}")),
            ..ChannelEntry::default()
        };
        relay
            .layout_put(&entry.log_conv(), Some(&entry), i, None)
            .await
            .unwrap();
    }
    let again = restart(&db, Vec::new()).await;
    let list = again.channel_list().await;
    assert!(list.iter().any(|c| c.name == "kept-0"));
    assert!(list.iter().any(|c| c.name == "kept-249"));
    let framed = encode_server_msg(&ServerMessage::ChannelList { channels: list });
    assert!(
        framed.is_err() || framed.unwrap().len() > 60 * 1024,
        "the control"
    );
}

/// A channel deleted with a share still in it, of a sharer and a viewer moved out
/// before their moves' cleanup ran: the share ends with it, on its edge too, whose
/// counts go back to nothing, and its sharer may share again.
#[tokio::test]
async fn a_share_left_in_a_deleted_channel_ends_on_its_edges() {
    use super::edge_pool::{assigned, edge, joined, roomy, told, watch_on_edge, CoreMsg};
    let (state, _db) = relay_state_then(AccountsMode::Optional, RegistrationMode::Open, |state| {
        let mut config = crate::config::PoolConfig::default();
        config
            .edges
            .insert("e1".into(), super::edge_pool::E1_SECRET.into());
        config.local_first = 0;
        state.pool = crate::pool::Pool::new(&config).map(Arc::new);
    })
    .await;
    let (_e1, mut e1) = edge(&state, "e1", roomy()).await;
    let mut m = manager(&state, "mona").await;
    let deck = made(&mut m, save(None, "deck", false, None)).await;
    let mut alice = joined(&state, "alice#1001", deck).await;
    alice
        .send(&ClientMessage::StartScreenShare {
            source: "portal".into(),
            resolution: 1080,
            codec: VideoCodec::H264,
            same_clock: false,
        })
        .await;
    super::edge_pool::drained(&mut alice).await;
    let alice_uid = *state.username_to_session.get("alice#1001").unwrap();
    let mut bob = joined(&state, "bob#1002", deck).await;
    watch_on_edge(&mut bob, alice_uid).await;
    let bob_uid = *state.username_to_session.get("bob#1002").unwrap();
    for uid in [alice_uid, bob_uid] {
        state.join_channel(uid, uid, 0, None).await.unwrap();
    }
    assert_eq!(assigned(&state, "e1"), (1, 7500, 1));

    let mona = *state.account_sessions.iter().next().unwrap().value();
    state
        .sessions
        .get_mut(&mona)
        .unwrap()
        .account
        .as_mut()
        .unwrap()
        .step_up_at = Some(std::time::Instant::now());
    ok(&mut m, AdminOp::ChannelDelete { id: deck }).await;
    assert!(!state.channels.read().await.contains_key(&deck));
    assert_eq!(
        told(&mut e1),
        [CoreMsg::ShareEnded {
            share: alice_uid,
            core_ms: 0
        }]
    );
    assert_eq!(assigned(&state, "e1"), (0, 0, 0));
    assert!(state.share_fans.get(&alice_uid).is_none());
    assert!(!state.sessions.get(&alice_uid).unwrap().is_screen_sharing);
    assert_eq!(
        state.sessions.get(&bob_uid).unwrap().watching_screenshare,
        None
    );
}
