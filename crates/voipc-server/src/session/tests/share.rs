//! Screen shares (`session/share.rs`).

use super::*;

/// A viewer must be told which codec the share it just joined uses: it is
/// the only thing that reaches a late joiner before the first frame, and
/// building the wrong decoder means a black window. The same goes for the
/// sharer's same-clock marker (protocol 28), which decides whether the viewer
/// may hold the picture to the share's sound.
#[tokio::test]
async fn watchers_learn_the_share_codec_and_its_clock() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2

    // Sharing needs a real channel; General never carries media.
    alice
        .send(&ClientMessage::CreateChannel {
            name: "room".into(),
            password: None,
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
    let channel_id = channel.channel_id;
    bob.send(&ClientMessage::JoinChannel {
        channel_id,
        password: None,
    })
    .await;
    bob.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == channel_id),
    )
    .await;

    // Alice shares in a codec that is not the default
    alice
        .send(&ClientMessage::StartScreenShare {
            source: "portal".into(),
            resolution: 720,
            codec: VideoCodec::Vp9,
            same_clock: true,
        })
        .await;
    bob.expect("ScreenShareStarted", |m| {
        matches!(m, ServerMessage::ScreenShareStarted { user_id: 1, .. })
    })
    .await;

    bob.send(&ClientMessage::WatchScreenShare {
        sharer_user_id: 1,
        decodes: 0,
    })
    .await;
    let watching = bob
        .expect("WatchingScreenShare", |m| {
            matches!(m, ServerMessage::WatchingScreenShare { .. })
        })
        .await;
    assert!(
        matches!(
            watching,
            ServerMessage::WatchingScreenShare {
                sharer_user_id: 1,
                codec: VideoCodec::Vp9,
                same_clock: true,
            }
        ),
        "the viewer was told the wrong codec or clock: {watching:?}"
    );
}
