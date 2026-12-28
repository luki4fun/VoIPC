use super::*;
use crate::state::test_support::*;
use voipc_protocol::types::VideoCodec;
use voipc_protocol::video::{ScreenShareAudioPacket, VideoPacket};
use voipc_protocol::voice::{VoicePacket, ENCRYPTED_VOICE_HEADER_SIZE};

fn encrypted_voice(session_id: u32) -> Bytes {
    Bytes::from(VoicePacket::encrypted_voice(session_id, 1, 1, 0x5EED, vec![9; 40]).to_bytes())
}

#[tokio::test]
async fn ping_is_answered_with_pong_to_sender_only() {
    let state = make_state();
    let (_, alice_sid, mut alice_media) = add_user_with_media(&state, "alice");
    let (_, _bob_sid, mut bob_media) = add_user_with_media(&state, "bob");

    handle_packet(
        alice_sid,
        Bytes::from(VoicePacket::ping(alice_sid, 77).to_bytes()),
        &state,
    )
    .await;

    let pong = VoicePacket::from_bytes(&alice_media.try_recv().unwrap()).unwrap();
    assert_eq!(pong.packet_type, VoicePacketType::Pong);
    assert_eq!(pong.sequence, 77);
    assert!(bob_media.try_recv().is_err());
}

#[tokio::test]
async fn voice_reaches_channel_members_but_not_sender_or_outsiders() {
    let state = make_state();
    let (alice_uid, alice_sid, mut alice_media) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    let (_, _carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;

    let packet = encrypted_voice(alice_sid);
    handle_packet(alice_sid, packet.clone(), &state).await;

    assert_eq!(bob_media.try_recv().unwrap(), packet);
    assert!(alice_media.try_recv().is_err());
    assert!(carol_media.try_recv().is_err());
}

#[tokio::test]
async fn a_listen_only_member_is_not_heard() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
    state
        .sessions
        .get_mut(&alice_sid)
        .unwrap()
        .listen_only
        .insert(5);
    handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
    assert!(
        bob_media.try_recv().is_err(),
        "the gate's listener is dropped"
    );
    // ... in that channel only
    state
        .sessions
        .get_mut(&alice_sid)
        .unwrap()
        .listen_only
        .remove(&5);
    let packet = encrypted_voice(alice_sid);
    handle_packet(alice_sid, packet.clone(), &state).await;
    assert_eq!(bob_media.try_recv().unwrap(), packet);
}

#[tokio::test]
async fn voice_is_dropped_in_general() {
    let state = make_state();
    let (_, alice_sid, _) = add_user_with_media(&state, "alice");
    let (_, _bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    // Both sit in channel 0 by default
    handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
    assert!(bob_media.try_recv().is_err());
}

#[tokio::test]
async fn foreign_session_id_and_plaintext_are_dropped() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;

    // Alice claims bob's session id in the header
    handle_packet(alice_sid, encrypted_voice(bob_sid), &state).await;
    // Plaintext voice (0x01) is never relayed
    handle_packet(
        alice_sid,
        Bytes::from(VoicePacket::voice(alice_sid, 1, vec![1; 40]).to_bytes()),
        &state,
    )
    .await;
    // Too short / too long
    handle_packet(alice_sid, Bytes::from_static(&[0x05, 0, 0, 0, 1]), &state).await;
    handle_packet(
        alice_sid,
        Bytes::from(vec![0x05; MAX_PACKET_SIZE + 1]),
        &state,
    )
    .await;

    assert!(bob_media.try_recv().is_err());
}

fn position_packet(session_id: u32) -> Bytes {
    let payload = vec![0u8; POSITION_PACKET_SIZE - ENCRYPTED_VOICE_HEADER_SIZE];
    Bytes::from(VoicePacket::position(session_id, 1, 1, 0x5EED, payload).to_bytes())
}

async fn set_proximity(state: &ServerState, channel_id: u32, mode: ProximityMode) {
    state
        .channels
        .write()
        .await
        .get_mut(&channel_id)
        .unwrap()
        .info
        .proximity = mode;
}

#[tokio::test]
async fn position_is_relayed_only_in_proximity_channels() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;

    // Off (the default): dropped
    handle_packet(alice_sid, position_packet(alice_sid), &state).await;
    assert!(bob_media.try_recv().is_err());

    // 2d: relayed verbatim
    set_proximity(&state, 5, ProximityMode::TwoD).await;
    let packet = position_packet(alice_sid);
    handle_packet(alice_sid, packet.clone(), &state).await;
    assert_eq!(bob_media.try_recv().unwrap(), packet);
}

#[tokio::test]
async fn malformed_position_is_dropped() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
    set_proximity(&state, 5, ProximityMode::ThreeD).await;

    let oversized =
        Bytes::from(VoicePacket::position(alice_sid, 1, 1, 0x5EED, vec![0u8; 99]).to_bytes());
    handle_packet(alice_sid, oversized, &state).await;
    assert!(bob_media.try_recv().is_err());
}

#[tokio::test]
async fn position_has_its_own_rate_budget() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
    set_proximity(&state, 5, ProximityMode::TwoD).await;

    // Burst past the position limiter (12)
    for _ in 0..30 {
        handle_packet(alice_sid, position_packet(alice_sid), &state).await;
    }
    let relayed = std::iter::from_fn(|| bob_media.try_recv().ok()).count();
    assert!(relayed <= 13, "position limiter let {relayed} through");

    // Voice still has its own budget
    handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
    assert!(bob_media.try_recv().is_ok());
}

async fn set_routed(state: &ServerState, channel_id: u32, routed: bool) {
    state
        .channels
        .write()
        .await
        .get_mut(&channel_id)
        .unwrap()
        .info
        .routed = routed;
}

#[tokio::test]
async fn an_unrouted_channel_forwards_to_everyone_whatever_anyone_asked_for() {
    // Routing is opt-in per channel. In every other channel the relay must
    // behave exactly as it did before it existed — including for a client
    // that sent a filter anyway.
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
    state.routing.set_filter(bob_sid, Some(vec![]));

    let packet = encrypted_voice(alice_sid);
    handle_packet(alice_sid, packet.clone(), &state).await;
    assert_eq!(bob_media.try_recv().unwrap(), packet);
}

#[tokio::test]
async fn a_routed_channel_forwards_only_what_the_listener_asked_for() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    let (carol_uid, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
    put_in_channel(
        &state,
        5,
        &[
            (alice_uid, alice_sid),
            (bob_uid, bob_sid),
            (carol_uid, carol_sid),
        ],
    )
    .await;
    set_routed(&state, 5, true).await;

    // Bob wants alice; carol wants nobody
    state.routing.set_filter(bob_sid, Some(vec![alice_uid]));
    state.routing.set_filter(carol_sid, Some(vec![]));
    handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
    assert!(bob_media.try_recv().is_ok());
    assert!(
        carol_media.try_recv().is_err(),
        "carol was sent a voice she culled"
    );

    // Clearing the filter puts the whole channel back
    state.routing.set_filter(carol_sid, None);
    handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
    assert!(carol_media.try_recv().is_ok());
}

#[tokio::test]
async fn a_game_servers_table_beats_the_client_and_fails_closed_both_ways() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    let (carol_uid, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
    put_in_channel(
        &state,
        5,
        &[
            (alice_uid, alice_sid),
            (bob_uid, bob_sid),
            (carol_uid, carol_sid),
        ],
    )
    .await;
    set_routed(&state, 5, true).await;

    // A patched client asking for everybody gains nothing: the table wins,
    // and carol — whom the game server did not list at all — hears nobody.
    state.routing.set_filter(bob_sid, None);
    state.routing.set_filter(carol_sid, None);
    let mut hear = std::collections::HashMap::new();
    hear.insert(bob_uid, [alice_uid].into_iter().collect());
    hear.insert(alice_uid, [bob_uid].into_iter().collect());
    state
        .routing
        .set_routes(
            5,
            crate::routing::Routes {
                epoch: 1,
                boot: "boot-a".into(),
                ttl: std::time::Duration::from_secs(3),
                hear,
            },
            tokio::time::Instant::now(),
        )
        .unwrap();

    handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
    assert!(
        bob_media.try_recv().is_ok(),
        "a listed pair could not hear each other"
    );
    assert!(
        carol_media.try_recv().is_err(),
        "an unlisted listener heard a voice"
    );

    // And an unlisted *speaker* is heard by nobody either
    handle_packet(carol_sid, encrypted_voice(carol_sid), &state).await;
    assert!(
        bob_media.try_recv().is_err(),
        "an unlisted speaker was forwarded"
    );
}

#[tokio::test]
async fn position_beacons_follow_the_same_rule_as_voice() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
    set_proximity(&state, 5, ProximityMode::ThreeD).await;
    set_routed(&state, 5, true).await;
    state.routing.set_filter(bob_sid, Some(vec![]));

    handle_packet(alice_sid, position_packet(alice_sid), &state).await;
    assert!(
        bob_media.try_recv().is_err(),
        "a position reached somebody whose voice does not"
    );
}

#[tokio::test]
async fn video_goes_to_viewers_only() {
    let state = make_state();
    let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
    let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    let (carol_uid, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
    put_in_channel(
        &state,
        5,
        &[
            (alice_uid, alice_sid),
            (bob_uid, bob_sid),
            (carol_uid, carol_sid),
        ],
    )
    .await;
    state
        .start_screen_share(alice_uid, alice_sid, 5, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state
        .watch_screen_share(bob_uid, bob_sid, alice_uid, 5)
        .await
        .unwrap();

    let packet = Bytes::from(
        VideoPacket::encrypted_fragment(true, alice_sid, 1, 0, 1, 0, 1, 0x5EED, vec![7; 100])
            .to_bytes(),
    );
    handle_packet(alice_sid, packet.clone(), &state).await;

    assert_eq!(bob_media.try_recv().unwrap(), packet);
    assert!(carol_media.try_recv().is_err());
}

/// The types kept for droppable frames go nowhere, and a camera's fragments (protocol 28) go
/// only to the viewers of that sender's camera: never to its share's viewers, never while
/// its camera is off, never to a member who does not watch it.
#[tokio::test]
async fn a_camera_reaches_only_its_viewers_and_reserved_types_reach_nobody() {
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    let (carol_uid, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
    put_in_channel(&state, 5, &[(carol_uid, carol_sid)]).await;
    let camera = |t: u8, frame: u32| {
        let mut packet = VideoPacket::encrypted_fragment(
            t == 0x17,
            alice_sid,
            frame,
            0,
            1,
            0,
            1,
            0x5EED,
            vec![7; 100],
        )
        .to_bytes();
        packet[0] = t;
        Bytes::from(packet)
    };
    for t in 0x16..=0x1bu8 {
        handle_packet(alice_sid, camera(t, 1), &state).await;
        assert!(bob_media.try_recv().is_err(), "0x{t:02x} reached a viewer");
    }
    // Her camera on, Bob watches it and Carol does not
    state
        .start_camera(alice_sid, 5, camera_format())
        .await
        .unwrap();
    state
        .watch_cameras(carol_uid, 5, &[], VideoCodec::H264.bit())
        .await;
    let bob = 2;
    state
        .watch_cameras(bob, 5, &[alice_sid], VideoCodec::H264.bit())
        .await;
    for t in [0x17, 0x16] {
        let packet = camera(t, 2);
        handle_packet(alice_sid, packet.clone(), &state).await;
        assert_eq!(bob_media.try_recv().unwrap(), packet);
        assert!(
            carol_media.try_recv().is_err(),
            "0x{t:02x} reached a member not watching"
        );
    }
    for t in 0x18..=0x1bu8 {
        handle_packet(alice_sid, camera(t, 3), &state).await;
        assert!(bob_media.try_recv().is_err(), "0x{t:02x} reached a viewer");
    }
    // The share itself still goes, to its viewer alone
    let packet = video_fragment(alice_sid);
    handle_packet(alice_sid, packet.clone(), &state).await;
    assert_eq!(bob_media.try_recv().unwrap(), packet);
    assert!(carol_media.try_recv().is_err());
    // Her camera off: its fragments go nowhere again
    state.stop_camera(alice_sid).await.unwrap();
    handle_packet(alice_sid, camera(0x17, 4), &state).await;
    assert!(bob_media.try_recv().is_err());
}

/// A camera's budget is its own: a camera over it costs its sender's share nothing.
#[tokio::test]
async fn a_camera_over_its_budget_leaves_its_senders_share_whole() {
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    state
        .start_camera(alice_sid, 5, camera_format())
        .await
        .unwrap();
    state
        .watch_cameras(2, 5, &[alice_sid], VideoCodec::H264.bit())
        .await;
    state.sessions.get_mut(&alice_sid).unwrap().camera_budget = FrameBudget::new(2.0, 0.001);
    let mut camera_passed = 0;
    for frame in 0..5u32 {
        let mut packet = VideoPacket::encrypted_fragment(
            true,
            alice_sid,
            frame,
            0,
            1,
            0,
            1,
            0x5EED,
            vec![7; 100],
        )
        .to_bytes();
        packet[0] = 0x17;
        handle_packet(alice_sid, Bytes::from(packet), &state).await;
        camera_passed += usize::from(bob_media.try_recv().is_ok());
    }
    assert_eq!(camera_passed, 2);
    let minute = state.video_drops.take_minute(|_| true);
    assert_eq!(
        minute[&crate::video_stream::Stream::camera(alice_sid)]
            .get(crate::video_drops::Why::Budget),
        3
    );
    // The share's own budget is untouched
    for frame in 0..5u32 {
        let packet = Bytes::from(
            VideoPacket::encrypted_fragment(
                false,
                alice_sid,
                100 + frame,
                0,
                1,
                0,
                1,
                0x5EED,
                vec![7; 100],
            )
            .to_bytes(),
        );
        handle_packet(alice_sid, packet.clone(), &state).await;
        assert_eq!(bob_media.try_recv().unwrap(), packet);
    }
}

fn camera_format() -> crate::state::CameraFormat {
    crate::state::CameraFormat {
        codec: VideoCodec::H264,
        width: 640,
        height: 360,
        same_clock: true,
    }
}

/// Alice shares in channel 5 and Bob watches: Alice's session, and Bob's media queue.
async fn alice_shares_to_bob(state: &ServerState) -> (SessionId, mpsc::Receiver<Bytes>) {
    let (alice_uid, alice_sid, _) = add_user_with_media(state, "alice");
    let (bob_uid, bob_sid, bob_media) = add_user_with_media(state, "bob");
    put_in_channel(state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
    state
        .start_screen_share(alice_uid, alice_sid, 5, VideoCodec::H264, 1080)
        .await
        .unwrap();
    state
        .watch_screen_share(bob_uid, bob_sid, alice_uid, 5)
        .await
        .unwrap();
    (alice_sid, bob_media)
}

fn video_fragment(session_id: u32) -> Bytes {
    Bytes::from(
        VideoPacket::encrypted_fragment(false, session_id, 1, 0, 1, 0, 1, 0x5EED, vec![7; 100])
            .to_bytes(),
    )
}

#[tokio::test]
async fn a_held_channels_write_lock_does_not_hold_up_video() {
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    let packet = video_fragment(alice_sid);

    // A join, a leave or a watch elsewhere, in the middle of its change
    let held = state.channels.write().await;
    tokio::time::timeout(
        std::time::Duration::from_millis(100),
        handle_packet(alice_sid, packet.clone(), &state),
    )
    .await
    .expect("the video path waited for the channels lock");
    drop(held);

    assert_eq!(bob_media.try_recv().unwrap(), packet);
}

/// 2.3: a video fragment the relay drops for a viewer whose queue is full breaks that frame,
/// and nothing after it may come to show the gap: the relay asks the sharer for a keyframe.
#[tokio::test]
async fn a_video_fragment_dropped_for_a_viewer_asks_the_sharer_for_a_keyframe() {
    let state = make_state();
    let (alice_sid, _bob_media) = alice_shares_to_bob(&state).await;
    let (tx, mut alice_control) =
        voipc_relay_control::control_queue(std::sync::Arc::new(tokio::sync::Notify::new()));
    state.sessions.get_mut(&alice_sid).unwrap().control_tx = tx;
    async fn asked(rx: &mut voipc_relay_control::ControlRx) -> usize {
        let mut n = 0;
        while let Ok(Some(f)) =
            tokio::time::timeout(std::time::Duration::from_millis(20), rx.recv()).await
        {
            let m = voipc_protocol::codec::decode_server_msg(&f[4..]).expect("a message");
            n += matches!(
                m,
                voipc_protocol::messages::ServerMessage::KeyframeRequested
            ) as usize;
        }
        n
    }
    // Bob's queue holds 16: those go through, and nothing is asked
    for _ in 0..16 {
        handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
    }
    assert_eq!(asked(&mut alice_control).await, 0);
    let bob_link = |state: &ServerState| {
        // Alice's one viewer (a user's session id is their user id)
        let bob = state.share_fans.get(&alice_sid).unwrap().local[0].0;
        state.sessions.get(&bob).unwrap().video_link.clone()
    };
    assert!(!bob_link(&state).dropped_lately(tokio::time::Instant::now()));
    handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
    assert_eq!(asked(&mut alice_control).await, 1, "the 17th was dropped");
    // ... for bob: it counts in alice's link counts (row 4.6)
    assert!(bob_link(&state).dropped_lately(tokio::time::Instant::now()));
}

#[tokio::test]
async fn a_video_fragment_marks_when_the_share_last_sent() {
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    let sent = || {
        state
            .share_fans
            .get(&alice_sid)
            .unwrap()
            .last_packet_ms
            .load(Ordering::Relaxed)
    };
    assert_eq!(sent(), 0, "nothing sent yet");

    // Screen audio is not what a viewer judges an edge by
    let audio = Bytes::from(
        voipc_protocol::video::ScreenShareAudioPacket::new_encrypted(
            alice_sid,
            1,
            0,
            1,
            0x5EED,
            vec![5; 40],
        )
        .to_bytes(),
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    handle_packet(alice_sid, audio.clone(), &state).await;
    assert_eq!(bob_media.try_recv().unwrap(), audio, "audio still goes out");
    assert_eq!(sent(), 0);

    handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
    let first = sent();
    assert!(first > 0);
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
    assert!(sent() > first, "the mark moves with every fragment");
}

#[tokio::test]
async fn a_share_sends_nothing_once_its_sharer_is_out_of_the_channel() {
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    // Into another room before the share there is ended, as a move can leave it
    put_in_channel(&state, 6, &[(alice_sid, alice_sid)]).await;

    handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
    assert!(bob_media.try_recv().is_err());
}

/// 4.5: share sound spends from a budget of its own: a share's video at its budget no longer
/// silences the share's sound.
#[tokio::test]
async fn share_sound_flows_while_the_shares_video_is_over_its_budget() {
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    state.sessions.get_mut(&alice_sid).unwrap().share_budget =
        ShareBudget::with((1.0, 0.001), (100.0, 120.0));
    let frame = |id: u32| {
        Bytes::from(
            VideoPacket::encrypted_fragment(false, alice_sid, id, 0, 1, 0, 1, 0x5EED, vec![7; 100])
                .to_bytes(),
        )
    };
    let sound = Bytes::from(
        ScreenShareAudioPacket::new_encrypted(alice_sid, 1, 0, 1, 0x5EED, vec![1; 40]).to_bytes(),
    );
    handle_packet(alice_sid, frame(1), &state).await;
    handle_packet(alice_sid, frame(2), &state).await;
    handle_packet(alice_sid, sound.clone(), &state).await;
    assert_eq!(bob_media.try_recv().unwrap(), frame(1));
    assert_eq!(
        bob_media.try_recv().unwrap(),
        sound,
        "the sound went with the video's budget"
    );
    assert!(bob_media.try_recv().is_err(), "frame 2 was over the budget");
}

/// 4.5: a fragment no frame has (its index not below its frame's count) reaches no viewer.
#[tokio::test]
async fn a_fragment_past_its_frames_count_reaches_no_viewer() {
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    for (index, count) in [(1, 1), (5, 2), (0, 0)] {
        let packet = VideoPacket::encrypted_fragment(
            false,
            alice_sid,
            1,
            index,
            count,
            0,
            1,
            0x5EED,
            vec![7; 100],
        );
        handle_packet(alice_sid, Bytes::from(packet.to_bytes()), &state).await;
    }
    assert!(bob_media.try_recv().is_err());
    handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
    assert!(bob_media.try_recv().is_ok());
}

/// Row 6.2: the relay counts the video it drops by why and by share, a frame once: one over
/// its sharer's budget (for every viewer), and one whose fragment a viewer's full queue lost,
/// however many of its fragments it lost; the share's total goes when the share ends.
#[tokio::test]
async fn the_video_the_relay_drops_is_counted_a_frame_once_by_why_and_share() {
    use crate::video_drops::Why;
    let state = make_state();
    let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
    let fragment = |id: u32, index: u8, count: u8| {
        Bytes::from(
            VideoPacket::encrypted_fragment(
                false,
                alice_sid,
                id,
                index,
                count,
                0,
                1,
                0x5EED,
                vec![7; 100],
            )
            .to_bytes(),
        )
    };
    // Bob's queue holds 16; frame 1's last two fragments are lost there, frame 2's one
    for index in 0..18 {
        handle_packet(alice_sid, fragment(1, index, 18), &state).await;
    }
    handle_packet(alice_sid, fragment(2, 0, 1), &state).await;
    // A budget of one fragment: frame 3 spends it (and bob's full queue loses it too), frame
    // 4 is over the budget, and the rest of frame 4 goes without spending
    state.sessions.get_mut(&alice_sid).unwrap().share_budget =
        ShareBudget::with((1.0, 0.001), (100.0, 120.0));
    handle_packet(alice_sid, fragment(3, 0, 3), &state).await;
    handle_packet(alice_sid, fragment(4, 0, 3), &state).await;
    handle_packet(alice_sid, fragment(4, 1, 3), &state).await;
    let minute = state.video_drops.take_minute(|_| true);
    let counts = minute[&crate::video_stream::Stream::share(alice_sid)];
    assert_eq!(counts.get(Why::Overflow), 3, "frames 1, 2 and 3, once each");
    assert_eq!(
        counts.get(Why::Budget),
        1,
        "frame 4: the rest of it is not counted again"
    );
    // An edge's feed full at the fan-out (W5 review R4): its frames are lost for every viewer
    // there, the relay's own drop, counted once a frame however many pieces
    while bob_media.try_recv().is_ok() {}
    let alice_uid = state.sessions.get(&alice_sid).unwrap().user_id;
    let (feed_tx, _feed_rx) = mpsc::channel(1);
    state.share_fans.get_mut(&alice_uid).unwrap().feeds = std::sync::Arc::from(vec![feed_tx]);
    state.sessions.get_mut(&alice_sid).unwrap().share_budget = ShareBudget::default();
    for index in 0..3 {
        handle_packet(alice_sid, fragment(5, index, 3), &state).await;
    }
    handle_packet(alice_sid, fragment(6, 0, 2), &state).await;
    handle_packet(alice_sid, fragment(6, 1, 2), &state).await;
    let minute = state.video_drops.take_minute(|_| true);
    assert_eq!(
        minute[&crate::video_stream::Stream::share(alice_sid)].get(Why::Overflow),
        2,
        "frame 5 (its first piece went), frame 6: once each"
    );
    // The share's end tells its whole and forgets it
    state
        .stop_screen_share(alice_sid, alice_sid, 5)
        .await
        .unwrap();
    assert_eq!(state.video_drops.ended(alice_sid), None, "told at the end");
}

/// A share counted at a small picture's rate sends about that, not what the largest may: past
/// it, it is counted at the next rate while the relay has room, and held to its own when not.
#[tokio::test]
async fn a_share_sends_no_more_than_it_is_counted_at() {
    for (mbit, counted) in [(1000, 7500), (3, 2000)] {
        let mut state = make_state();
        let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
        state.media.video_egress_mbit = mbit;
        let ceiling = || async {
            let channels = state.channels.read().await;
            channels[&5].screen_shares[&alice_sid].ceiling_kbps
        };
        // As a share that announced 480 lines starts
        let set = |kbps| {
            state.sessions.get_mut(&alice_sid).unwrap().share_budget = ShareBudget::of(kbps);
        };
        state
            .channels
            .write()
            .await
            .get_mut(&5)
            .unwrap()
            .screen_shares
            .get_mut(&alice_sid)
            .unwrap()
            .ceiling_kbps = 2000;
        set(2000);
        // Two seconds of full fragments, far more than either budget lets through
        let start = std::time::Instant::now();
        let (mut got, mut id) = (0, 0u32);
        while start.elapsed() < std::time::Duration::from_secs(2) {
            for _ in 0..40 {
                id += 1;
                let part = VideoPacket::encrypted_fragment(
                    false,
                    alice_sid,
                    id,
                    0,
                    1,
                    0,
                    1,
                    1,
                    vec![7; 1250],
                );
                handle_packet(alice_sid, Bytes::from(part.to_bytes()), &state).await;
                while let Ok(p) = bob_media.try_recv() {
                    got += p.len();
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let secs = start.elapsed().as_secs_f64();
        assert_eq!(ceiling().await, counted, "{mbit} Mbit/s");
        // 1.6 times what it is counted at, after a burst of 640 KiB. What the largest share
        // may send in fragments alone is 1.5 MB a second
        let most = 640.0 * 1024.0 + secs * counted as f64 * 125.0 * 1.6;
        if counted == 2000 {
            assert!(
                got as f64 <= most * 1.05,
                "{got} bytes went out in {secs} s"
            );
        }
        assert!(got > 600_000, "it goes on sending: {got}");
    }
}
