//! Cameras (`session/camera.rs`): protocol 28's messages, before this relay carries any.

use super::*;

/// Until the relay carries cameras, a camera start is refused in words and the connection
/// stays: every other camera message is taken without a word, and the member goes on as
/// before. A voice room says cameras are allowed, a text channel that they are not.
#[tokio::test]
async fn a_camera_start_is_refused_and_the_connection_stays() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await;
    // One channel each: making channels has a budget per member
    let mut bob = connect(&state, "bob", lo).await;
    for (who, text) in [(&mut alice, false), (&mut bob, true)] {
        let name = format!("room-{text}");
        who.send(&ClientMessage::CreateChannel {
            name: name.clone(),
            password: None,
            proximity: ProximityMode::Off,
            anonymous: false,
            text,
        })
        .await;
        let ServerMessage::ChannelCreated { channel } = who
            .expect(
                "ChannelCreated",
                |m| matches!(m, ServerMessage::ChannelCreated { channel } if channel.name == name),
            )
            .await
        else {
            unreachable!()
        };
        assert_eq!(channel.cameras, !text, "{channel:?}");
    }

    for msg in [
        ClientMessage::WatchCameras {
            user_ids: vec![1, 2],
            decodes: VideoCodec::H264.bit(),
        },
        ClientMessage::RequestCameraKeyframe { user_id: 2 },
        ClientMessage::CameraLossReport {
            user_id: 2,
            frames_dropped: 1,
            frames_received: 9,
        },
        ClientMessage::StopCamera,
        ClientMessage::StartCamera {
            codec: VideoCodec::H264,
            width: 640,
            height: 360,
            same_clock: true,
        },
    ] {
        alice.send(&msg).await;
    }
    // Taken in order: whatever answers them comes before the answer to a ping after them,
    // and the connection is still there to answer it
    alice.send(&ClientMessage::Ping { timestamp: 77 }).await;
    let mut refused = Vec::new();
    loop {
        match alice.next().await.expect("the connection stays") {
            ServerMessage::CameraRefused { reason } => refused.push(reason),
            ServerMessage::Pong { timestamp: 77 } => break,
            _ => {}
        }
    }
    assert_eq!(refused, [super::super::camera::NO_CAMERAS_YET]);
}
