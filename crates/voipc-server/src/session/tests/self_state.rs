//! A member's own state as others see it (`session/self_state.rs`).

use super::*;

/// Who answers a request for recent chat is the one thing about chat the
/// server is told, and everybody is told it — including the person whose
/// flag it is, whose own member list has to agree with everyone else's.
#[tokio::test]
async fn history_sharing_is_announced_to_everyone() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    alice
        .send(&ClientMessage::SetHistorySharing { enabled: true })
        .await;
    alice
        .expect("our own UserHistorySharing", |m| {
            matches!(
                m,
                ServerMessage::UserHistorySharing {
                    user_id: 1,
                    enabled: true
                }
            )
        })
        .await;
    bob.expect("UserHistorySharing", |m| {
        matches!(
            m,
            ServerMessage::UserHistorySharing {
                user_id: 1,
                enabled: true
            }
        )
    })
    .await;
    assert!(state.sessions.get(&1).unwrap().shares_history);

    // ...and it rides in the roster, which is what a member list draws
    let roster = state.users_in_channel_for(0, 2).await;
    assert!(roster.iter().any(|u| u.user_id == 1 && u.shares_history));
    assert!(roster.iter().any(|u| u.user_id == 2 && !u.shares_history));

    alice
        .send(&ClientMessage::SetHistorySharing { enabled: false })
        .await;
    bob.expect("UserHistorySharing, off again", |m| {
        matches!(
            m,
            ServerMessage::UserHistorySharing {
                user_id: 1,
                enabled: false
            }
        )
    })
    .await;
    assert!(!state.sessions.get(&1).unwrap().shares_history);
}

/// A game drives the audio filter in a routed channel — `docs/SDK.md`
/// documents up to 20 updates a second — while the budget it drew on
/// allows two. The surplus was dropped without a word, so the relay went
/// on culling by a filter the game had moved on from.
#[tokio::test]
async fn a_game_can_update_its_audio_filter_as_fast_as_the_sdk_allows() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1, session 1
    alice
        .send(&ClientMessage::CreateChannel {
            name: "ingame".into(),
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
    alice
        .send(&ClientMessage::SetChannelOptions {
            channel_id: channel.channel_id,
            options: ChannelOptions {
                routed: Some(true),
                ..Default::default()
            },
        })
        .await;
    alice
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel: c } if c.routed),
        )
        .await;

    // One update per player the game moved past, at the documented rate.
    // The last one is the one that has to be in force.
    for speaker in 1..=20u32 {
        alice
            .send(&ClientMessage::SetAudioFilter {
                allow: Some(vec![speaker]),
            })
            .await;
    }
    // Driven by a message that must come back, so the filters ahead of it
    // have all been handled rather than merely sent.
    alice.send(&ClientMessage::Ping { timestamp: 1 }).await;
    alice
        .expect("Pong", |m| {
            matches!(m, ServerMessage::Pong { timestamp: 1 })
        })
        .await;

    let now = tokio::time::Instant::now();
    assert!(
        state.routing.may_hear(channel.channel_id, 1, 1, 20, now),
        "the last filter the game sent was dropped"
    );
    assert!(
        !state.routing.may_hear(channel.channel_id, 1, 1, 19, now),
        "an earlier filter is still in force"
    );
}
