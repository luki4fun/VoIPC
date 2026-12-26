//! Invites between members (`session/invites.rs`).

use super::*;

/// An `AcceptInvite` for a channel that never invited you joined nothing,
/// and used to tell the channel's creator you had accepted all the same.
#[tokio::test]
async fn an_acceptance_without_an_invite_reaches_nobody() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;
    let mut bob = connect(&state, "bob", lo).await; // user 2
    alice
        .send(&ClientMessage::CreateChannel {
            name: "Room".into(),
            password: Some("pw".into()),
            proximity: ProximityMode::Off,
            anonymous: false,
            text: false,
        })
        .await;
    let created = alice
        .expect("ChannelCreated", |m| {
            matches!(m, ServerMessage::ChannelCreated { .. })
        })
        .await;
    let ServerMessage::ChannelCreated { channel } = created else {
        unreachable!()
    };
    let room = channel.channel_id;
    let pong = |m: &ServerMessage| {
        matches!(
            m,
            ServerMessage::Pong { .. } | ServerMessage::InviteAccepted { .. }
        )
    };

    // Uninvited, or the invite is over: bob hears that, where his card went and nothing
    // happened (REL-3). His handler is done with it once his Pong is back, and anything it
    // sent alice is then queued ahead of hers
    bob.send(&ClientMessage::AcceptInvite { channel_id: room })
        .await;
    bob.send(&ClientMessage::Ping { timestamp: 1 }).await;
    let got = bob
        .expect("why not", |m| {
            matches!(
                m,
                ServerMessage::ChannelError { .. } | ServerMessage::Pong { .. }
            )
        })
        .await;
    assert!(
        matches!(&got, ServerMessage::ChannelError { reason } if reason == "That invite is no longer valid."),
        "{got:?}"
    );
    bob.expect("Pong", |m| matches!(m, ServerMessage::Pong { .. }))
        .await;
    alice.send(&ClientMessage::Ping { timestamp: 2 }).await;
    let got = alice.expect("Pong", pong).await;
    assert!(
        matches!(got, ServerMessage::Pong { .. }),
        "fake acceptance: {got:?}"
    );

    // Invited: the acceptance does go through
    alice
        .send(&ClientMessage::SendInvite {
            channel_id: room,
            target_user_id: 2,
        })
        .await;
    bob.expect("InviteReceived", |m| {
        matches!(m, ServerMessage::InviteReceived { .. })
    })
    .await;
    bob.send(&ClientMessage::AcceptInvite { channel_id: room })
        .await;
    let got = alice.expect("InviteAccepted", pong).await;
    assert!(matches!(
        got,
        ServerMessage::InviteAccepted { user_id: 2, .. }
    ));
}
