use super::*;
use crate::state::test_support::*;

fn format() -> CameraFormat {
    CameraFormat {
        codec: VideoCodec::H264,
        width: 640,
        height: 360,
        same_clock: true,
    }
}

/// What a camera's sender hears, in the order it was sent.
#[derive(Debug, PartialEq, Eq)]
enum Heard {
    Count(u32, u16),
    Links {
        viewers: u32,
        reporters: u32,
        dropped: u32,
        behind: u32,
    },
}

/// What a control queue holds, waiting for no more.
async fn heard(rx: &mut voipc_relay_control::ControlRx) -> Vec<Heard> {
    let mut out = Vec::new();
    while let Ok(Some(frame)) =
        tokio::time::timeout(std::time::Duration::from_millis(20), rx.recv()).await
    {
        let mut buf = bytes::BytesMut::from(&frame[..]);
        let payload = voipc_protocol::codec::try_decode_frame(&mut buf)
            .unwrap()
            .unwrap();
        out.push(
            match voipc_protocol::codec::decode_server_msg(&payload).unwrap() {
                ServerMessage::CameraViewerCount { count, decodes } => Heard::Count(count, decodes),
                ServerMessage::CameraLinkSummary {
                    viewers,
                    reporters,
                    dropped,
                    behind,
                } => Heard::Links {
                    viewers,
                    reporters,
                    dropped,
                    behind,
                },
                other => panic!("not news of the viewers: {other:?}"),
            },
        );
    }
    out
}

/// The count going to or from 0 goes at once (the sender encodes only while somebody
/// watches), any other at the tick, with the codecs every viewer decodes; loss reports count
/// for 2 s, never past how many watch, and the link counts go while there is something to
/// say and once more when it is over.
#[tokio::test]
async fn a_cameras_sender_hears_counts_only_and_zero_at_once() {
    let (tx, mut rx) = voipc_relay_control::control_queue(Arc::default());
    let mut news = CameraNews::new(tx);
    let h264 = VideoCodec::H264.bit();
    news.viewers_now(1, h264);
    assert_eq!(heard(&mut rx).await, [Heard::Count(1, h264)]);
    news.viewers_now(3, h264 | VideoCodec::Vp9.bit());
    assert_eq!(heard(&mut rx).await, [], "kept for the tick");
    news.tick(0, LinkCounts::default());
    assert_eq!(
        heard(&mut rx).await,
        [Heard::Count(3, h264 | VideoCodec::Vp9.bit())]
    );
    news.tick(500, LinkCounts::default());
    assert_eq!(heard(&mut rx).await, [], "nothing new");

    let links = |viewers, reporters, dropped, behind| Heard::Links {
        viewers,
        reporters,
        dropped,
        behind,
    };
    news.loss(11, 2, 1_000);
    news.loss(12, 0, 1_000);
    news.tick(1_100, LinkCounts::default());
    news.tick(
        2_100,
        LinkCounts {
            dropped: 1,
            behind: 0,
        },
    );
    news.tick(3_100, LinkCounts::default());
    news.tick(4_100, LinkCounts::default());
    // More than watch never: one left
    news.viewers_now(1, h264);
    news.loss(13, 1, 5_000);
    news.loss(14, 1, 5_000);
    news.tick(
        5_100,
        LinkCounts {
            dropped: 4,
            behind: 4,
        },
    );
    news.viewers_now(0, h264);
    assert_eq!(
        heard(&mut rx).await,
        [
            links(3, 1, 0, 0),
            links(3, 1, 1, 0),
            links(3, 0, 0, 0),
            Heard::Count(1, h264),
            links(1, 1, 1, 1),
            Heard::Count(0, 0),
        ],
        "12 lost nothing; 11 counts for 2 s"
    );
}

/// The state's half: a camera on in its room only, at most `cameras_per_channel`; watching
/// capped at `cameras_watched`, only cameras on in the viewer's room and never its own; the
/// fan follows who watches; a stop ends every viewer's watch of it.
#[tokio::test]
async fn cameras_go_on_and_are_watched_within_the_relays_limits() {
    let mut state = make_state();
    state.media.cameras_per_channel = 2;
    state.media.cameras_watched = 1;
    let state = Arc::new(state);
    let (a, _, _a_media) = add_user_with_media(&state, "a");
    let (b, _, mut b_media) = add_user_with_media(&state, "b");
    let (c, _, _) = add_user_with_media(&state, "c");
    put_in_channel(&state, 5, &[(a, a), (b, b), (c, c)]).await;
    let (outsider, _) = add_user(&state, "outsider");
    put_in_channel(&state, 6, &[(outsider, outsider)]).await;

    assert_eq!(
        state.start_camera(a, 0, format()).await,
        Err(CAMERA_NOT_HERE)
    );
    assert_eq!(
        state.start_camera(a, 6, format()).await,
        Err(CAMERA_NOT_HERE),
        "not its room"
    );
    let members = state.start_camera(a, 5, format()).await.unwrap();
    assert_eq!(members.len(), 3);
    state.start_camera(c, 5, format()).await.unwrap();
    assert_eq!(state.start_camera(b, 5, format()).await, Err(CAMERAS_FULL));
    // Again while on: its new format, no second camera
    let bigger = CameraFormat {
        width: 1280,
        ..format()
    };
    state.start_camera(a, 5, bigger).await.unwrap();
    assert_eq!(state.cameras_in(5).await.len(), 2);
    let on = state.cameras_on_in(5).await;
    assert!(on.iter().any(|m| matches!(
        m,
        ServerMessage::CameraStarted { user_id, width: 1280, .. } if *user_id == a
    )));

    // b names its own (none), the outsider (another room), and two cameras: one is carried
    let asks = state.watch_cameras(b, 5, &[b, outsider, a, c], 1).await;
    assert!(asks.is_empty(), "a first viewer asks no keyframe");
    assert_eq!(
        state.sessions.get(&b).unwrap().watching_cameras,
        HashSet::from([a])
    );
    let fan_of = |user: UserId| -> Vec<UserId> {
        state
            .camera_fans
            .get(&user)
            .map(|fan| fan.local.iter().map(|(v, _)| *v).collect())
            .unwrap_or_default()
    };
    assert_eq!(fan_of(a), vec![b]);
    assert!(fan_of(c).is_empty());
    // The outsider watching a's camera from another room: nothing
    state.watch_cameras(outsider, 6, &[a], 1).await;
    assert_eq!(fan_of(a), vec![b]);
    // c's second watch of a: a keyframe asked for it
    assert_eq!(state.watch_cameras(c, 5, &[a], 1).await, vec![a]);
    // b switches to c's camera: a's fan loses it, c's gains it
    state.watch_cameras(b, 5, &[c], 1).await;
    assert_eq!(fan_of(a), vec![c]);
    assert_eq!(fan_of(c), vec![b]);

    // A stop ends c's camera for b, and its fan
    let told = state.stop_camera(c).await.unwrap();
    assert_eq!(told.len(), 3);
    assert!(state.sessions.get(&b).unwrap().watching_cameras.is_empty());
    assert!(!state.camera_fans.contains_key(&c));
    assert_eq!(state.stop_camera(c).await, None, "off already");
    assert!(b_media.try_recv().is_err());

    // A cleanup ends its own camera and its watching
    let told = state.cleanup_cameras_for_user(a).await;
    assert!(told.is_some());
    assert!(state.camera_fans.is_empty());
    assert!(state.sessions.get(&c).unwrap().watching_cameras.is_empty());
}

/// Cameras take what the shares leave of `[media] video_egress_mbit`, counted at each camera's
/// ceiling per viewer; a camera already watched is never refused on a new set.
#[tokio::test]
async fn a_camera_watch_past_the_relays_video_budget_is_not_carried() {
    let mut state = make_state();
    // One camera's worth (0.95 of 1 Mbit/s, with three on)
    state.media.video_egress_mbit = 1;
    state.media.cameras_watched = 9;
    let state = Arc::new(state);
    let users: Vec<UserId> = (0..4)
        .map(|i| add_user(&state, &format!("u{i}")).0)
        .collect();
    let pairs: Vec<(UserId, SessionId)> = users.iter().map(|&u| (u, u)).collect();
    put_in_channel(&state, 5, &pairs).await;
    for &u in &users[..3] {
        state.start_camera(u, 5, format()).await.unwrap();
    }
    let viewer = users[3];
    state.watch_cameras(viewer, 5, &users[..3], 1).await;
    assert_eq!(
        state.sessions.get(&viewer).unwrap().watching_cameras.len(),
        1
    );
    let kept = *state
        .sessions
        .get(&viewer)
        .unwrap()
        .watching_cameras
        .iter()
        .next()
        .unwrap();
    {
        let channels = state.channels.read().await;
        assert_eq!(
            ServerState::camera_egress_kbps(&channels),
            camera_ceiling_kbps(3)
        );
    }
    // The one it watches stays on a new set that adds others
    let mut again = vec![kept];
    again.extend(users[..3].iter().filter(|&&u| u != kept));
    state.watch_cameras(viewer, 5, &again, 1).await;
    assert!(state
        .sessions
        .get(&viewer)
        .unwrap()
        .watching_cameras
        .contains(&kept));
}

/// A channel that goes takes its cameras with it: their fans go, and their viewers watch them
/// no more.
#[tokio::test]
async fn a_removed_channel_ends_its_cameras() {
    let state = Arc::new(make_state());
    let (a, _) = add_user(&state, "a");
    let (b, _) = add_user(&state, "b");
    put_in_channel(&state, 5, &[(a, a), (b, b)]).await;
    state.start_camera(a, 5, format()).await.unwrap();
    state.watch_cameras(b, 5, &[a], 1).await;
    {
        let mut channels = state.channels.write().await;
        state.remove_channel(&mut channels, 5);
    }
    assert!(state.camera_fans.is_empty());
    assert!(state.sessions.get(&b).unwrap().watching_cameras.is_empty());
}

/// A session that goes (whatever cleanup ran before) leaves no fan and no viewer behind.
#[tokio::test]
async fn a_session_that_goes_leaves_no_camera_behind() {
    let state = Arc::new(make_state());
    let (a, _) = add_user(&state, "a");
    let (b, _) = add_user(&state, "b");
    put_in_channel(&state, 5, &[(a, a), (b, b)]).await;
    state.start_camera(a, 5, format()).await.unwrap();
    state.start_camera(b, 5, format()).await.unwrap();
    state.watch_cameras(b, 5, &[a], 1).await;
    state.remove_session(b).await;
    assert!(!state.camera_fans.contains_key(&b));
    assert!(state.camera_fans.get(&a).unwrap().local.is_empty());
    assert!(state.channels.read().await[&5].cameras[&a]
        .viewers
        .is_empty());
}
