//! Being in channels (`session/membership.rs`): who a roster names to whom.

use super::*;

/// G1's per-viewer sends go out while other tasks change sessions. They read the viewer from
/// the entry the loop holds rather than a second `sessions.get` inside `sessions.iter()`,
/// the re-entry DashMap warns of (not seen to hang here either way).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_anonymous_rooms_news_goes_out_while_sessions_change() {
    use crate::state::test_support::{add_user, make_state};
    let state = Arc::new(make_state());
    let ids: Vec<UserId> = (0..64)
        .map(|i| add_user(&state, &format!("u{i}")).0)
        .collect();
    let info = state
        .create_channel(
            "masks".into(),
            None,
            ProximityMode::Off,
            true,
            false,
            ids[0],
        )
        .await
        .unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writers: Vec<_> = (0..3)
        .map(|_| {
            let (state, ids, stop) = (state.clone(), ids.clone(), stop.clone());
            tokio::spawn(async move {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    for id in &ids {
                        if let Some(mut s) = state.sessions.get_mut(id) {
                            s.is_muted = !s.is_muted;
                        }
                    }
                    tokio::task::yield_now().await;
                }
            })
        })
        .collect();
    for _ in 0..200 {
        tokio::time::timeout(
            Duration::from_secs(5),
            crate::session::channel_updated(&state, info.clone()),
        )
        .await
        .expect("the update went out: no deadlock");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for w in writers {
        w.await.unwrap();
    }
}

/// G1: outside an anonymous room nobody learns who stands in it, and only its maker (and
/// admins) hear who made it: the creator's join right after `ChannelCreated` told everyone.
#[tokio::test]
async fn an_anonymous_rooms_maker_and_members_stay_unnamed_outside_it() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut owner = connect(&state, "owner", lo).await; // user 1
    let mut other = connect(&state, "other", lo).await; // user 2
    let mut third = connect(&state, "third", lo).await; // user 3
                                                        // One room each: one creation a moment per person
    for (maker, uid, name, anonymous) in [
        (&mut owner, 1, "masks", true),
        (&mut third, 3, "plain", false),
    ] {
        maker
            .send(&ClientMessage::CreateChannel {
                name: name.into(),
                password: None,
                proximity: ProximityMode::Off,
                anonymous,
                text: false,
            })
            .await;
        let created = |m: &ServerMessage| matches!(m, ServerMessage::ChannelCreated { channel } if channel.name == name);
        let ServerMessage::ChannelCreated { channel: mine } = maker
            .expect("its maker", |m| {
                created(m) || matches!(m, ServerMessage::ChannelError { .. })
            })
            .await
        else {
            panic!("{name}: refused")
        };
        assert_eq!(mine.created_by, Some(uid), "{name}: its maker is told");
        let ServerMessage::ChannelCreated { channel: theirs } =
            other.expect("everyone", created).await
        else {
            unreachable!()
        };
        let id = mine.channel_id;
        let ServerMessage::UserJoined { user } = other
            .expect(
                "the maker's join",
                |m| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == id),
            )
            .await
        else {
            unreachable!()
        };
        if anonymous {
            assert_eq!(theirs.created_by, None, "nobody else hears who made it");
            assert_eq!(user.user_id, 0, "nor who went in");
        } else {
            // The control: an ordinary room tells both, as ever
            assert_eq!(theirs.created_by, Some(uid));
            assert_eq!(user.user_id, uid);
        }
        // Asked outright, by either question: a row has the user id beside the pseudonym. No
        // answer rather than an empty one, which older apps show as nobody there
        other
            .send(&ClientMessage::RequestChannelUsers { channel_id: id })
            .await;
        other
            .send(&ClientMessage::RequestChannelPage {
                channel_id: id,
                after: 0,
            })
            .await;
        let stamp = u64::from(id);
        other.send(&ClientMessage::Ping { timestamp: stamp }).await;
        let mut told = (0, 0);
        loop {
            match other.next().await.expect("the connection stays") {
                ServerMessage::ChannelUsers { channel_id, users } if channel_id == id => {
                    told.0 = users.len()
                }
                ServerMessage::ChannelPage {
                    channel_id, total, ..
                } if channel_id == id => told.1 = total,
                ServerMessage::Pong { timestamp } if timestamp == stamp => break,
                m => assert!(
                    !matches!(
                        m,
                        ServerMessage::ChannelUsers { .. } | ServerMessage::ChannelPage { .. }
                    ),
                    "{m:?}"
                ),
            }
        }
        assert_eq!(told, if anonymous { (0, 0) } else { (1, 1) }, "{name}");
    }
}

/// `hide_members` and a password both mean "nobody outside learns who is
/// in here", and the roster query has always honoured that. The join and
/// leave broadcasts go to *every* session, because they double as the
/// user-count update — and they used to carry the user id even where the
/// name was blanked. With one `#general` everybody is in, every id has a
/// name, so the ids alone rebuild the withheld roster.
#[tokio::test]
async fn a_join_to_a_hidden_member_channel_names_nobody_to_outsiders() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    alice
        .send(&ClientMessage::CreateChannel {
            name: "back room".into(),
            password: Some("pw".into()),
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };

    // Bob is not in it: he learns that the count went up and no more.
    let joined = bob
            .expect("UserJoined", |m| {
                matches!(m, ServerMessage::UserJoined { user } if user.channel_id == channel.channel_id)
            })
            .await;
    let ServerMessage::UserJoined { user } = joined else {
        unreachable!()
    };
    assert_eq!(user.user_id, 0, "an outsider was told who joined");
    assert_eq!(user.username, "");

    // And the same on the way out.
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: 0,
            password: None,
        })
        .await;
    let left = bob
            .expect("UserLeft", |m| {
                matches!(m, ServerMessage::UserLeft { channel_id, .. } if *channel_id == channel.channel_id)
            })
            .await;
    assert!(matches!(left, ServerMessage::UserLeft { user_id: 0, .. }));

    // A member is told, because that is the roster they are allowed.
    bob.send(&ClientMessage::JoinChannel {
        channel_id: channel.channel_id,
        password: Some("pw".into()),
    })
    .await;
    bob.expect("UserList", |m| {
            matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == channel.channel_id)
        })
        .await;
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: channel.channel_id,
            password: Some("pw".into()),
        })
        .await;
    let joined = bob
            .expect("UserJoined", |m| {
                matches!(m, ServerMessage::UserJoined { user } if user.channel_id == channel.channel_id)
            })
            .await;
    let ServerMessage::UserJoined { user } = joined else {
        unreachable!()
    };
    assert_eq!((user.user_id, user.username.as_str()), (1, "alice"));
}

/// An ordinary channel's joins carry an id and a name to everybody: anyone may ask its list,
/// and every app would. An anonymous room's carry neither (`an_anonymous_rooms_does_not`).
#[tokio::test]
async fn an_ordinary_channel_names_its_members_to_everyone_outside() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    alice
        .send(&ClientMessage::CreateChannel {
            name: "lounge".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let joined = bob
            .expect("UserJoined", |m| {
                matches!(m, ServerMessage::UserJoined { user } if user.channel_id == channel.channel_id)
            })
            .await;
    let ServerMessage::UserJoined { user } = joined else {
        unreachable!()
    };
    assert_eq!(user.user_id, 1, "the count has to be attributable");
    assert_eq!(user.username, "alice");
}

/// REL-6: whoever loses the race for a room's last seat has left the old one already. They
/// stand in General then: told why, and there for the others too.
#[tokio::test]
async fn a_join_lost_after_the_leaving_says_so_and_shows_them_in_general() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut ann = connect(&state, "ann", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    ann.send(&ClientMessage::WatchLobby { on: true }).await;
    settled(&mut ann).await;
    settled(&mut bob).await;
    assert!(state.leave_current_channel(2, 2).await.is_some());
    let tx = state.sessions.get(&2).unwrap().control_tx.clone();
    super::super::membership::back_in_general(&state, 2, 2, "channel is full", &tx).await;
    let ServerMessage::ChannelError { reason } = bob
        .expect("why", |m| matches!(m, ServerMessage::ChannelError { .. }))
        .await
    else {
        unreachable!()
    };
    assert_eq!(reason, "channel is full");
    assert_eq!(state.sessions.get(&2).unwrap().channel_id, 0);
    ann.expect(
        "bob in General",
        |m| matches!(m, ServerMessage::UserJoined { user } if user.user_id == 2 && user.channel_id == 0),
    )
    .await;
}

/// MISS-4: the app has its own words for this text, and never showed them for a voice join,
/// whose answer named the channel by its number.
#[tokio::test]
async fn a_channel_that_is_gone_is_said_the_same_way_everywhere() {
    let state = admin_state();
    let mut ann = connect(&state, "ann", IpAddr::V4(Ipv4Addr::LOCALHOST)).await;
    ann.send(&ClientMessage::JoinChannel {
        channel_id: 12,
        password: None,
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
    assert_eq!(reason, "channel does not exist");
}

/// A nameless join says nothing of who it was: an admin's mark, or a muted one's, is as good
/// as a name where there is one such.
#[tokio::test]
async fn a_join_that_names_nobody_shows_no_marks_either() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;
    let mut bob = connect(&state, "bob", lo).await;
    let mut boss = connect(&state, "boss", lo).await;
    let boss_id = *state.username_to_session.get("boss").unwrap();
    grant(&state, boss_id, &["*"]);
    {
        let mut s = state.sessions.get_mut(&boss_id).unwrap();
        (s.is_muted, s.is_deafened, s.shares_history) = (true, true, true);
    }
    alice
        .send(&ClientMessage::CreateChannel {
            name: "back room".into(),
            password: Some("pw".into()),
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let m = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = m else {
        unreachable!()
    };
    let room = channel.channel_id;
    let joined = |m: &ServerMessage| matches!(m, ServerMessage::UserJoined { user } if user.channel_id == room);
    bob.expect("the maker's join", joined).await;
    settled(&mut alice).await;
    boss.send(&ClientMessage::JoinChannel {
        channel_id: room,
        password: Some("pw".into()),
    })
    .await;

    let ServerMessage::UserJoined { user } = alice.expect("a member's", joined).await else {
        unreachable!()
    };
    assert!(user.is_admin && user.is_muted, "the control: {user:?}");
    let ServerMessage::UserJoined { user } = bob.expect("an outsider's", joined).await else {
        unreachable!()
    };
    assert_eq!((user.user_id, user.username.as_str()), (0, ""));
    assert!(
        !(user.is_admin
            || user.is_moderator
            || user.shares_history
            || user.is_muted
            || user.is_deafened
            || user.is_screen_sharing),
        "{user:?}"
    );
    assert!(user.badges.is_empty(), "{user:?}");
}
