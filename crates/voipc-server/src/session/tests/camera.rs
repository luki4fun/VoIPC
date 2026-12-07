//! Cameras (`session/camera.rs`, protocol 28): on and off, who may, who watches whose, what a
//! camera's sender hears of its viewers, and every path that ends a camera.

use super::*;
use std::collections::HashSet;

use crate::state::{
    CAMERAS_FULL, CAMERAS_OFF, CAMERAS_SWITCHED_OFF, CAMERA_HELD, CAMERA_LISTEN_ONLY,
    CAMERA_NOT_HERE, CAMERA_NOW_HELD, CAMERA_NOW_LISTEN_ONLY,
};

const LO: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn start() -> ClientMessage {
    ClientMessage::StartCamera {
        codec: VideoCodec::H264,
        width: 640,
        height: 360,
        same_clock: true,
    }
}

fn watch(user_ids: &[UserId]) -> ClientMessage {
    ClientMessage::WatchCameras {
        user_ids: user_ids.to_vec(),
        decodes: VideoCodec::H264.bit(),
    }
}

fn started(user: UserId) -> impl Fn(&ServerMessage) -> bool {
    move |m| matches!(m, ServerMessage::CameraStarted { user_id, .. } if *user_id == user)
}

fn stopped(user: UserId) -> impl Fn(&ServerMessage) -> bool {
    move |m| matches!(m, ServerMessage::CameraStopped { user_id } if *user_id == user)
}

fn count(n: u32) -> impl Fn(&ServerMessage) -> bool {
    move |m| matches!(m, ServerMessage::CameraViewerCount { count, .. } if *count == n)
}

/// What comes to `c` before the answer to a ping sent now: everything the relay sent it for
/// what came before.
async fn until_pong(c: &mut Client, timestamp: u64) -> Vec<ServerMessage> {
    c.send(&ClientMessage::Ping { timestamp }).await;
    let mut seen = Vec::new();
    loop {
        match c.next().await.expect("the connection stays") {
            ServerMessage::Pong { timestamp: t } if t == timestamp => return seen,
            m => seen.push(m),
        }
    }
}

async fn join(c: &mut Client, room: ChannelId) {
    c.send(&ClientMessage::JoinChannel {
        channel_id: room,
        password: None,
    })
    .await;
    c.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == room),
    )
    .await;
}

/// A state whose `[media]` carries `per_channel` cameras in a room and `watched` per viewer.
fn camera_state(per_channel: u32, watched: u32) -> Arc<ServerState> {
    Arc::new(ServerState::new(
        &ServerConfig {
            media: crate::config::MediaConfig {
                cameras_per_channel: per_channel,
                cameras_watched: watched,
                ..Default::default()
            },
            ..legacy_config()
        },
        ServerSettings::default(),
        Vec::new(),
        "test-admin-token".into(),
    ))
}

/// A camera goes on for its whole room, its sender too (its start went through), with what it
/// said of its picture; a member who joins later hears of it after the room's list. A voice
/// room lets cameras on, a text channel does not.
#[tokio::test]
async fn a_camera_goes_on_for_its_room_and_a_joiner_hears_of_it() {
    let state = admin_state();
    let mut alice = connect(&state, "alice", LO).await; // user 1
    let mut bob = connect(&state, "bob", LO).await; // user 2
    let mut carol = connect(&state, "carol", LO).await; // user 3
    let room = create(&mut alice, "room", false).await;
    join(&mut bob, room).await;
    let text = create(&mut carol, "notes", true).await;
    assert!(state.channels.read().await[&room].info.cameras);
    assert!(!state.channels.read().await[&text].info.cameras);

    alice.send(&start()).await;
    for c in [&mut alice, &mut bob] {
        let m = c.expect("CameraStarted", started(1)).await;
        assert!(
            matches!(
                m,
                ServerMessage::CameraStarted {
                    user_id: 1,
                    codec: VideoCodec::H264,
                    width: 640,
                    height: 360,
                    same_clock: true,
                }
            ),
            "{m:?}"
        );
    }
    // Carol, outside, hears nothing; joining, she hears of it after the list
    assert!(!until_pong(&mut carol, 1).await.iter().any(started(1)));
    carol
        .send(&ClientMessage::JoinChannel {
            channel_id: room,
            password: None,
        })
        .await;
    let seen = until_pong(&mut carol, 2).await;
    let list = seen
        .iter()
        .position(
            |m| matches!(m, ServerMessage::UserList { channel_id, .. } if *channel_id == room),
        )
        .expect("the list");
    let camera = seen.iter().position(started(1)).expect("the camera on");
    assert!(list < camera, "{seen:?}");
    assert_eq!(state.camera_channel(1), Some(room));
}

/// A start the relay will not carry is refused in words, and the connection stays: in the
/// lobby, where its room's cameras are off, where its gate lets it only listen, while a
/// restriction holds its voice, and in a room whose cameras are full. No camera is on after.
#[tokio::test]
async fn a_camera_start_is_refused_in_words_by_each_rule() {
    let state = camera_state(1, 9);
    let mut alice = connect(&state, "alice", LO).await; // user 1
    let mut bob = connect(&state, "bob", LO).await; // user 2
    let refusal = |m: &ServerMessage| matches!(m, ServerMessage::CameraRefused { .. });
    let refused = |m: ServerMessage| match m {
        ServerMessage::CameraRefused { reason } => reason,
        _ => unreachable!(),
    };

    // In the lobby
    alice.send(&start()).await;
    assert_eq!(
        refused(alice.expect("refused", refusal).await),
        CAMERA_NOT_HERE
    );

    let room = create(&mut alice, "room", false).await;
    join(&mut bob, room).await;

    // Where its gate lets it only listen
    state.sessions.get_mut(&1).unwrap().listen_only.insert(room);
    alice.send(&start()).await;
    assert_eq!(
        refused(alice.expect("refused", refusal).await),
        CAMERA_LISTEN_ONLY
    );
    state
        .sessions
        .get_mut(&1)
        .unwrap()
        .listen_only
        .remove(&room);

    // While a restriction holds its voice
    state.sessions.get_mut(&1).unwrap().silence.voice_until = i64::MAX;
    alice.send(&start()).await;
    assert_eq!(refused(alice.expect("refused", refusal).await), CAMERA_HELD);
    state.sessions.get_mut(&1).unwrap().silence.voice_until = 0;

    // Its room's cameras switched off by its creator
    let off = |on: bool| ClientMessage::SetChannelOptions {
        channel_id: room,
        options: ChannelOptions {
            cameras: Some(on),
            ..Default::default()
        },
    };
    alice.send(&off(false)).await;
    alice
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if !channel.cameras),
        )
        .await;
    alice.send(&start()).await;
    assert_eq!(refused(alice.expect("refused", refusal).await), CAMERAS_OFF);
    alice.send(&off(true)).await;
    alice
        .expect(
            "ChannelUpdated",
            |m| matches!(m, ServerMessage::ChannelUpdated { channel } if channel.cameras),
        )
        .await;

    // Full: one camera in a room here
    bob.send(&start()).await;
    bob.expect("CameraStarted", started(2)).await;
    alice.send(&start()).await;
    assert_eq!(
        refused(alice.expect("refused", refusal).await),
        CAMERAS_FULL
    );

    assert_eq!(state.camera_channel(1), None);
    assert_eq!(state.cameras_in(room).await, vec![2]);
    // The connection stays
    until_pong(&mut alice, 9).await;
}

/// A viewer watches the cameras it names, at most `[media] cameras_watched`, only those on in
/// its room and never its own. A camera's sender hears how many watch (0: encode nothing),
/// and once a second how many of them reported loss, counts only, never who; a second viewer
/// gets a keyframe asked for it, a first one does not (its sender starts on one); a keyframe
/// asked by a viewer is within its gap, and one of a camera it does not watch goes nowhere.
#[tokio::test]
async fn watching_cameras_is_capped_counted_and_never_names_a_viewer() {
    let state = camera_state(16, 2);
    let mut alice = connect(&state, "alice", LO).await; // user 1
    let mut bob = connect(&state, "bob", LO).await; // user 2
    let mut carol = connect(&state, "carol", LO).await; // user 3
    let mut dan = connect(&state, "dan", LO).await; // user 4
    let mut erin = connect(&state, "erin", LO).await; // user 5
    let room = create(&mut alice, "room", false).await;
    for c in [&mut bob, &mut carol, &mut dan, &mut erin] {
        join(c, room).await;
    }
    for (c, id) in [(&mut alice, 1), (&mut bob, 2), (&mut carol, 3)] {
        c.send(&start()).await;
        c.expect("CameraStarted", started(id)).await;
    }

    // Dan names its own, one off, one twice, and more than it may watch
    dan.send(&watch(&[4, 99, 1, 1, 2, 3])).await;
    alice.expect("count 1", count(1)).await;
    bob.expect("count 1", count(1)).await;
    until_pong(&mut dan, 1).await;
    assert_eq!(
        state.sessions.get(&4).unwrap().watching_cameras,
        HashSet::from([1, 2])
    );
    let seen = until_pong(&mut carol, 2).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::CameraViewerCount { .. })),
        "carol's camera is past dan's cap: {seen:?}"
    );
    // A first viewer asks no keyframe: its sender starts on one
    let seen = until_pong(&mut alice, 3).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::CameraKeyframeRequested)),
        "{seen:?}"
    );

    // A second viewer of alice's gets one asked for it
    erin.send(&watch(&[1])).await;
    alice
        .expect("the second viewer's keyframe", |m| {
            matches!(m, ServerMessage::CameraKeyframeRequested)
        })
        .await;

    // Dan's loss of alice's camera: counted for her, never with who
    dan.send(&ClientMessage::CameraLossReport {
        user_id: 1,
        frames_dropped: 3,
        frames_received: 57,
    })
    .await;
    // ... and of carol's, which dan does not watch: nothing
    dan.send(&ClientMessage::CameraLossReport {
        user_id: 3,
        frames_dropped: 3,
        frames_received: 57,
    })
    .await;
    until_pong(&mut dan, 4).await;
    state.camera_tick();
    let m = alice
        .expect("CameraLinkSummary", |m| {
            matches!(m, ServerMessage::CameraLinkSummary { .. })
        })
        .await;
    assert!(
        matches!(
            m,
            ServerMessage::CameraLinkSummary {
                viewers: 2,
                reporters: 1,
                dropped: 0,
                behind: 0,
            }
        ),
        "{m:?}"
    );
    let seen = until_pong(&mut carol, 5).await;
    assert!(
        !seen
            .iter()
            .any(|m| matches!(m, ServerMessage::CameraLinkSummary { .. })),
        "{seen:?}"
    );
    // Nothing a sender hears names a viewer
    let seen = until_pong(&mut alice, 6).await;
    assert!(
        !seen.iter().any(|m| matches!(
            m,
            ServerMessage::VideoLossReported { .. } | ServerMessage::ViewerCountChanged { .. }
        )),
        "{seen:?}"
    );

    // A keyframe dan asks of bob's camera, which he watches, goes; again at once, within his
    // gap, does not; of carol's, which he does not watch, goes nowhere
    dan.send(&ClientMessage::RequestCameraKeyframe { user_id: 2 })
        .await;
    dan.send(&ClientMessage::RequestCameraKeyframe { user_id: 2 })
        .await;
    dan.send(&ClientMessage::RequestCameraKeyframe { user_id: 3 })
        .await;
    until_pong(&mut dan, 7).await;
    let asked = |seen: &[ServerMessage]| {
        seen.iter()
            .filter(|m| matches!(m, ServerMessage::CameraKeyframeRequested))
            .count()
    };
    assert_eq!(asked(&until_pong(&mut bob, 8).await), 1);
    assert_eq!(asked(&until_pong(&mut carol, 9).await), 0);

    // Dan watches none: bob is told nobody watches (encode nothing), alice that one does
    dan.send(&watch(&[])).await;
    bob.expect("count 0", count(0)).await;
    until_pong(&mut dan, 10).await;
    state.camera_tick();
    let seen = until_pong(&mut alice, 11).await;
    assert!(seen.iter().any(count(1)), "{seen:?}");
}

/// A camera ends on every path, and every member of its room hears it; its viewers watch it
/// no more: its own stop, its sender moving to another room, being kicked, going away, its
/// room's cameras switched off (its sender told why), and a viewer's own move ending its watch.
#[tokio::test]
async fn a_camera_stops_on_each_path() {
    let state = admin_state();
    let mut alice = connect(&state, "alice", LO).await; // user 1
    let mut bob = connect(&state, "bob", LO).await; // user 2
    let mut carol = connect(&state, "carol", LO).await; // user 3
    let room = create(&mut alice, "room", false).await;
    let other = create(&mut carol, "other", false).await;
    join(&mut bob, room).await;
    join(&mut carol, room).await;

    // Its own stop
    bob.send(&start()).await;
    alice.expect("CameraStarted", started(2)).await;
    alice.send(&watch(&[2])).await;
    bob.expect("count 1", count(1)).await;
    bob.send(&ClientMessage::StopCamera).await;
    for c in [&mut alice, &mut bob, &mut carol] {
        c.expect("CameraStopped", stopped(2)).await;
    }
    assert!(state.sessions.get(&1).unwrap().watching_cameras.is_empty());

    // Its sender moves to another room
    bob.send(&start()).await;
    alice.expect("CameraStarted", started(2)).await;
    join(&mut bob, other).await;
    alice.expect("CameraStopped", stopped(2)).await;
    assert_eq!(state.camera_channel(2), None);
    join(&mut bob, room).await;

    // A viewer's own move ends its watch: the sender hears nobody watches
    carol.send(&start()).await;
    alice.expect("CameraStarted", started(3)).await;
    alice.send(&watch(&[3])).await;
    carol.expect("count 1", count(1)).await;
    join(&mut alice, other).await;
    carol.expect("count 0", count(0)).await;
    assert!(state.sessions.get(&1).unwrap().watching_cameras.is_empty());
    join(&mut alice, room).await;
    // Its room's cameras switched off by the room's creator: the sender is told why
    alice
        .send(&ClientMessage::SetChannelOptions {
            channel_id: room,
            options: ChannelOptions {
                cameras: Some(false),
                ..Default::default()
            },
        })
        .await;
    bob.expect("CameraStopped", stopped(3)).await;
    let m = carol
        .expect("CameraRefused", |m| {
            matches!(m, ServerMessage::CameraRefused { .. })
        })
        .await;
    assert!(
        matches!(&m, ServerMessage::CameraRefused { reason } if reason == CAMERAS_SWITCHED_OFF),
        "{m:?}"
    );
    assert_eq!(state.camera_channel(3), None);
    alice
        .send(&ClientMessage::SetChannelOptions {
            channel_id: room,
            options: ChannelOptions {
                cameras: Some(true),
                ..Default::default()
            },
        })
        .await;
    until_pong(&mut alice, 1).await;

    // Kicked by the room's creator
    bob.send(&start()).await;
    alice.expect("CameraStarted", started(2)).await;
    alice
        .send(&ClientMessage::KickUser {
            channel_id: room,
            user_id: 2,
        })
        .await;
    alice.expect("CameraStopped", stopped(2)).await;
    assert_eq!(state.camera_channel(2), None);

    // Going away
    carol.send(&start()).await;
    alice.expect("CameraStarted", started(3)).await;
    alice.send(&watch(&[3])).await;
    carol.expect("count 1", count(1)).await;
    drop(carol);
    alice.expect("CameraStopped", stopped(3)).await;
    assert_eq!(state.camera_channel(3), None);
    assert!(state.camera_fans.is_empty());
    assert!(state.channels.read().await[&room].cameras.is_empty());
}

/// A restriction that takes someone's voice ends their camera, and they are told why; their
/// watching goes on (a camera is for who may speak, watching for who may listen).
#[tokio::test]
async fn a_camera_ends_when_a_restriction_takes_its_senders_voice() {
    let state = admin_state();
    let mut ann = connect(&state, "ann", LO).await; // user 1
    ann.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    ann.expect("AdminStatus", |m| {
        matches!(m, ServerMessage::AdminStatus { is_admin: true, .. })
    })
    .await;
    let mut bob = connect(&state, "bob", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7))).await; // 2
    let mut carol = connect(&state, "carol", IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8))).await; // 3
    let room = create(&mut bob, "room", false).await;
    join(&mut carol, room).await;
    for (c, id) in [(&mut bob, 2), (&mut carol, 3)] {
        c.send(&start()).await;
        c.expect("CameraStarted", started(id)).await;
    }
    bob.send(&watch(&[3])).await;
    carol.expect("count 1", count(1)).await;

    ann.send(&ClientMessage::AdminRestrict {
        user_id: 2,
        voice: true,
        text: false,
        duration_secs: 600,
        reason: "too loud".into(),
    })
    .await;
    let m = bob
        .expect("CameraRefused", |m| {
            matches!(m, ServerMessage::CameraRefused { .. })
        })
        .await;
    assert!(
        matches!(&m, ServerMessage::CameraRefused { reason } if reason == CAMERA_NOW_HELD),
        "{m:?}"
    );
    carol.expect("CameraStopped", stopped(2)).await;
    assert_eq!(state.camera_channel(2), None);
    assert_eq!(
        state.sessions.get(&2).unwrap().watching_cameras,
        HashSet::from([3]),
        "what bob watches goes on"
    );
}

/// A gate that takes someone's speech ends their camera and tells them, as it ends a share.
#[tokio::test]
async fn a_camera_ends_when_a_gate_lets_its_sender_only_listen() {
    let (state, _db) = relay_state(AccountsMode::Optional, RegistrationMode::Open).await;
    group(&state, "leads", Some("lead"), &[]).await;
    let (mut ann, _, _) = admin_account(&state, "ann").await;
    let (mut bob, bi) = register(&state, "bob").await;
    give(&state, bi.id, "leads", true).await;
    let deck = create(&mut ann, "deck", false).await;
    ann.send(&admin_op(
        AdminOp::GateSet {
            channel_id: deck,
            gate: ChannelGate {
                groups: Vec::new(),
                speakers: vec!["leads".into()],
            },
        },
        None,
    ))
    .await;
    ann.expect("Gate", admin_answer).await;
    join(&mut bob, deck).await;
    bob.send(&start()).await;
    let bob_sid = *state.account_sessions.get(&bi.id).unwrap();
    bob.expect("CameraStarted", started(bob_sid)).await;

    give(&state, bi.id, "leads", false).await;
    let m = bob
        .expect("CameraRefused", |m| {
            matches!(m, ServerMessage::CameraRefused { .. })
        })
        .await;
    assert!(
        matches!(&m, ServerMessage::CameraRefused { reason } if reason == CAMERA_NOW_LISTEN_ONLY),
        "{m:?}"
    );
    assert_eq!(state.camera_channel(bob_sid), None);
}

/// A stop is never over a budget: one dropped would leave the camera shown as on to the room
/// after its sender closed it. A start is (it tells the room), and is answered when over it.
#[tokio::test]
async fn a_camera_stop_goes_through_whatever_the_budget() {
    let state = admin_state();
    let mut alice = connect(&state, "alice", LO).await; // user 1
    let mut bob = connect(&state, "bob", LO).await; // user 2
    let room = create(&mut alice, "room", false).await;
    join(&mut bob, room).await;
    alice.send(&start()).await;
    bob.expect("CameraStarted", started(1)).await;
    // Spend the "something about me changed" budget
    for i in 0..20 {
        alice
            .send(&ClientMessage::SetMuted { muted: i % 2 == 0 })
            .await;
    }
    alice.send(&ClientMessage::StopCamera).await;
    bob.expect("CameraStopped", stopped(1)).await;
    assert_eq!(state.camera_channel(1), None);
    // A start over the budget is answered, so the app closes the camera it opened for it
    alice.send(&start()).await;
    let m = alice
        .expect("CameraRefused", |m| {
            matches!(m, ServerMessage::CameraRefused { .. })
        })
        .await;
    assert!(
        matches!(&m, ServerMessage::CameraRefused { reason } if reason == super::super::camera::TOO_FAST),
        "{m:?}"
    );
}
