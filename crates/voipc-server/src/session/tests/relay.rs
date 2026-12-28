//! Posts and history passed between members (`session/relay.rs`).

use super::*;

/// A text channel is a subscription: joining one does not move anybody out
/// of the voice channel they stand in, both parties keep receiving its
/// chat, and the channel a message names is what decides who gets it.
#[tokio::test]
async fn text_channel_chat_reaches_members_without_moving_them() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    // A voice room for alice to stand in, and a text channel for both
    alice
        .send(&ClientMessage::CreateChannel {
            name: "room".into(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let ServerMessage::ChannelCreated { channel: voice } = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    alice
            .expect("UserList for the voice room", |m| {
                matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == voice.channel_id)
            })
            .await;

    bob.send(&ClientMessage::CreateChannel {
        name: "lounge".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: false,
        text: true,
    })
    .await;
    let ServerMessage::ChannelCreated { channel: text } = bob
        .expect(
            "ChannelCreated",
            |m| matches!(m, ServerMessage::ChannelCreated { channel } if channel.text),
        )
        .await
    else {
        unreachable!()
    };
    bob.expect("the text channel", text_joined(text.channel_id))
        .await;
    // Creating a text channel did not move bob out of the lobby
    assert_eq!(state.sessions.get(&2).unwrap().channel_id, 0);

    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: text.channel_id,
            password: None,
        })
        .await;
    alice
        .expect("the text channel", text_joined(text.channel_id))
        .await;
    // ...and joining it did not take alice out of the voice room
    assert_eq!(state.sessions.get(&1).unwrap().channel_id, voice.channel_id);
    assert!(state.is_member(text.channel_id, 1).await);

    // A message naming the text channel reaches its other member
    key_check(&mut alice, text.channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id: text.channel_id,
            ciphertext: vec![1, 2, 3],
        })
        .await;
    let got = bob
        .expect("TextPost", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(matches!(
        got,
        ServerMessage::TextPost { channel_id, user_id: 1, .. }
            if channel_id == text.channel_id
    ));

    // A message naming a channel the sender is not in is refused
    bob.send(&ClientMessage::SendEncryptedChannelMessage {
        channel_id: voice.channel_id,
        ciphertext: vec![4],
    })
    .await;
    let refused = bob
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    assert!(matches!(refused, ServerMessage::ChannelError { reason } if reason.contains("not in")));

    // Leaving is its own message, which only they hear
    alice
        .send(&ClientMessage::LeaveChannel {
            channel_id: text.channel_id,
        })
        .await;
    alice
            .expect("UserLeft for ourselves", |m| {
                matches!(m, ServerMessage::UserLeft { user_id: 1, channel_id: c } if *c == text.channel_id)
            })
            .await;
    assert!(!state.is_member(text.channel_id, 1).await);
    // Still standing where they were
    assert_eq!(state.sessions.get(&1).unwrap().channel_id, voice.channel_id);

    // Leaving a voice channel is still JoinChannel(0), never this
    alice
        .send(&ClientMessage::LeaveChannel {
            channel_id: voice.channel_id,
        })
        .await;
    let refused = alice
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    assert!(
        matches!(refused, ServerMessage::ChannelError { reason } if reason.contains("text channel"))
    );
    assert_eq!(state.sessions.get(&1).unwrap().channel_id, voice.channel_id);
}

/// An announcement channel takes posts only from its managers, and slow
/// mode holds everybody else to one post per interval — both decided by
/// the relay from who posts where and when, without reading a word.
#[tokio::test]
async fn announce_and_slow_mode_hold_back_members_but_not_managers() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    // bob's text channel, so bob is its creator and manages it
    bob.send(&ClientMessage::CreateChannel {
        name: "news".into(),
        password: None,
        proximity: ProximityMode::Off,
        anonymous: false,
        text: true,
    })
    .await;
    let ServerMessage::ChannelCreated { channel } = bob
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await
    else {
        unreachable!()
    };
    let news = channel.channel_id;
    alice
        .send(&ClientMessage::JoinChannel {
            channel_id: news,
            password: None,
        })
        .await;
    alice.expect("news", text_joined(news)).await;

    let set =
        |announce: Option<bool>, slow_mode_secs: Option<u32>| ClientMessage::SetChannelOptions {
            channel_id: news,
            options: ChannelOptions {
                announce,
                slow_mode_secs,
                ..Default::default()
            },
        };
    let post = |byte: u8| ClientMessage::SendEncryptedChannelMessage {
        channel_id: news,
        ciphertext: vec![byte],
    };
    let is_post = |byte: u8| move |m: &ServerMessage| matches!(m, ServerMessage::TextPost { ciphertext, .. } if ciphertext == &vec![byte]);
    let is_refusal = |what: &'static str| move |m: &ServerMessage| matches!(m, ServerMessage::ChannelError { reason } if reason.contains(what));

    // Told of each other: a check is no post, so nothing below counts it
    key_check(&mut bob, news).await;
    key_check(&mut alice, news).await;

    // Announcements: alice is refused, the creator gets through
    bob.send(&set(Some(true), None)).await;
    bob.expect(
        "ChannelUpdated",
        |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.announce),
    )
    .await;
    alice.send(&post(1)).await;
    alice
        .expect("announce refusal", is_refusal("only moderators"))
        .await;
    bob.send(&post(2)).await;
    alice.expect("bob's announcement", is_post(2)).await;

    // Slow mode: one post from alice, the next one too soon is refused
    bob.send(&set(Some(false), Some(60))).await;
    bob.expect("ChannelUpdated", |m| {
            matches!(m, ServerMessage::ChannelUpdated { channel } if !channel.announce && channel.slow_mode_secs == 60)
        })
        .await;
    alice.send(&post(3)).await;
    alice.send(&post(4)).await;
    alice
        .expect("slow mode refusal", is_refusal("slow mode"))
        .await;
    // The first post bob gets from alice is 3, so 1 never left the relay
    let got = bob
        .expect("a post", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(
        is_post(3)(&got),
        "a refused announcement was relayed: {got:?}"
    );

    // The creator is not held back, nor is a moderator
    bob.send(&post(5)).await;
    bob.send(&post(6)).await;
    alice.expect("bob's first post", is_post(5)).await;
    alice.expect("bob's second post", is_post(6)).await;
    state.sessions.get_mut(&1).unwrap().powers = crate::accounts::Powers::CHANNELS;
    alice.send(&post(7)).await;
    // ...and the next one is 7, so 4 did not either
    let got = bob
        .expect("a post", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(
        is_post(7)(&got),
        "a post refused by slow mode was relayed: {got:?}"
    );
}

/// The whole point of the size chain: a blob the relay could not re-wrap
/// into a readable frame is refused at the sender, not delivered to
/// everybody else as a length prefix their decoders reject and their
/// clients hang up over.
#[tokio::test]
async fn an_oversized_message_is_refused_instead_of_dropping_the_channel() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;

    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![0u8; MAX_RELAY_CIPHERTEXT + 1],
        })
        .await;
    let refused = alice
        .expect("ChannelError", |m| {
            matches!(m, ServerMessage::ChannelError { .. })
        })
        .await;
    assert!(
        matches!(refused, ServerMessage::ChannelError { reason } if reason.contains("too large"))
    );

    // Bob is the one this protects: his connection is still there and
    // still carrying the channel's chat.
    key_check(&mut alice, channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![1, 2, 3],
        })
        .await;
    let got = bob
        .expect("TextPost", |m| matches!(m, ServerMessage::TextPost { .. }))
        .await;
    assert!(matches!(
        got,
        ServerMessage::TextPost { channel_id: c, user_id: 1, .. }
            if c == channel_id
    ));
}

/// A direct message to somebody who has left used to vanish: the server
/// dropped it, and the sender's client had already shown it as sent. The
/// sender is told now, and only then.
#[tokio::test]
async fn a_direct_message_to_somebody_who_left_is_answered() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let bob = connect(&state, "bob", lo).await; // user 2
    let dm = ClientMessage::SendEncryptedDirectMessage {
        target_user_id: 2,
        ciphertext: vec![1, 2, 3],
        message_type: 2,
    };
    let answer = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::EncryptedDirectChatMessage { .. }
                | ServerMessage::DirectMessageUndelivered { .. }
        )
    };

    // Delivered: the echo comes back, with no "undelivered" ahead of it
    alice.send(&dm).await;
    let got = alice.expect("the echo", answer).await;
    assert!(matches!(
        got,
        ServerMessage::EncryptedDirectChatMessage { to_user_id: 2, .. }
    ));

    drop(bob);
    tokio::time::timeout(HANG, async {
        while state.sessions.contains_key(&2) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("bob's session is cleaned up");

    alice.send(&dm).await;
    let got = alice.expect("the answer", answer).await;
    assert!(matches!(
        got,
        ServerMessage::DirectMessageUndelivered { target_user_id: 2 }
    ));
}

/// `shares_history` is a flag the server has always stored and announced
/// and never read: a request could be aimed at anybody, and the client on
/// the other end was the only thing deciding whether to answer.
#[tokio::test]
async fn a_history_request_stops_at_a_member_who_does_not_share() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    let channel_id = text_channel_with_two(&mut alice, &mut bob, "lounge").await;

    // Bob shares nothing, so the question must not reach him at all.
    alice
        .send(&ClientMessage::RequestChannelHistory {
            channel_id,
            target_user_id: 2,
        })
        .await;
    // Driven by a message that must arrive rather than by a timeout: if
    // the request was forwarded it is already in Bob's queue ahead of it.
    key_check(&mut alice, channel_id).await;
    alice
        .send(&ClientMessage::SendEncryptedChannelMessage {
            channel_id,
            ciphertext: vec![7],
        })
        .await;
    loop {
        match bob.next().await {
            Some(ServerMessage::ChannelHistoryRequested { .. }) => {
                panic!("the request reached a member who does not share history")
            }
            Some(ServerMessage::TextPost { .. }) => break,
            Some(_) => continue,
            None => panic!("connection closed"),
        }
    }

    // ...and it is the flag doing the work: switch it on and the same
    // request goes through.
    bob.send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    bob.expect("our own UserHistorySharing", |m| {
        matches!(
            m,
            ServerMessage::UserHistorySharing {
                user_id: 2,
                enabled: true
            }
        )
    })
    .await;
    alice
        .send(&ClientMessage::RequestChannelHistory {
            channel_id,
            target_user_id: 2,
        })
        .await;
    let asked = bob
        .expect("ChannelHistoryRequested", |m| {
            matches!(m, ServerMessage::ChannelHistoryRequested { .. })
        })
        .await;
    assert!(matches!(
        asked,
        ServerMessage::ChannelHistoryRequested { channel_id: c, from_user_id: 1 }
            if c == channel_id
    ));
}

/// What the guests of one address send one person is held together, in bytes: past it the
/// sender hears so and the person's queue stays short. Another address goes on, and so does
/// the same one to somebody else.
#[tokio::test]
async fn one_address_cannot_fill_somebodys_link_with_direct_messages() {
    let state = admin_state();
    let far = IpAddr::V4(Ipv4Addr::new(10, 9, 0, 1));
    let _target = connect(&state, "target", IpAddr::V4(Ipv4Addr::LOCALHOST)).await; // user 1
    let _other = connect(&state, "other", IpAddr::V4(Ipv4Addr::LOCALHOST)).await; // user 2
    let mut one = connect(&state, "one", far).await; // user 3
    let mut two = connect(&state, "two", far).await; // user 4
    let mut third = connect(&state, "third", IpAddr::V4(Ipv4Addr::new(10, 9, 0, 2))).await;
    let big = |to| ClientMessage::SendEncryptedDirectMessage {
        target_user_id: to,
        ciphertext: vec![7; 60 * 1024],
        message_type: 2,
    };
    let refused = |m: &ServerMessage| matches!(m, ServerMessage::ChannelError { reason } if reason.contains("too fast"));
    for sid in [3, 4, 5] {
        state.sessions.get_mut(&sid).unwrap().chat_rate =
            voipc_relay_rate::RateLimiter::new(1000.0, 1.0);
    }
    // 34 of them are the 2 MiB
    for _ in 0..17 {
        one.send(&big(1)).await;
        two.send(&big(1)).await;
    }
    for _ in 0..4 {
        two.send(&big(1)).await;
    }
    two.expect("refused", refused).await;
    // Small enough to be echoed, so its echo says it went
    let small = |to| ClientMessage::SendEncryptedDirectMessage {
        target_user_id: to,
        ciphertext: vec![7; 600],
        message_type: 2,
    };
    let went = |m: &ServerMessage| matches!(m, ServerMessage::EncryptedDirectChatMessage { .. });
    two.send(&small(2)).await;
    two.expect("to somebody else", went).await;
    third.send(&big(1)).await;
    third.send(&small(1)).await;
    let got = third
        .expect("from elsewhere", |m| went(m) || refused(m))
        .await;
    assert!(went(&got));
}
