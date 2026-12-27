//! Screen shares (`session/share.rs`).

use super::*;
use crate::session::share::tell_watch_ended;
use voipc_relay_rate::RateLimiter;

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

/// Alice sends one message and gets back the first answer about a share that is to her alone.
async fn asked(c: &mut Client, msg: &ClientMessage) -> ServerMessage {
    c.send(msg).await;
    c.expect("a word about a share", |m| {
        matches!(
            m,
            ServerMessage::WatchingScreenShare { .. }
                | ServerMessage::WatchRefused { .. }
                | ServerMessage::StoppedWatchingScreenShare { .. }
                | ServerMessage::ScreenShareError { .. }
        )
    })
    .await
}

/// A stop of a watch that is no more, or never was, is answered as the watch's end, and never as
/// `ScreenShareError`: the app reads that one as the end of its own share. Here the one who stops
/// shares too, and her share goes on.
#[tokio::test]
async fn a_stop_of_a_watch_that_is_no_more_is_no_word_about_ones_own_share() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    let mut bob = connect(&state, "bob", lo).await; // user 2
    let room = create(&mut alice, "room", false).await;
    bob.send(&ClientMessage::JoinChannel {
        channel_id: room,
        password: None,
    })
    .await;
    bob.expect(
        "UserList",
        |m| matches!(m, ServerMessage::UserList { channel_id: c, .. } if *c == room),
    )
    .await;
    let start = ClientMessage::StartScreenShare {
        source: "portal".into(),
        resolution: 720,
        codec: VideoCodec::H264,
        same_clock: true,
    };
    alice.send(&start).await;
    bob.expect("alice's share", |m| {
        matches!(m, ServerMessage::ScreenShareStarted { user_id: 1, .. })
    })
    .await;
    let is_end = |m: &ServerMessage| matches!(m, ServerMessage::StoppedWatchingScreenShare { reason } if reason == "requested");

    // Nothing watched: she never did, or the relay refused it
    let told = asked(&mut alice, &ClientMessage::StopWatchingScreenShare).await;
    assert!(is_end(&told), "{told:?}");

    // What she watched ended by itself, just before her stop
    bob.send(&start).await;
    alice
        .expect("bob's share", |m| {
            matches!(m, ServerMessage::ScreenShareStarted { user_id: 2, .. })
        })
        .await;
    let watch = |sharer_user_id| ClientMessage::WatchScreenShare {
        sharer_user_id,
        decodes: 0,
    };
    let told = asked(&mut alice, &watch(2)).await;
    assert!(
        matches!(told, ServerMessage::WatchingScreenShare { .. }),
        "{told:?}"
    );
    bob.send(&ClientMessage::StopScreenShare).await;
    alice
        .expect("the end of bob's share", |m| {
            matches!(m, ServerMessage::StoppedWatchingScreenShare { reason } if reason == "sharer_stopped")
        })
        .await;
    let told = asked(&mut alice, &ClientMessage::StopWatchingScreenShare).await;
    assert!(is_end(&told), "{told:?}");

    // Her own share is on all along
    let told = asked(&mut bob, &watch(1)).await;
    assert!(
        matches!(told, ServerMessage::WatchingScreenShare { .. }),
        "{told:?}"
    );
}

/// The budget Start and Stop share with mute and deafen is spent: the share still ends when its
/// sharer says so (the relay kept it, and refused every later start), and a start it drops is
/// answered (the app went on as if it shared).
#[tokio::test]
async fn with_the_budget_spent_a_stop_still_ends_the_share_and_a_start_is_refused_in_words() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut alice = connect(&state, "alice", lo).await; // user 1
    create(&mut alice, "room", false).await;
    let start = ClientMessage::StartScreenShare {
        source: "portal".into(),
        resolution: 720,
        codec: VideoCodec::H264,
        same_clock: true,
    };
    alice.send(&start).await;
    alice
        .expect("the share", |m| {
            matches!(m, ServerMessage::ScreenShareStarted { user_id: 1, .. })
        })
        .await;
    state.sessions.get_mut(&1).unwrap().state_change_rate = RateLimiter::new(0.0, 0.0);
    alice.send(&ClientMessage::StopScreenShare).await;
    alice
        .expect("its end", |m| {
            matches!(m, ServerMessage::ScreenShareStopped { user_id: 1 })
        })
        .await;
    let told = asked(&mut alice, &start).await;
    assert!(
        matches!(&told, ServerMessage::ScreenShareError { reason } if reason.contains("too fast")),
        "{told:?}"
    );
    assert!(!state.sessions.get(&1).unwrap().is_screen_sharing);
}

/// The end of one share reaches its viewers one by one, and one of them may watch the next by
/// then: the message names no sharer, and would end that watch in the app.
#[tokio::test]
async fn the_end_of_a_share_is_not_told_to_a_viewer_that_watches_another_by_now() {
    let state = admin_state();
    let mut bob = connect(&state, "bob", IpAddr::V4(Ipv4Addr::LOCALHOST)).await; // user 1
    settled(&mut bob).await;
    let ended = |reason: &str| ServerMessage::StoppedWatchingScreenShare {
        reason: reason.into(),
    };
    state.sessions.get_mut(&1).unwrap().watching_screenshare = Some(9);
    tell_watch_ended(&state, 1, &ended("the share before"));
    state.sessions.get_mut(&1).unwrap().watching_screenshare = None;
    tell_watch_ended(&state, 1, &ended("the share watched"));
    let told = bob
        .expect("the end of a watch", |m| {
            matches!(m, ServerMessage::StoppedWatchingScreenShare { .. })
        })
        .await;
    assert!(
        matches!(&told, ServerMessage::StoppedWatchingScreenShare { reason } if reason == "the share watched"),
        "{told:?}"
    );
}
