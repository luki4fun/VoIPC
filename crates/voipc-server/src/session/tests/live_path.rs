use super::*;
use crate::channels::ChannelEntry;
use crate::state::test_support::{add_user, put_in_channel};
use crate::state::Channel;
use voipc_relay_rate::RateLimiter;

/// All they are sent before a ping comes back, so all they were sent by then.
async fn drained(c: &mut Client) -> Vec<ServerMessage> {
    let stamp: u64 = rand::random();
    c.send(&ClientMessage::Ping { timestamp: stamp }).await;
    let mut seen = Vec::new();
    loop {
        match c.next().await.expect("the connection stays") {
            ServerMessage::Pong { timestamp } if timestamp == stamp => return seen,
            m => seen.push(m),
        }
    }
}

fn entry(name: &str) -> ChannelEntry {
    ChannelEntry {
        name: name.into(),
        text: true,
        auto_join: true,
        ..ChannelEntry::default()
    }
}

/// A channel from the file: it never expires under a test.
async fn text_channel(state: &ServerState, name: &str) -> ChannelId {
    let id = state.next_channel_id();
    let channel = Channel::from_entry(&entry(name), id, false, false);
    state.channels.write().await.insert(id, channel);
    id
}

/// A person on the live path, in these channels: their client and their id.
async fn follower(
    state: &Arc<ServerState>,
    name: &str,
    channels: &[ChannelId],
) -> (Client, UserId) {
    let (mut c, uid) = connect_with_bundle(state, name, test_bundle(20)).await;
    follow(&mut c, channels).await;
    (c, uid)
}

async fn follow(c: &mut Client, channels: &[ChannelId]) {
    c.send(&ClientMessage::JoinTextChannels {
        channels: channels.to_vec(),
        quiet: vec![],
    })
    .await;
    c.expect("TextJoined", |m| {
        matches!(m, ServerMessage::TextJoined { .. })
    })
    .await;
}

/// The whole answer to a `KeyCheck`: who is owed, as ids and as rows' ids.
async fn check(c: &mut Client, channel_id: ChannelId, restart: bool) -> Vec<UserId> {
    c.send(&ClientMessage::KeyCheck {
        channel_id,
        restart,
    })
    .await;
    let mut owed = Vec::new();
    loop {
        match c
            .expect("KeysOwed", |m| matches!(m, ServerMessage::KeysOwed { .. }))
            .await
        {
            ServerMessage::KeysOwed {
                ids,
                rows,
                more,
                refused,
                ..
            } => {
                assert!(!refused);
                owed.extend(ids);
                owed.extend(rows.iter().map(|r| r.user_id));
                if !more {
                    owed.sort_unstable();
                    return owed;
                }
            }
            _ => unreachable!(),
        }
    }
}

/// A check that is refused, and that says why.
async fn check_refused(c: &mut Client, channel_id: ChannelId) -> String {
    c.send(&ClientMessage::KeyCheck {
        channel_id,
        restart: false,
    })
    .await;
    let seen = drained(c).await;
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::KeysOwed { refused: true, ids, rows, .. }
                if ids.is_empty() && rows.is_empty())
        ),
        "{seen:?}"
    );
    seen.iter()
        .find_map(|m| match m {
            ServerMessage::ChannelError { reason } => Some(reason.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

async fn post(c: &mut Client, channel_id: ChannelId, ciphertext: Vec<u8>) {
    c.send(&ClientMessage::SendEncryptedChannelMessage {
        channel_id,
        ciphertext,
    })
    .await;
    settled(c).await;
}

fn posts(seen: &[ServerMessage]) -> usize {
    seen.iter()
        .filter(|m| matches!(m, ServerMessage::TextPost { .. }))
        .count()
}

fn exits(seen: &[ServerMessage]) -> Vec<Vec<ChannelId>> {
    seen.iter()
        .filter_map(|m| match m {
            ServerMessage::ChannelExits { channels } => {
                let mut c = channels.clone();
                c.sort_unstable();
                Some(c)
            }
            _ => None,
        })
        .collect()
}

async fn gone_from_the_relay(state: &ServerState, uid: UserId) {
    for _ in 0..500 {
        if !state.sessions.contains_key(&uid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("session {uid} is still there");
}

// ── Joining ──────────────────────────────────────────────────────

#[tokio::test]
async fn one_frame_joins_three_hundred_and_tells_nobody() {
    let state = admin_state();
    let mut ids = Vec::new();
    for i in 0..300 {
        ids.push(text_channel(&state, &format!("c{i}")).await);
    }
    let (mut bob, _) = follower(&state, "bob", &[]).await;
    let (mut ann, ann_id) = connect_with_bundle(&state, "ann", test_bundle(1)).await;
    settled(&mut ann).await;
    settled(&mut bob).await;

    ann.send(&ClientMessage::JoinTextChannels {
        channels: ids.clone(),
        quiet: vec![],
    })
    .await;
    let seen = drained(&mut ann).await;
    let rows: Vec<_> = seen
        .iter()
        .filter_map(|m| match m {
            ServerMessage::TextJoined { joined, refused } => {
                assert!(refused.is_empty());
                Some(joined.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(rows.len(), 1, "one frame back: {rows:?}");
    assert_eq!(rows[0].len(), 300);
    assert!(rows[0].iter().all(|r| !r.1 && !r.2 && r.3 == 0));
    {
        let channels = state.channels.read().await;
        assert!(ids.iter().all(|i| channels[i].members.contains(&ann_id)));
    }

    let told = drained(&mut bob).await;
    assert!(
        !told.iter().any(|m| matches!(
            m,
            ServerMessage::UserJoined { .. } | ServerMessage::UserList { .. }
        )),
        "{told:?}"
    );

    // The control: a voice join still tells everyone
    let room = create(&mut ann, "room", false).await;
    bob.expect(
        "UserJoined",
        |m| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == room),
    )
    .await;
}

/// The channels a frame cannot name in one answer come in several.
#[tokio::test]
async fn a_long_join_answer_comes_in_frames_that_fit() {
    let state = admin_state();
    let mut ids = Vec::new();
    for i in 0..7000 {
        ids.push(text_channel(&state, &format!("c{i}")).await);
    }
    let (mut ann, _) = connect_with_bundle(&state, "ann", test_bundle(1)).await;
    ann.send(&ClientMessage::JoinTextChannels {
        channels: ids.clone(),
        quiet: vec![],
    })
    .await;
    let seen = drained(&mut ann).await;
    let frames = seen
        .iter()
        .filter(|m| matches!(m, ServerMessage::TextJoined { .. }))
        .count();
    let joined: usize = seen
        .iter()
        .map(|m| match m {
            ServerMessage::TextJoined { joined, .. } => joined.len(),
            _ => 0,
        })
        .sum();
    assert_eq!((frames, joined), (3, 7000));
}

#[tokio::test]
async fn a_gate_keeps_the_join_many_out_and_says_nothing() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, ci) = register(&state, "cat").await;
    let mut gia = connect(&state, "gia#1234", "203.0.113.4".parse().unwrap()).await;
    give(&state, bi.id, "crew", true).await;
    let gated = text_channel(&state, "gated").await;
    let locked = text_channel(&state, "locked").await;
    let room = create(&mut bob, "room", false).await;
    {
        let mut channels = state.channels.write().await;
        channels.get_mut(&gated).unwrap().gate.groups = vec!["crew".into()];
        channels.get_mut(&locked).unwrap().password =
            Some(zeroize::Zeroizing::new("pw".to_string()));
    }
    let missing = 999_999;
    let asked = vec![gated, locked, room, missing];
    let refused_of = |seen: &[ServerMessage]| -> Vec<ChannelId> {
        seen.iter()
            .find_map(|m| match m {
                ServerMessage::TextJoined { joined, refused } => {
                    assert!(joined.is_empty(), "{joined:?}");
                    Some(refused.clone())
                }
                _ => None,
            })
            .unwrap()
    };
    for c in [&mut cat, &mut gia] {
        c.send(&ClientMessage::JoinTextChannels {
            channels: asked.clone(),
            quiet: vec![],
        })
        .await;
        assert_eq!(refused_of(&drained(c).await), asked, "one answer for all");
    }
    assert!(!state.channels.read().await[&gated]
        .members
        .contains(&sid_of_account(&state, ci.id)));

    // The control: who is in the group is in, and hears that it has a gate
    bob.send(&ClientMessage::JoinTextChannels {
        channels: vec![gated],
        quiet: vec![],
    })
    .await;
    let seen = drained(&mut bob).await;
    assert!(
        seen.iter().any(|m| matches!(
            m,
            ServerMessage::TextJoined { joined, refused }
                if refused.is_empty() && joined.len() == 1 && joined[0].0 == gated && joined[0].2
        )),
        "{seen:?}"
    );
}

fn sid_of_account(state: &ServerState, id: [u8; 16]) -> SessionId {
    *state.account_sessions.get(&id).unwrap()
}

/// `*` sees a gated channel and enters by a click, a person's own act.
#[tokio::test]
async fn a_star_only_passer_is_refused_by_the_join_many_and_a_click_admits_them() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    let gated = text_channel(&state, "gated").await;
    state
        .channels
        .write()
        .await
        .get_mut(&gated)
        .unwrap()
        .gate
        .groups = vec!["crew".into()];
    ann.send(&ClientMessage::JoinTextChannels {
        channels: vec![gated],
        quiet: vec![],
    })
    .await;
    let seen = drained(&mut ann).await;
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::TextJoined { joined, refused }
            if joined.is_empty() && refused == &[gated])
        ),
        "{seen:?}"
    );
    ann.send(&ClientMessage::JoinChannel {
        channel_id: gated,
        password: None,
    })
    .await;
    let seen = drained(&mut ann).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::TextJoined { joined, .. }
            if joined.len() == 1 && joined[0].0 == gated)),
        "{seen:?}"
    );
    let sid = sid_of_account(&state, ai.id);
    assert!(state.channels.read().await[&gated].members.contains(&sid));
}

/// The room tests below: what someone outside it hears of a join by `amy` once `room` is
/// made up as `shape` says.
async fn a_join_as_heard(shape: impl FnOnce(&mut Channel)) -> UserInfo {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (mut bob, _) = follower(&state, "bob", &[]).await;
    let mut amy = connect(&state, "amy", lo).await;
    let room = create(&mut amy, "room", false).await;
    amy.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == room),
    )
    .await;
    amy.send(&ClientMessage::JoinChannel {
        channel_id: 0,
        password: None,
    })
    .await;
    settled(&mut amy).await;
    shape(state.channels.write().await.get_mut(&room).unwrap());
    settled(&mut bob).await;
    amy.send(&ClientMessage::JoinChannel {
        channel_id: room,
        password: Some("pw".into()),
    })
    .await;
    let heard = |m: &ServerMessage| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == room);
    match bob.expect("UserJoined", heard).await {
        ServerMessage::UserJoined { user } => user,
        _ => unreachable!(),
    }
}

/// An ask would answer anyone with these rows, and every app would ask.
#[tokio::test]
async fn a_public_rooms_join_carries_the_name() {
    assert_eq!(a_join_as_heard(|_| {}).await.username, "amy");
}

#[tokio::test]
async fn an_anonymous_rooms_does_not() {
    let heard = a_join_as_heard(|c| c.info.anonymous = true).await;
    assert_eq!((heard.username.as_str(), heard.account), ("", None));
}

#[tokio::test]
async fn a_private_rooms_does_not() {
    let heard = a_join_as_heard(|c| c.info.hide_members = true).await;
    assert_eq!((heard.username.as_str(), heard.user_id), ("", 0));
    let heard = a_join_as_heard(|c| {
        c.password = Some(zeroize::Zeroizing::new("pw".to_string()));
    })
    .await;
    assert_eq!((heard.username.as_str(), heard.user_id), ("", 0));
}

/// A change of badges reaches who may now hold that row, as a join does: for the lobby,
/// whoever shows its list (since 25).
#[tokio::test]
async fn a_change_reaches_who_was_told_a_public_rooms_name() {
    let state = admin_state();
    let (mut bob, _) = follower(&state, "bob", &[]).await;
    let (mut amy, amy_id) = connect_with_bundle(&state, "amy", test_bundle(1)).await;
    let room = create(&mut bob, "room", false).await;
    bob.send(&ClientMessage::WatchLobby { on: true }).await;
    settled(&mut amy).await;
    settled(&mut bob).await;
    let info = user_info_for(&state, amy_id, amy_id, 0);
    broadcast_user_updated(&state, info).await;
    let got = bob
        .expect("UserUpdated", |m| {
            matches!(m, ServerMessage::UserUpdated { .. })
        })
        .await;
    assert!(
        matches!(&got, ServerMessage::UserUpdated { user } if user.username == "amy"),
        "{got:?}"
    );
    assert!(room > 0);
}

#[tokio::test]
async fn a_click_into_a_text_channel_answers_alone_with_no_roster() {
    let state = admin_state();
    let lobby = text_channel(&state, "lobby").await;
    let (mut bob, _) = follower(&state, "bob", &[lobby]).await;
    let (mut ann, _) = follower(&state, "ann", &[]).await;
    settled(&mut bob).await;
    for _ in 0..2 {
        ann.send(&ClientMessage::JoinChannel {
            channel_id: lobby,
            password: None,
        })
        .await;
        let seen = drained(&mut ann).await;
        assert!(
            seen.iter()
                .any(|m| matches!(m, ServerMessage::TextJoined { joined, .. }
                if joined.len() == 1 && joined[0].0 == lobby)),
            "{seen:?}"
        );
        assert!(
            !seen
                .iter()
                .any(|m| matches!(m, ServerMessage::UserList { channel_id, .. }
                if *channel_id == lobby)),
            "{seen:?}"
        );
    }
    // A second click is no newcomer: only one stamp was given
    assert_eq!(state.channels.read().await[&lobby].follow.last_join, 2);
    let told = drained(&mut bob).await;
    assert!(
        !told
            .iter()
            .any(|m| matches!(m, ServerMessage::UserJoined { .. })),
        "{told:?}"
    );
}

#[tokio::test]
async fn leaving_tells_the_leaver_alone_and_a_hand_joined_channels_followers() {
    let state = admin_state();
    let open = text_channel(&state, "open").await;
    let by_hand = text_channel(&state, "by hand").await;
    state
        .channels
        .write()
        .await
        .get_mut(&by_hand)
        .unwrap()
        .info
        .auto_join = false;
    let (mut bob, _) = follower(&state, "bob", &[open, by_hand]).await;
    let (mut ann, ann_id) = follower(&state, "ann", &[open, by_hand]).await;
    for id in [open, by_hand] {
        ann.send(&ClientMessage::LeaveChannel { channel_id: id })
            .await;
        ann.expect(
            "UserLeft",
            |m| matches!(m, ServerMessage::UserLeft { user_id, channel_id } if *user_id == ann_id && *channel_id == id),
        )
        .await;
    }
    let seen = drained(&mut bob).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::UserLeft { .. })),
        "{seen:?}"
    );
    let gone: Vec<_> = seen
        .iter()
        .filter_map(|m| match m {
            ServerMessage::MemberGone {
                channel_id,
                user_id,
            } => Some((*channel_id, *user_id)),
            _ => None,
        })
        .collect();
    assert_eq!(
        gone,
        [(by_hand, ann_id)],
        "an open channel needs no such word"
    );
}

/// Text channels cannot be anonymous; a room that is keeps every frame it has.
#[tokio::test]
async fn an_anonymous_room_refuses_the_join_many_and_its_page_keeps_its_pseudonyms() {
    let state = admin_state();
    let (mut ann, ann_id) = connect_with_bundle(&state, "ann", test_bundle(1)).await;
    let room = create(&mut ann, "room", false).await;
    {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&room).unwrap();
        c.info.anonymous = true;
        c.pseudonyms.insert(ann_id, "Quiet Otter".into());
    }
    let (mut bob, bob_id) = follower(&state, "bob", &[]).await;
    bob.send(&ClientMessage::JoinTextChannels {
        channels: vec![room],
        quiet: vec![],
    })
    .await;
    let seen = drained(&mut bob).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::TextJoined { refused, .. } if refused == &[room])),
        "{seen:?}"
    );
    bob.send(&ClientMessage::RequestChannelPage {
        channel_id: room,
        after: 0,
    })
    .await;
    let seen = drained(&mut bob).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::ChannelPage { .. })),
        "from outside: {seen:?}"
    );
    // In the room the names stay hidden, his own row beside hers
    {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&room).unwrap();
        c.members.insert(bob_id);
        c.pseudonyms.insert(bob_id, "Loud Heron".into());
    }
    bob.send(&ClientMessage::RequestChannelPage {
        channel_id: room,
        after: 0,
    })
    .await;
    let page = bob
        .expect("ChannelPage", |m| {
            matches!(m, ServerMessage::ChannelPage { .. })
        })
        .await;
    assert!(
        matches!(&page, ServerMessage::ChannelPage { ids, rows, total: 2, next: 0, .. }
            if ids.is_empty() && rows.iter().any(|r| r.user_id == ann_id && r.username == "Quiet Otter" && r.account.is_none())),
        "{page:?}"
    );
}

// ── Keys and posts ───────────────────────────────────────────────

#[tokio::test]
async fn a_post_reaches_only_those_the_writer_keyed() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut ann, ann_id) = follower(&state, "ann", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;

    // A member the writer never asked about gets nothing
    post(&mut ann, id, vec![1]).await;
    assert_eq!(posts(&drained(&mut bob).await), 0);

    assert_eq!(check(&mut ann, id, false).await, [bob_id]);
    post(&mut ann, id, vec![2]).await;
    let seen = drained(&mut bob).await;
    assert!(
        seen.iter().any(|m| matches!(
            m,
            ServerMessage::TextPost { channel_id, user_id, username, account: None, is_admin: false, is_moderator: false, ciphertext, .. }
                if *channel_id == id && *user_id == ann_id && username == "ann" && ciphertext == &[2]
        )),
        "{seen:?}"
    );
    assert_eq!(posts(&seen), 1);
    assert_eq!(posts(&drained(&mut ann).await), 0, "not to the writer");

    // Someone newer than the writer's last check waits for the next one
    let (mut cat, cat_id) = follower(&state, "cat", &[id]).await;
    post(&mut ann, id, vec![3]).await;
    assert_eq!(posts(&drained(&mut cat).await), 0);
    assert_eq!(posts(&drained(&mut bob).await), 1);
    assert_eq!(check(&mut ann, id, false).await, [cat_id]);
    post(&mut ann, id, vec![4]).await;
    assert_eq!(posts(&drained(&mut cat).await), 1);

    // The mark is the post's time, for someone joining later
    let (mut dan, _) = connect_with_bundle(&state, "dan", test_bundle(1)).await;
    dan.send(&ClientMessage::JoinTextChannels {
        channels: vec![id],
        quiet: vec![],
    })
    .await;
    let seen = drained(&mut dan).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::TextJoined { joined, .. }
            if joined.len() == 1 && joined[0].3 > 0)),
        "{seen:?}"
    );
}

#[tokio::test]
async fn keys_owed_names_newcomers_then_everyone_on_restart() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut ann, _) = follower(&state, "ann", &[id]).await;
    assert!(check(&mut ann, id, false).await.is_empty());
    let (_bob, bob_id) = follower(&state, "bob", &[id]).await;
    assert_eq!(check(&mut ann, id, false).await, [bob_id]);
    assert!(check(&mut ann, id, false).await.is_empty(), "named already");
    let (_cat, cat_id) = follower(&state, "cat", &[id]).await;
    assert_eq!(
        check(&mut ann, id, false).await,
        [cat_id],
        "the newcomer alone"
    );
    let (_dan, dan_id) = follower(&state, "dan", &[id]).await;
    assert_eq!(check(&mut ann, id, true).await, [bob_id, cat_id, dan_id]);
    assert!(check(&mut ann, id, false).await.is_empty());
}

/// Bare ids for whoever a public list names, so 2000 people are 8 KB, not 66; rows for
/// who it does not. A row feeds the pin check, and says the text channel, never a room.
/// Since 25 no app holds the lobby whole, so someone standing there is a row.
#[tokio::test]
async fn keys_owed_names_only_who_no_public_list_names() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let id = text_channel(&state, "lobby").await;
    let (mut ann, _) = register(&state, "ann").await;
    follow(&mut ann, &[id]).await;
    check(&mut ann, id, false).await;

    let (mut bob, bi) = register(&state, "bob").await; // stays in General
    let (mut cat, ci) = register(&state, "cat").await; // a public room
    let (mut dia, di) = register(&state, "dia").await; // an anonymous room
    let (mut eve, ei) = register(&state, "eve").await; // a room with a gate
    let room = create(&mut cat, "public", false).await;
    let anonymous = create(&mut dia, "anon", false).await;
    let gated = create(&mut eve, "gated", false).await;
    for c in [&mut bob, &mut cat, &mut dia, &mut eve] {
        follow(c, &[id]).await;
    }
    {
        let mut channels = state.channels.write().await;
        channels.get_mut(&anonymous).unwrap().info.anonymous = true;
        channels.get_mut(&gated).unwrap().gate.groups = vec!["admin".into()];
    }
    ann.send(&ClientMessage::KeyCheck {
        channel_id: id,
        restart: false,
    })
    .await;
    let got = ann
        .expect("KeysOwed", |m| matches!(m, ServerMessage::KeysOwed { .. }))
        .await;
    let ServerMessage::KeysOwed {
        mut ids,
        rows,
        more: false,
        refused: false,
        ..
    } = got
    else {
        panic!("{got:?}");
    };
    ids.sort_unstable();
    assert_eq!(ids, [sid_of_account(&state, ci.id)]);
    let mut named: Vec<_> = rows
        .iter()
        .map(|r| (r.username.as_str(), r.account, r.channel_id))
        .collect();
    named.sort_unstable();
    assert_eq!(
        named,
        [
            ("bob", Some(bi.id), id),
            ("dia", Some(di.id), id),
            ("eve", Some(ei.id), id),
        ],
        "their name, their account, and this channel"
    );
    assert!(room > 0);
}

/// Past what a frame holds, `more` says so: at 13,000 ids and well before with rows.
#[tokio::test]
async fn a_long_keys_owed_comes_in_frames_that_fit() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let hidden = 1_000_000;
    put_in_channel(&state, hidden, &[]).await;
    state
        .channels
        .write()
        .await
        .get_mut(&hidden)
        .unwrap()
        .info
        .hide_members = true;
    let mut everyone = Vec::new();
    for i in 0..15_000 {
        let (uid, _) = add_user(&state, &format!("u{i}"));
        everyone.push(uid);
    }
    {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&id).unwrap();
        for uid in &everyone {
            c.members.insert(*uid);
            c.follow.set(*uid, false);
        }
    }
    for uid in &everyone[..1500] {
        state.sessions.get_mut(uid).unwrap().channel_id = hidden;
    }
    let frames = state.keys_owed(id, 0, false).await.unwrap();
    assert!(frames.len() > 1);
    let mut seen = Vec::new();
    for (ids, rows) in frames {
        let msg = ServerMessage::KeysOwed {
            channel_id: id,
            ids: ids.clone(),
            rows: rows.clone(),
            more: true,
            refused: false,
        };
        assert!(encode_server_msg(&msg).is_ok(), "over a frame");
        seen.extend(ids);
        seen.extend(rows.iter().map(|r| r.user_id));
    }
    seen.sort_unstable();
    assert_eq!(seen, everyone);
}

/// Someone who may not post uploads nothing for it, and a refused check is no attempt.
#[tokio::test]
async fn a_writer_who_may_not_post_is_owed_nothing_and_slow_mode_does_not_start() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut ann, ann_id) = follower(&state, "ann", &[id]).await;
    let (_bob, _) = follower(&state, "bob", &[id]).await;

    // Read-only here
    state
        .sessions
        .get_mut(&ann_id)
        .unwrap()
        .listen_only
        .insert(id);
    assert!(check_refused(&mut ann, id).await.contains("only read"));
    state
        .sessions
        .get_mut(&ann_id)
        .unwrap()
        .listen_only
        .remove(&id);
    // Only moderators post
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .announce = true;
    assert!(check_refused(&mut ann, id)
        .await
        .contains("only moderators"));
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .announce = false;
    // Not a channel for this at all, and not one they are in
    assert!(check_refused(&mut ann, 999_999)
        .await
        .contains("not in that channel"));
    assert!(!state.channels.read().await[&id]
        .follow
        .keyed
        .contains_key(&ann_id));

    // Slow mode: the check starts no clock, the post does, and then a check says wait
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .slow_mode_secs = 60;
    assert_eq!(check(&mut ann, id, false).await.len(), 1);
    assert_eq!(state.post_marks.len(), 0);
    post(&mut ann, id, vec![1]).await;
    assert_eq!(state.post_marks.len(), 1);
    assert!(check_refused(&mut ann, id).await.contains("slow mode"));
}

/// A voice room's chat keeps its own path, and has no check.
#[tokio::test]
async fn a_voice_room_has_no_key_check_and_keeps_its_chat() {
    let state = admin_state();
    let (mut ann, _) = follower(&state, "ann", &[]).await;
    let (mut bob, _) = follower(&state, "bob", &[]).await;
    let room = create(&mut ann, "room", false).await;
    bob.send(&ClientMessage::JoinChannel {
        channel_id: room,
        password: None,
    })
    .await;
    settled(&mut bob).await;
    settled(&mut ann).await;
    check_refused(&mut ann, room).await;
    post(&mut ann, room, vec![1]).await;
    bob.expect("the room's chat", |m| {
        matches!(m, ServerMessage::EncryptedChannelChatMessage { channel_id, .. } if *channel_id == room)
    })
    .await;
}

#[tokio::test]
async fn a_flood_of_key_checks_is_refused_and_says_so() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut ann, ann_id) = follower(&state, "ann", &[id]).await;
    state.sessions.get_mut(&ann_id).unwrap().key_check_rate = RateLimiter::new(1.0, 0.0);
    check(&mut ann, id, false).await;
    assert!(check_refused(&mut ann, id).await.contains("too fast"));
}

/// One post goes to everyone online, so what it weighs is limited as well as how many.
#[tokio::test]
async fn a_text_post_has_a_size_and_a_byte_budget() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut ann, _) = follower(&state, "ann", &[id]).await;
    let (mut bob, _) = follower(&state, "bob", &[id]).await;
    check(&mut ann, id, false).await;

    ann.send(&ClientMessage::SendEncryptedChannelMessage {
        channel_id: id,
        ciphertext: vec![0; 16 * 1024 + 1],
    })
    .await;
    let seen = drained(&mut ann).await;
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::ChannelError { reason } if reason == POST_TOO_LARGE)
        ),
        "{seen:?}"
    );
    assert_eq!(posts(&drained(&mut bob).await), 0);

    // 64 KiB at once, and a burst of 5 posts: the fifth of these is past the bytes
    for _ in 0..4 {
        post(&mut ann, id, vec![0; 16 * 1024]).await;
    }
    assert_eq!(posts(&drained(&mut bob).await), 4);
    ann.send(&ClientMessage::SendEncryptedChannelMessage {
        channel_id: id,
        ciphertext: vec![0; 16 * 1024],
    })
    .await;
    let seen = drained(&mut ann).await;
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::ChannelError { reason } if reason.contains("too fast"))
        ),
        "{seen:?}"
    );
    assert_eq!(posts(&drained(&mut bob).await), 0);
}

#[tokio::test]
async fn a_disconnect_tells_nobody_and_an_exit_tells_only_who_keyed_the_leaver() {
    let state = admin_state();
    let one = text_channel(&state, "one").await;
    let two = text_channel(&state, "two").await;
    let (mut wes, _) = follower(&state, "wes", &[one, two]).await; // keys the leavers
    let (mut old, _) = follower(&state, "old", &[one, two]).await; // keyed before they came
    check(&mut old, one, false).await;
    check(&mut old, two, false).await;
    let (mut non, _) = follower(&state, "non", &[one, two]).await; // never wrote
    let (lou, lou_id) = follower(&state, "lou", &[one, two]).await; // goes offline
    let (mut lea, _) = follower(&state, "lea", &[one, two]).await; // leaves
    let (mut ban, ban_id) = follower(&state, "ban", &[one, two]).await; // is thrown out
    check(&mut wes, one, false).await;
    check(&mut wes, two, false).await;
    for c in [&mut wes, &mut old, &mut non] {
        drained(c).await;
    }

    // Going offline
    drop(lou);
    gone_from_the_relay(&state, lou_id).await;
    crate::session::send_exits(&state);
    assert!(
        exits(&drained(&mut wes).await).is_empty(),
        "age covers this"
    );
    assert!(!state.channels.read().await[&one].members.contains(&lou_id));

    // Leaving one
    lea.send(&ClientMessage::LeaveChannel { channel_id: one })
        .await;
    settled(&mut lea).await;
    crate::session::send_exits(&state);
    assert_eq!(exits(&drained(&mut wes).await), [vec![one]]);
    assert!(exits(&drained(&mut old).await).is_empty());
    assert!(exits(&drained(&mut non).await).is_empty());

    // Thrown out of both is one frame for the writer
    state.sessions.get_mut(&ban_id).unwrap().ejected = true;
    ban.send(&ClientMessage::Disconnect).await;
    drop(ban);
    gone_from_the_relay(&state, ban_id).await;
    crate::session::send_exits(&state);
    let mut both = vec![one, two];
    both.sort_unstable();
    assert_eq!(exits(&drained(&mut wes).await), [both]);
    assert!(exits(&drained(&mut old).await).is_empty());
}

/// A kick and a ban from the server are exits; each path sets the flag behind that.
#[tokio::test]
async fn a_server_kick_is_an_exit() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let id = text_channel(&state, "lobby").await;
    let mut boss = connect(&state, "boss", lo).await;
    boss.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    settled(&mut boss).await;
    let (mut wes, _) = follower(&state, "wes", &[id]).await;
    let (mut tom, tom_id) = follower(&state, "tom", &[id]).await;
    check(&mut wes, id, false).await;
    boss.send(&ClientMessage::AdminKick {
        user_id: tom_id,
        reason: String::new(),
    })
    .await;
    tom.expect("Disconnected", |m| {
        matches!(m, ServerMessage::Disconnected { .. })
    })
    .await;
    drop(tom);
    gone_from_the_relay(&state, tom_id).await;
    crate::session::send_exits(&state);
    assert_eq!(exits(&drained(&mut wes).await), [vec![id]]);
}

#[tokio::test]
async fn a_leaver_nobody_keyed_rotates_nothing() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, _) = follower(&state, "wes", &[id]).await;
    check(&mut wes, id, false).await;
    let (mut lea, _) = follower(&state, "lea", &[id]).await;
    lea.send(&ClientMessage::LeaveChannel { channel_id: id })
        .await;
    settled(&mut lea).await;
    crate::session::send_exits(&state);
    assert!(state.exits_due.is_empty());
    assert!(exits(&drained(&mut wes).await).is_empty());
}

#[tokio::test]
async fn a_batch_is_checked_per_target() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let id = text_channel(&state, "lobby").await;
    let (mut ann, ai) = register(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut out, oi) = register(&state, "out").await;
    follow(&mut ann, &[id]).await;
    follow(&mut bob, &[id]).await;
    follow(&mut out, &[]).await;
    let ann_id = sid_of_account(&state, ai.id);
    let bob_id = sid_of_account(&state, bi.id);
    let out_id = sid_of_account(&state, oi.id);
    ann.send(&ClientMessage::DistributeSenderKeys {
        channel_id: id,
        keys: vec![(out_id, 2, vec![1]), (bob_id, 2, vec![2])],
    })
    .await;
    settled(&mut ann).await;
    let got = bob
        .expect("TextKeyReceived", |m| {
            matches!(m, ServerMessage::TextKeyReceived { .. })
        })
        .await;
    assert!(
        matches!(&got, ServerMessage::TextKeyReceived { channel_id, from, account: Some(a), message_type: 2, ciphertext }
            if *channel_id == id && *from == ann_id && *a == ai.id && ciphertext == &[2]),
        "{got:?}"
    );
    let seen = drained(&mut out).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::TextKeyReceived { .. })),
        "{seen:?}"
    );

    // The writer's budget for each target is the one the single frame draws on
    {
        let mut a = state.sessions.get_mut(&ann_id).unwrap();
        a.key_relay_burst = 1.0;
        a.key_relay_rate.clear();
    }
    ann.send(&ClientMessage::DistributeSenderKeys {
        channel_id: id,
        keys: vec![(bob_id, 2, vec![3]), (bob_id, 2, vec![4])],
    })
    .await;
    settled(&mut ann).await;
    let seen = drained(&mut bob).await;
    let keys = seen
        .iter()
        .filter(|m| matches!(m, ServerMessage::TextKeyReceived { .. }))
        .count();
    assert_eq!(keys, 1, "{seen:?}");

    // Someone outside the channel hands nobody a key for it
    out.send(&ClientMessage::DistributeSenderKeys {
        channel_id: id,
        keys: vec![(bob_id, 2, vec![5])],
    })
    .await;
    settled(&mut out).await;
    assert!(!drained(&mut bob)
        .await
        .iter()
        .any(|m| matches!(m, ServerMessage::TextKeyReceived { .. })));
}

// ── The reader opens the session ─────────────────────────────────

#[tokio::test]
async fn open_sessions_ask_whole_followers_and_spend_the_writers_keys() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, wes_id) = connect_with_bundle(&state, "wes", test_bundle(12)).await;
    follow(&mut wes, &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    let (mut qua, qua_id) = connect_with_bundle(&state, "qua", test_bundle(1)).await;
    qua.send(&ClientMessage::JoinTextChannels {
        channels: vec![],
        quiet: vec![id],
    })
    .await;
    settled(&mut qua).await;
    let (mut out, out_id) = follower(&state, "out", &[]).await;
    wes.send(&ClientMessage::OpenSessions {
        channel_id: id,
        targets: vec![bob_id, qua_id, out_id, wes_id, 999_999],
    })
    .await;
    settled(&mut wes).await;
    let got = bob
        .expect("SessionAsked", |m| {
            matches!(m, ServerMessage::SessionAsked { .. })
        })
        .await;
    assert!(
        matches!(&got, ServerMessage::SessionAsked { channel_id, from, account: None, name, bundle }
            if *channel_id == id && *from == wes_id && name == "wes"
                && bundle.prekeys.len() == 1 && bundle.kyber_prekey.len() == MAX_KEM_KEY_BYTES),
        "{got:?}"
    );
    for c in [&mut qua, &mut out, &mut wes] {
        let seen = drained(c).await;
        assert!(
            !seen
                .iter()
                .any(|m| matches!(m, ServerMessage::SessionAsked { .. })),
            "{seen:?}"
        );
    }
    let pool = |state: &ServerState| {
        state
            .sessions
            .get(&wes_id)
            .unwrap()
            .bundle
            .as_ref()
            .unwrap()
            .prekeys
            .len()
    };
    assert_eq!(pool(&state), 11, "one key for the one asked");

    // The pool's low mark says so once, and past the pool a bundle carries none
    for _ in 0..12 {
        wes.send(&ClientMessage::OpenSessions {
            channel_id: id,
            targets: vec![bob_id],
        })
        .await;
    }
    let seen = drained(&mut wes).await;
    let low = seen
        .iter()
        .filter(|m| matches!(m, ServerMessage::PreKeysLow { .. }))
        .count();
    assert_eq!((low, pool(&state)), (1, 0), "{seen:?}");
    let seen = drained(&mut bob).await;
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::SessionAsked { bundle, .. } if bundle.prekeys.is_empty())
        ),
        "{seen:?}"
    );
}

#[tokio::test]
async fn open_sessions_stop_at_the_writers_budget() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, wes_id) = follower(&state, "wes", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    let (mut cat, cat_id) = follower(&state, "cat", &[id]).await;
    state.sessions.get_mut(&wes_id).unwrap().prekey_bundle_rate = RateLimiter::new(1.0, 0.0);
    wes.send(&ClientMessage::OpenSessions {
        channel_id: id,
        targets: vec![bob_id, cat_id],
    })
    .await;
    settled(&mut wes).await;
    let asked = |seen: &[ServerMessage]| {
        seen.iter()
            .filter(|m| matches!(m, ServerMessage::SessionAsked { .. }))
            .count()
    };
    assert_eq!(
        asked(&drained(&mut bob).await) + asked(&drained(&mut cat).await),
        1
    );
    let left = state
        .sessions
        .get(&wes_id)
        .unwrap()
        .bundle
        .as_ref()
        .unwrap()
        .prekeys
        .len();
    assert_eq!(left, 19, "no key for whoever was not asked");
}

/// After a key job the next reader gets the new keys, so that a thief of the writer's
/// memory opens no wrap from before them.
#[tokio::test]
async fn renewed_session_keys_go_in_the_next_bundle() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, wes_id) = follower(&state, "wes", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    let renew = |id: u32, key_len: usize| ClientMessage::RenewSessionKeys {
        signed_prekey_id: id,
        signed_prekey: vec![1; 33],
        signed_prekey_signature: vec![2; 64],
        kyber_prekey_id: id,
        kyber_prekey: vec![3; key_len],
        kyber_prekey_signature: vec![4; 64],
    };
    wes.send(&renew(9, MAX_KEM_KEY_BYTES)).await;
    settled(&mut wes).await;
    // One too long for a frame's room goes unstored, as a bundle would at the door
    wes.send(&renew(10, MAX_KEM_KEY_BYTES + 1)).await;
    settled(&mut wes).await;
    wes.send(&ClientMessage::OpenSessions {
        channel_id: id,
        targets: vec![bob_id],
    })
    .await;
    let got = bob
        .expect("SessionAsked", |m| {
            matches!(m, ServerMessage::SessionAsked { .. })
        })
        .await;
    let ServerMessage::SessionAsked { bundle, .. } = got else {
        unreachable!()
    };
    assert_eq!((bundle.signed_prekey_id, bundle.kyber_prekey_id), (9, 9));
    assert_eq!(bundle.kyber_prekey, vec![3; MAX_KEM_KEY_BYTES]);
    assert_eq!(bundle.signed_prekey_signature, vec![2; 64]);
    // The refused one changed nothing
    let held = state
        .sessions
        .get(&wes_id)
        .unwrap()
        .bundle
        .as_ref()
        .unwrap()
        .kyber_prekey_id;
    assert_eq!(held, 9);
}

/// A hello is someone making the writer run a handshake: only as asked, and only once.
#[tokio::test]
async fn a_hello_goes_only_for_an_asked_pair_and_only_once() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, wes_id) = follower(&state, "wes", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    let hello = ClientMessage::SessionHello {
        to: wes_id,
        message_type: 3,
        ciphertext: vec![7],
    };
    let hellos = |seen: &[ServerMessage]| {
        seen.iter()
            .filter(|m| matches!(m, ServerMessage::SessionHello { .. }))
            .count()
    };
    bob.send(&hello).await;
    settled(&mut bob).await;
    assert_eq!(hellos(&drained(&mut wes).await), 0, "nobody asked");

    wes.send(&ClientMessage::OpenSessions {
        channel_id: id,
        targets: vec![bob_id],
    })
    .await;
    bob.expect("SessionAsked", |m| {
        matches!(m, ServerMessage::SessionAsked { .. })
    })
    .await;
    bob.send(&hello).await;
    let got = wes
        .expect("SessionHello", |m| {
            matches!(m, ServerMessage::SessionHello { .. })
        })
        .await;
    assert!(
        matches!(&got, ServerMessage::SessionHello { from, message_type: 3, ciphertext }
            if *from == bob_id && ciphertext == &[7]),
        "{got:?}"
    );
    bob.send(&hello).await;
    settled(&mut bob).await;
    assert_eq!(hellos(&drained(&mut wes).await), 0, "used up");
}

/// A departed writer's ask stays (ids are never reused, so it can answer nobody) and is
/// not swept at its disconnect, which walked every session; the set is bounded instead.
#[tokio::test]
async fn a_readers_asked_set_stays_bounded() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, wes_id) = follower(&state, "wes", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    state
        .sessions
        .get_mut(&bob_id)
        .unwrap()
        .session_asked
        .extend(1_000_000..1_000_000 + crate::state::MAX_ASKED as UserId);
    wes.send(&ClientMessage::OpenSessions {
        channel_id: id,
        targets: vec![bob_id],
    })
    .await;
    bob.expect("SessionAsked", |m| {
        matches!(m, ServerMessage::SessionAsked { .. })
    })
    .await;
    let asked = state.sessions.get(&bob_id).unwrap().session_asked.clone();
    assert_eq!(asked, [wes_id].into(), "full, so emptied first");
}

/// Keys go out behind the post that started slow mode's clock, and reading is not posting.
#[tokio::test]
async fn opening_passes_after_a_post_under_slow_mode_and_for_a_reader_who_may_not_post() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .slow_mode_secs = 60;
    let (mut wes, wes_id) = follower(&state, "wes", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    state
        .sessions
        .get_mut(&bob_id)
        .unwrap()
        .listen_only
        .insert(id);
    check(&mut wes, id, false).await;
    post(&mut wes, id, vec![1]).await;
    // A listener reads as anyone does
    assert_eq!(posts(&drained(&mut bob).await), 1);
    for _ in 0..2 {
        wes.send(&ClientMessage::OpenSessions {
            channel_id: id,
            targets: vec![bob_id],
        })
        .await;
        bob.expect("SessionAsked", |m| {
            matches!(m, ServerMessage::SessionAsked { .. })
        })
        .await;
    }
    assert_eq!(state.post_marks.len(), 1, "keys start no clock");
    bob.send(&ClientMessage::SessionHello {
        to: wes_id,
        message_type: 3,
        ciphertext: vec![7],
    })
    .await;
    wes.expect("SessionHello", |m| {
        matches!(m, ServerMessage::SessionHello { .. })
    })
    .await;

    // A writer who may not post asks nobody
    state
        .sessions
        .get_mut(&wes_id)
        .unwrap()
        .listen_only
        .insert(id);
    wes.send(&ClientMessage::OpenSessions {
        channel_id: id,
        targets: vec![bob_id],
    })
    .await;
    let seen = drained(&mut wes).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::ChannelError { .. })),
        "{seen:?}"
    );
    assert!(!drained(&mut bob)
        .await
        .iter()
        .any(|m| matches!(m, ServerMessage::SessionAsked { .. })));
}

#[tokio::test]
async fn a_listener_is_keyed_and_reads_as_anyone_does() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, _) = follower(&state, "wes", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    state
        .sessions
        .get_mut(&bob_id)
        .unwrap()
        .listen_only
        .insert(id);
    assert_eq!(check(&mut wes, id, false).await, [bob_id]);
    post(&mut wes, id, vec![1]).await;
    assert_eq!(posts(&drained(&mut bob).await), 1);
}

/// The gate's bit and `listen_only` ride in the answer: no toast off screen.
#[tokio::test]
async fn listen_only_rides_in_the_answer_with_no_frame_of_its_own() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "leads", None, &[]).await;
    let id = text_channel(&state, "lobby").await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .gate
        .speakers = vec!["leads".into()];
    let (mut bob, bi) = register(&state, "bob").await;
    bob.send(&ClientMessage::JoinTextChannels {
        channels: vec![id],
        quiet: vec![],
    })
    .await;
    let seen = drained(&mut bob).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::TextJoined { joined, .. }
            if joined.len() == 1 && joined[0].1 && !joined[0].2)),
        "{seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::ListenOnly { .. })),
        "{seen:?}"
    );
    assert!(state
        .sessions
        .get(&sid_of_account(&state, bi.id))
        .unwrap()
        .listen_only
        .contains(&id));
}

#[tokio::test]
async fn a_missing_key_is_asked_for_between_members_only() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, wes_id) = follower(&state, "wes", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    let (mut out, _) = follower(&state, "out", &[]).await;
    bob.send(&ClientMessage::KeyWanted {
        channel_id: id,
        from: wes_id,
        reset: true,
    })
    .await;
    let got = wes
        .expect("KeyWanted", |m| {
            matches!(m, ServerMessage::KeyWanted { .. })
        })
        .await;
    assert!(
        matches!(&got, ServerMessage::KeyWanted { channel_id, from, reset: true }
            if *channel_id == id && *from == bob_id),
        "{got:?}"
    );
    out.send(&ClientMessage::KeyWanted {
        channel_id: id,
        from: wes_id,
        reset: false,
    })
    .await;
    settled(&mut out).await;
    assert!(!drained(&mut wes)
        .await
        .iter()
        .any(|m| matches!(m, ServerMessage::KeyWanted { .. })));
}

/// Quiet is no post and no key, on the connection it is there to spare.
#[tokio::test]
async fn a_quiet_member_is_sent_no_key_and_no_ask_for_one() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, _) = follower(&state, "wes", &[id]).await;
    let (mut qua, qua_id) = follower(&state, "qua", &[id]).await;
    let (mut bob, _) = follower(&state, "bob", &[id]).await;
    let key = ClientMessage::DistributeSenderKeys {
        channel_id: id,
        keys: vec![(qua_id, 1, vec![9])],
    };
    let ask = ClientMessage::KeyWanted {
        channel_id: id,
        from: qua_id,
        reset: false,
    };
    let keyed = |seen: &[ServerMessage]| {
        seen.iter()
            .filter(|m| {
                matches!(
                    m,
                    ServerMessage::TextKeyReceived { .. } | ServerMessage::KeyWanted { .. }
                )
            })
            .count()
    };
    wes.send(&key).await;
    settled(&mut wes).await;
    bob.send(&ask).await;
    settled(&mut bob).await;
    assert_eq!(keyed(&drained(&mut qua).await), 2, "whole: both come");

    qua.send(&ClientMessage::SetQuiet {
        channels: vec![id],
        quiet: true,
    })
    .await;
    drained(&mut qua).await;
    wes.send(&key).await;
    settled(&mut wes).await;
    bob.send(&ask).await;
    settled(&mut bob).await;
    assert_eq!(keyed(&drained(&mut qua).await), 0, "quiet: neither");

    qua.send(&ClientMessage::SetQuiet {
        channels: vec![id],
        quiet: false,
    })
    .await;
    drained(&mut qua).await;
    bob.send(&ask).await;
    settled(&mut bob).await;
    assert_eq!(keyed(&drained(&mut qua).await), 1, "whole again");
}

/// One frame names some 60,000 ids, and each went through the map's write lock, which
/// every room's voice queues behind.
#[tokio::test]
async fn a_list_naming_one_channel_over_and_over_is_one_row() {
    let state = admin_state();
    let (one, two) = (
        text_channel(&state, "one").await,
        text_channel(&state, "two").await,
    );
    let (mut ann, ann_id) = connect_with_bundle(&state, "ann", test_bundle(1)).await;
    ann.send(&ClientMessage::JoinTextChannels {
        channels: vec![one; 30_000],
        quiet: vec![two; 30_000],
    })
    .await;
    let seen = drained(&mut ann).await;
    let rows: Vec<ChannelId> = seen
        .iter()
        .flat_map(|m| match m {
            ServerMessage::TextJoined { joined, .. } => {
                joined.iter().map(|r| r.0).collect::<Vec<_>>()
            }
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(rows, [one, two]);
    {
        let channels = state.channels.read().await;
        assert!(channels[&one].follow.joined.contains_key(&ann_id));
        assert!(channels[&two].follow.quiet.contains_key(&ann_id));
    }
    // Named both ways, the later word holds, as it did
    ann.send(&ClientMessage::JoinTextChannels {
        channels: vec![one],
        quiet: vec![one],
    })
    .await;
    drained(&mut ann).await;
    assert!(state.channels.read().await[&one]
        .follow
        .quiet
        .contains_key(&ann_id));
    // Going whole
    ann.send(&ClientMessage::SetQuiet {
        channels: vec![one; 60_000],
        quiet: false,
    })
    .await;
    let seen = drained(&mut ann).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::TextJoined { joined, .. } if joined.len() == 1)),
        "{seen:?}"
    );
}

/// What is not a text channel they could follow is refused on the read lock alone: a long
/// list of made-up ids takes nothing from anyone's voice.
#[tokio::test]
async fn a_list_of_nothing_real_never_asks_for_the_write_lock() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut ann, ann_id) = connect_with_bundle(&state, "ann", test_bundle(1)).await;
    let tx = state.sessions.get(&ann_id).unwrap().control_tx.clone();
    let made_up: Vec<ChannelId> = (100_000..120_000).collect();
    // A write lock asked for here would wait forever: any limit finds that
    let soon = HANG;
    {
        // Open to readers, and shut to a writer until it goes
        let _read = state.channels.read().await;
        tokio::time::timeout(soon, state.follow_text_channels(ann_id, &made_up, &[], &tx))
            .await
            .expect("no write lock for that");
        tokio::time::timeout(soon, state.set_quiet(ann_id, &made_up, false, &tx))
            .await
            .expect("no write lock for that");
        // Not following it is the same to `set_quiet`
        tokio::time::timeout(soon, state.set_quiet(ann_id, &[id], false, &tx))
            .await
            .expect("no write lock for that");
    }
    let seen = drained(&mut ann).await;
    let refused: usize = seen
        .iter()
        .map(|m| match m {
            ServerMessage::TextJoined { joined, refused } => {
                assert!(joined.is_empty());
                refused.len()
            }
            _ => 0,
        })
        .sum();
    assert_eq!(
        refused,
        2 * made_up.len() + 1,
        "each answered, as a refusal"
    );
}

/// Each answer builds and sorts the whole list and can be megabytes.
#[tokio::test]
async fn lists_asked_for_too_fast_get_no_answer() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut ann, ann_id) = follower(&state, "ann", &[id]).await;
    let list = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::ChannelUsers { .. } | ServerMessage::ChannelPage { .. }
        )
    };
    ann.send(&ClientMessage::RequestChannelUsers { channel_id: id })
        .await;
    ann.send(&ClientMessage::RequestChannelPage {
        channel_id: id,
        after: 0,
    })
    .await;
    assert_eq!(
        drained(&mut ann).await.iter().filter(|m| list(m)).count(),
        2
    );
    {
        let mut session = state.sessions.get_mut(&ann_id).unwrap();
        while session.roster_rate.try_consume() {}
    }
    ann.send(&ClientMessage::RequestChannelUsers { channel_id: id })
        .await;
    ann.send(&ClientMessage::RequestChannelPage {
        channel_id: id,
        after: 0,
    })
    .await;
    assert_eq!(
        drained(&mut ann).await.iter().filter(|m| list(m)).count(),
        0
    );
}

// ── Quiet ────────────────────────────────────────────────────────

#[tokio::test]
async fn a_quiet_member_gets_no_post_and_is_owed_no_key() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, _) = follower(&state, "wes", &[id]).await;
    let (mut qua, qua_id) = connect_with_bundle(&state, "qua", test_bundle(1)).await;
    qua.send(&ClientMessage::JoinTextChannels {
        channels: vec![],
        quiet: vec![id],
    })
    .await;
    let seen = drained(&mut qua).await;
    assert!(
        seen.iter().any(|m| matches!(m, ServerMessage::TextJoined { joined, .. } if joined.len() == 1 && joined[0].0 == id)),
        "{seen:?}"
    );
    assert!(
        state.channels.read().await[&id].members.contains(&qua_id),
        "still a member"
    );
    assert!(check(&mut wes, id, true).await.is_empty());
    post(&mut wes, id, vec![1]).await;
    assert_eq!(posts(&drained(&mut qua).await), 0);

    // Going whole: answered, and owed at the next check
    qua.send(&ClientMessage::SetQuiet {
        channels: vec![id],
        quiet: false,
    })
    .await;
    let seen = drained(&mut qua).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::TextJoined { joined, .. } if joined.len() == 1)),
        "{seen:?}"
    );
    assert_eq!(check(&mut wes, id, false).await, [qua_id]);
    post(&mut wes, id, vec![2]).await;
    assert_eq!(posts(&drained(&mut qua).await), 1);
    // And no longer marks: the news came as the post
    crate::session::send_marks(&state, 1).await;
    assert!(!drained(&mut qua)
        .await
        .iter()
        .any(|m| matches!(m, ServerMessage::ChannelMarks { .. })));
}

/// A phone moving to mobile data must not make every writer rotate. A writer who keyed
/// them holds on to that across quiet and back, so what they do next still reaches it.
#[tokio::test]
async fn going_quiet_is_no_exit_and_a_kick_still_reaches_who_keyed_them() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let (mut wes, _) = follower(&state, "wes", &[id]).await;
    let (mut qua, qua_id) = follower(&state, "qua", &[id]).await;
    assert_eq!(check(&mut wes, id, false).await, [qua_id]);

    let set = |quiet| ClientMessage::SetQuiet {
        channels: vec![id],
        quiet,
    };
    qua.send(&set(true)).await;
    settled(&mut qua).await;
    crate::session::send_exits(&state);
    assert!(exits(&drained(&mut wes).await).is_empty());

    // Whole again, with a later stamp than the writer's: their first still counts
    qua.send(&set(false)).await;
    settled(&mut qua).await;
    evict(&state, id, qua_id).await;
    crate::session::send_exits(&state);
    assert_eq!(exits(&drained(&mut wes).await), [vec![id]]);

    // Quiet from the start: no writer keyed them, and nobody rotates for them
    let (mut who, who_id) = connect_with_bundle(&state, "who", test_bundle(1)).await;
    who.send(&ClientMessage::JoinTextChannels {
        channels: vec![],
        quiet: vec![id],
    })
    .await;
    settled(&mut who).await;
    evict(&state, id, who_id).await;
    crate::session::send_exits(&state);
    assert!(exits(&drained(&mut wes).await).is_empty());
}

#[tokio::test]
async fn quiet_changes_nothing_when_empty_and_a_stranger_sets_nothing() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let other = text_channel(&state, "other").await;
    let (mut ann, ann_id) = follower(&state, "ann", &[id]).await;
    ann.send(&ClientMessage::SetQuiet {
        channels: vec![],
        quiet: true,
    })
    .await;
    settled(&mut ann).await;
    assert!(state.channels.read().await[&id]
        .follow
        .joined
        .contains_key(&ann_id));

    // Not a channel they follow: nothing, and one answer if it was to go whole
    for quiet in [true, false] {
        ann.send(&ClientMessage::SetQuiet {
            channels: vec![other],
            quiet,
        })
        .await;
        let seen = drained(&mut ann).await;
        assert_eq!(
            seen.iter().any(
                |m| matches!(m, ServerMessage::TextJoined { refused, .. } if refused == &[other])
            ),
            !quiet,
            "{seen:?}"
        );
    }
    let channels = state.channels.read().await;
    assert!(!channels[&other].follow.holds(ann_id));
    assert!(!channels[&other].members.contains(&ann_id));
}

#[tokio::test]
async fn marks_reach_quiet_members_for_channels_with_news_only() {
    let state = admin_state();
    let news = text_channel(&state, "news").await;
    let silent = text_channel(&state, "silent").await;
    let (mut wes, _) = follower(&state, "wes", &[news, silent]).await;
    let (mut qua, _) = connect_with_bundle(&state, "qua", test_bundle(1)).await;
    qua.send(&ClientMessage::JoinTextChannels {
        channels: vec![],
        quiet: vec![news, silent],
    })
    .await;
    settled(&mut qua).await;
    check(&mut wes, news, false).await;
    post(&mut wes, news, vec![1]).await;

    let since = crate::session::send_marks(&state, 1).await;
    let seen = drained(&mut qua).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::ChannelMarks { marks }
            if marks.len() == 1 && marks[0].0 == news && marks[0].1 > 0)),
        "{seen:?}"
    );
    assert!(
        !drained(&mut wes)
            .await
            .iter()
            .any(|m| matches!(m, ServerMessage::ChannelMarks { .. })),
        "whoever is whole gets the post"
    );
    // Nothing new, nothing said
    tokio::time::sleep(Duration::from_millis(2)).await;
    let later = crate::session::send_marks(&state, since + 1).await;
    assert!(later >= since);
    assert!(!drained(&mut qua)
        .await
        .iter()
        .any(|m| matches!(m, ServerMessage::ChannelMarks { .. })));
}

// ── Who is gone ──────────────────────────────────────────────────

/// Dana's device answers sealed asks by its last list: this is what stops it answering
/// someone taken out since. The relay cannot check those for it, it does not see them.
#[tokio::test]
async fn an_eviction_says_evicted_keeps_no_mark_and_tells_the_channel() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let id = text_channel(&state, "mods").await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .gate
        .groups = vec!["crew".into()];
    let (mut dana, di) = register(&state, "dana").await;
    let (mut wes, wi) = register(&state, "wes").await;
    give(&state, di.id, "crew", true).await;
    give(&state, wi.id, "crew", true).await;
    follow(&mut dana, &[id]).await;
    follow(&mut wes, &[id]).await;
    let dana_id = sid_of_account(&state, di.id);
    check(&mut wes, id, false).await;
    drained(&mut dana).await;

    give(&state, di.id, "crew", false).await;
    let seen = drained(&mut dana).await;
    assert!(
        seen.iter()
            .any(|m| matches!(m, ServerMessage::Evicted { channel_id, .. } if *channel_id == id)),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::ChannelDeleted { channel_id } if *channel_id == id)
        ),
        "{seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::Kicked { .. })),
        "{seen:?}"
    );
    // Named, and its log given up, by the list the app still holds: the new one comes last
    let put_out = seen
        .iter()
        .position(|m| matches!(m, ServerMessage::UserLeft { channel_id, .. } if *channel_id == id))
        .unwrap();
    let list = seen
        .iter()
        .position(|m| matches!(m, ServerMessage::ChannelList { .. }))
        .unwrap();
    assert!(put_out < list, "{seen:?}");
    crate::session::send_exits(&state);
    let seen = drained(&mut wes).await;
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::MemberGone { channel_id, user_id }
            if *channel_id == id && *user_id == dana_id)
        ),
        "{seen:?}"
    );
    assert_eq!(exits(&seen), [vec![id]]);
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::UserLeft { .. })),
        "{seen:?}"
    );
}

#[tokio::test]
async fn a_kick_from_a_hand_joined_channel_tells_its_followers_and_an_open_one_does_not() {
    let state = admin_state();
    let open = text_channel(&state, "open").await;
    let by_hand = text_channel(&state, "by hand").await;
    state
        .channels
        .write()
        .await
        .get_mut(&by_hand)
        .unwrap()
        .info
        .auto_join = false;
    let (mut boss, boss_id) = follower(&state, "boss", &[open, by_hand]).await;
    boss.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    settled(&mut boss).await;
    let (mut tom, tom_id) = follower(&state, "tom", &[open, by_hand]).await;
    for channel_id in [open, by_hand] {
        boss.send(&ClientMessage::KickUser {
            channel_id,
            user_id: tom_id,
        })
        .await;
        tom.expect(
            "Kicked",
            |m| matches!(m, ServerMessage::Kicked { channel_id: c, .. } if *c == channel_id),
        )
        .await;
    }
    let gone: Vec<_> = drained(&mut boss)
        .await
        .iter()
        .filter_map(|m| match m {
            ServerMessage::MemberGone {
                channel_id,
                user_id,
            } => Some((*channel_id, *user_id)),
            _ => None,
        })
        .collect();
    assert_eq!(gone, [(by_hand, tom_id)]);
    assert!(state.channels.read().await[&by_hand].follow.holds(boss_id));
    assert!(!state.channels.read().await[&by_hand].follow.holds(tom_id));
}

/// `gated` is what makes an app draw a page rather than who is online.
#[tokio::test]
async fn a_gate_that_comes_or_goes_is_told_to_those_who_stay() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let (mut ann, ai, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "crew", true).await;
    give(&state, ai.id, "crew", true).await;
    let id = text_channel(&state, "lobby").await;
    follow(&mut bob, &[id]).await;
    drained(&mut bob).await;
    let gate = |groups: Vec<String>| {
        admin_op(
            AdminOp::GateSet {
                channel_id: id,
                gate: ChannelGate {
                    groups,
                    speakers: Vec::new(),
                },
            },
            None,
        )
    };
    for (groups, is_gated) in [(vec!["crew".to_string()], true), (vec![], false)] {
        ann.send(&gate(groups)).await;
        ann.expect("Gate", admin_answer).await;
        let seen = drained(&mut bob).await;
        assert!(
            seen.iter()
                .any(|m| matches!(m, ServerMessage::TextJoined { joined, .. }
                if joined.len() == 1 && joined[0].0 == id && joined[0].2 == is_gated)),
            "{seen:?}"
        );
    }
}

/// An undo takes 300 channels at 2000 people: one `ChannelDeleted`, with no mark and no
/// toast, and a channel regained later is simply followed again.
#[tokio::test]
async fn a_channel_that_goes_sends_its_followers_only_that() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (mut kim, ki) = register(&state, "kim").await;
    let (mut bob, _) = register(&state, "bob").await;
    let sid = sid_of_account(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let id = crate::layout::channel_save(&state, sid, None, "going", "", true, false, None, None)
        .await
        .unwrap();
    follow(&mut bob, &[id]).await;
    follow(&mut kim, &[id]).await;
    drained(&mut bob).await;
    crate::layout::channel_delete(&state, sid, id)
        .await
        .unwrap();
    assert!(!state.channels.read().await.contains_key(&id));
    let seen = drained(&mut bob).await;
    assert!(
        seen.iter().any(
            |m| matches!(m, ServerMessage::ChannelDeleted { channel_id } if *channel_id == id)
        ),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|m| matches!(
            m,
            ServerMessage::Kicked { .. }
                | ServerMessage::Evicted { .. }
                | ServerMessage::UserLeft { .. }
                | ServerMessage::MemberGone { .. }
        )),
        "{seen:?}"
    );
}

/// A limiter keeps the burst it was made with, so a channel made now must reach it.
#[tokio::test]
async fn a_channel_made_now_is_paid_for_on_a_session_already_here() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    let (_kim, ki) = register(&state, "kim").await;
    let sid = sid_of_account(&state, ki.id);
    grant(&state, sid, &["voipc:channels"]);
    let (burst, had) = {
        let mut s = state.sessions.get_mut(&sid).unwrap();
        s.may_relay_key_to(12345);
        (s.key_relay_burst, s.key_relay_rate.len())
    };
    assert_eq!(had, 1);
    crate::layout::channel_save(&state, sid, None, "new", "", true, false, None, None)
        .await
        .unwrap();
    let s = state.sessions.get(&sid).unwrap();
    assert_eq!(s.key_relay_burst, burst + 1.0);
    assert!(s.key_relay_rate.is_empty());
}

// ── Lists ────────────────────────────────────────────────────────

/// Walks every page a channel gives, returning who it listed and the frames it took.
async fn walk(c: &mut Client, channel_id: ChannelId) -> (Vec<UserId>, usize, u32) {
    let (mut seen, mut after, mut frames) = (Vec::new(), 0, 0);
    loop {
        c.send(&ClientMessage::RequestChannelPage { channel_id, after })
            .await;
        let page = c
            .expect("ChannelPage", |m| {
                matches!(m, ServerMessage::ChannelPage { channel_id: id, .. } if *id == channel_id)
            })
            .await;
        let ServerMessage::ChannelPage {
            ids,
            rows,
            next,
            total,
            ..
        } = page
        else {
            unreachable!()
        };
        frames += 1;
        seen.extend(ids);
        seen.extend(rows.iter().map(|r| r.user_id));
        if next == 0 {
            seen.sort_unstable();
            return (seen, frames, total);
        }
        assert!(next > after, "a page moves on");
        after = next;
    }
}

#[tokio::test]
async fn a_page_walks_two_thousand_members() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    let hidden = 1_000_000;
    put_in_channel(&state, hidden, &[]).await;
    state
        .channels
        .write()
        .await
        .get_mut(&hidden)
        .unwrap()
        .info
        .hide_members = true;
    let (mut ann, ann_id) = follower(&state, "ann", &[id]).await;
    let mut everyone = vec![ann_id];
    for i in 0..2000 {
        let (uid, _) = add_user(&state, &format!("someone-rather-long-{i}"));
        everyone.push(uid);
        state.sessions.get_mut(&uid).unwrap().channel_id = hidden;
    }
    {
        let mut channels = state.channels.write().await;
        let c = channels.get_mut(&id).unwrap();
        c.members.extend(everyone.iter().copied());
    }
    everyone.sort_unstable();
    let (seen, frames, total) = walk(&mut ann, id).await;
    assert_eq!(seen, everyone);
    assert!(frames >= 2, "{frames}");
    assert_eq!(total, 2001);

    // Bare ids in one page, once a public room's list names them
    let room = 2_000_000;
    put_in_channel(&state, room, &[]).await;
    for uid in &everyone {
        state.sessions.get_mut(uid).unwrap().channel_id = room;
    }
    let (seen, frames, _) = walk(&mut ann, id).await;
    assert_eq!((seen, frames), (everyone.clone(), 1));
    // The lobby's is none since 25: rows again
    for uid in &everyone {
        state.sessions.get_mut(uid).unwrap().channel_id = 0;
    }
    let (seen, frames, _) = walk(&mut ann, id).await;
    assert_eq!(seen, everyone);
    assert!(frames >= 2, "{frames}");
}

/// Since 25 General's list is one's own row: its people come a page at a time, sections
/// and then A-Z, from where the last page ended, and a prefix finds names.
#[tokio::test]
async fn generals_list_is_ones_own_row_and_its_pages_walk_everyone_in_order() {
    let state = Arc::new(ServerState::new(
        &ServerConfig {
            max_users: 4000,
            ..ServerConfig::default()
        },
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut everyone = Vec::new();
    for i in 0..2000 {
        let (uid, _) = add_user(&state, &format!("someone-rather-long-{i}"));
        everyone.push(uid);
    }
    let pairs: Vec<_> = everyone.iter().map(|u| (*u, *u)).collect();
    put_in_channel(&state, 0, &pairs).await;
    let mut ann = connect(&state, "ann", lo).await;
    let first = ann
        .expect("UserList", |m| {
            matches!(m, ServerMessage::UserList { channel_id: 0, .. })
        })
        .await;
    let ServerMessage::UserList { users, .. } = first else {
        unreachable!()
    };
    assert_eq!(
        users
            .iter()
            .map(|u| u.username.as_str())
            .collect::<Vec<_>>(),
        ["ann"]
    );
    assert!(!drained(&mut ann)
        .await
        .iter()
        .any(|m| matches!(m, ServerMessage::ChannelPage { channel_id: 0, .. })));

    let (names, frames, total) = walk_lobby(&mut ann, "").await;
    assert_eq!((names.len(), total), (2001, 2001));
    assert!(frames >= 2, "{frames}");
    let mut sorted = names.clone();
    sorted.sort_unstable_by_key(|n| n.to_lowercase());
    assert_eq!(names, sorted, "A-Z across pages");

    let (found, _, total) = walk_lobby(&mut ann, "SOMEONE-rather-long-19").await;
    assert_eq!((found.len(), total), (111, 111), "19, 190-199, 1900-1999");
    // Nor is it asked the old way
    ann.send(&ClientMessage::RequestChannelPage {
        channel_id: 0,
        after: 0,
    })
    .await;
    let page = ann
        .expect("ChannelPage", |m| {
            matches!(m, ServerMessage::ChannelPage { .. })
        })
        .await;
    assert!(matches!(page, ServerMessage::ChannelPage { total: 0, .. }));
}

/// Every name a lobby walk gives, the frames it took and the total it said.
async fn walk_lobby(c: &mut Client, prefix: &str) -> (Vec<String>, usize, u32) {
    let (mut names, mut after, mut frames) = (Vec::new(), None, 0);
    loop {
        c.send(&ClientMessage::RequestLobbyPage {
            after: after.clone(),
            prefix: prefix.into(),
        })
        .await;
        let ServerMessage::LobbyPage {
            rows,
            next,
            total: t,
            ..
        } = c
            .expect("LobbyPage", |m| {
                matches!(m, ServerMessage::LobbyPage { .. })
            })
            .await
        else {
            unreachable!()
        };
        frames += 1;
        names.extend(rows.into_iter().map(|r| r.username));
        match next {
            Some(n) => after = Some(n),
            None => return (names, frames, t),
        }
    }
}

/// Anyone outside gets the same empty page as for a channel that is not there.
#[tokio::test]
async fn hide_members_refuses_the_page_to_an_outsider() {
    let state = admin_state();
    let id = text_channel(&state, "lobby").await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .info
        .hide_members = true;
    let (mut ann, ann_id) = follower(&state, "ann", &[id]).await;
    let (mut out, _) = follower(&state, "out", &[]).await;
    let (seen, _, total) = walk(&mut ann, id).await;
    assert_eq!((seen, total), (vec![ann_id], 1), "a member sees it");
    let (seen, _, total) = walk(&mut out, id).await;
    assert_eq!((seen, total), (vec![], 0));
    let (seen, _, total) = walk(&mut out, 999_999).await;
    assert_eq!((seen, total), (vec![], 0), "the same as nothing there");
}

#[tokio::test]
async fn a_gated_page_is_for_who_passes_the_gate() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "crew", None, &[]).await;
    let id = text_channel(&state, "mods").await;
    state
        .channels
        .write()
        .await
        .get_mut(&id)
        .unwrap()
        .gate
        .groups = vec!["crew".into()];
    let (mut bob, bi) = register(&state, "bob").await;
    let (mut cat, _) = register(&state, "cat").await;
    give(&state, bi.id, "crew", true).await;
    follow(&mut bob, &[id]).await;
    let (seen, _, _) = walk(&mut bob, id).await;
    assert_eq!(seen.len(), 1);
    let (seen, _, total) = walk(&mut cat, id).await;
    assert_eq!((seen, total), (vec![], 0));
}

#[tokio::test]
async fn a_list_too_long_for_one_frame_arrives_whole() {
    let state = admin_state();
    let mut ids = Vec::new();
    for i in 0..1500 {
        let long = format!("a channel with quite a long name here, number {i}");
        ids.push(text_channel(&state, &long).await);
    }
    let (mut ann, _) = follower(&state, "ann", &[]).await;
    ann.send(&ClientMessage::RequestChannelList).await;
    let seen = drained(&mut ann).await;
    let mut got = Vec::new();
    let (mut more, mut ended) = (0, false);
    for m in &seen {
        match m {
            ServerMessage::ChannelList { .. } => {
                panic!("a `ChannelList` is a whole list, and a reconnect goes by it")
            }
            ServerMessage::ChannelListMore { channels, more: m } => {
                assert!(!ended, "more said after the end");
                more += 1;
                ended = !*m;
                got.extend(channels.iter().map(|c| c.channel_id));
            }
            _ => {}
        }
    }
    assert!(more >= 2 && ended, "{more} {ended}");
    for id in ids {
        assert_eq!(got.iter().filter(|g| **g == id).count(), 1);
    }
}

/// Who keys, opens and pages what says what a person looks at: it goes in no log.
#[tokio::test]
async fn pages_and_handoffs_reach_no_log() {
    use std::io::Write;
    use tracing_subscriber::fmt::MakeWriter;
    #[derive(Clone, Default)]
    struct Lines(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Lines {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Lines {
        type Writer = Lines;
        fn make_writer(&'a self) -> Lines {
            self.clone()
        }
    }
    let lines = Lines::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(lines.clone())
        .finish();
    let _on = tracing::subscriber::set_default(subscriber);

    let state = admin_state();
    let id = text_channel(&state, "xyzzychannel").await;
    let (mut ann, _) = follower(&state, "ann", &[id]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[id]).await;
    ann.send(&ClientMessage::RequestChannelPage {
        channel_id: id,
        after: 0,
    })
    .await;
    check(&mut ann, id, false).await;
    ann.send(&ClientMessage::OpenSessions {
        channel_id: id,
        targets: vec![bob_id],
    })
    .await;
    bob.send(&ClientMessage::SendEncryptedDirectMessage {
        target_user_id: *state.username_to_session.get("ann").unwrap(),
        ciphertext: vec![1; 2048],
        message_type: 2,
    })
    .await;
    settled(&mut ann).await;
    settled(&mut bob).await;

    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    for word in [
        "xyzzychannel",
        "RequestChannelPage",
        "ChannelPage",
        "OpenSessions",
        "KeyCheck",
        "KeysOwed",
        "SendEncryptedDirectMessage",
        "EncryptedDirectChatMessage",
    ] {
        assert!(!text.contains(word), "{word} is in the log: {text}");
    }
    // The control: this is a log that hears things
    tracing::warn!("xyzzychannel");
    let text = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("xyzzychannel"));
}

/// A sealed hand-off is a direct message to the relay, with nothing to tell it apart but
/// its size, and the sender's copy of a big one no longer comes back.
#[tokio::test]
async fn a_handoff_on_a_text_channel_is_only_a_direct_message() {
    let state = admin_state();
    let (mut ann, ann_id) = follower(&state, "ann", &[]).await;
    let (mut bob, bob_id) = follower(&state, "bob", &[]).await;
    let dm = |target_user_id, size: usize| ClientMessage::SendEncryptedDirectMessage {
        target_user_id,
        ciphertext: vec![0; size],
        message_type: 2,
    };
    let copies = |seen: &[ServerMessage]| {
        seen.iter()
            .filter(|m| matches!(m, ServerMessage::EncryptedDirectChatMessage { .. }))
            .count()
    };
    ann.send(&dm(bob_id, 48 * 1024)).await;
    let got = bob
        .expect("the message", |m| {
            matches!(m, ServerMessage::EncryptedDirectChatMessage { .. })
        })
        .await;
    assert!(
        matches!(&got, ServerMessage::EncryptedDirectChatMessage { from_user_id, to_user_id, ciphertext, .. }
            if *from_user_id == ann_id && *to_user_id == bob_id && ciphertext.len() == 48 * 1024),
        "{got:?}"
    );
    assert_eq!(copies(&drained(&mut ann).await), 0, "no echo of an answer");

    // The control: an ordinary short one is echoed as ever
    ann.send(&dm(bob_id, 1024)).await;
    settled(&mut ann).await;
    let echoed = drained(&mut ann).await;
    assert_eq!(copies(&echoed), 0, "consumed by settled");
    ann.send(&dm(bob_id, 1024)).await;
    ann.expect("its echo", |m| {
        matches!(m, ServerMessage::EncryptedDirectChatMessage { from_user_id, .. } if *from_user_id == ann_id)
    })
    .await;
}
