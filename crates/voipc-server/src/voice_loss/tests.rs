use super::*;
use crate::state::test_support::*;
use bytes::Bytes;
use tokio::time::Instant;
use voipc_protocol::voice::VoicePacket;

fn voice(session: SessionId, sequence: u32) -> Bytes {
    Bytes::from(VoicePacket::encrypted_voice(session, sequence, 1, 1, vec![9; 216]).to_bytes())
}

/// The summaries in a control queue: (uplink, listeners, lossy, worst).
async fn summaries(rx: &mut voipc_relay_control::ControlRx) -> Vec<(u16, u32, u32, u16)> {
    let mut out = Vec::new();
    while let Ok(Some(frame)) =
        tokio::time::timeout(std::time::Duration::from_millis(20), rx.recv()).await
    {
        let mut buf = bytes::BytesMut::from(&frame[..]);
        let payload = voipc_protocol::codec::try_decode_frame(&mut buf)
            .unwrap()
            .unwrap();
        match voipc_protocol::codec::decode_server_msg(&payload).unwrap() {
            ServerMessage::VoiceLossSummary {
                uplink_permille,
                listeners,
                lossy_listeners,
                worst_downlink_permille,
            } => out.push((
                uplink_permille,
                listeners,
                lossy_listeners,
                worst_downlink_permille,
            )),
            other => panic!("not a voice-loss summary: {other:?}"),
        }
    }
    out
}

/// End to end on the relay: a talker's voice with a gap in its sequence reaches two
/// listeners, one of whose queues is full; the tick tells the talker its uplink loss
/// and that one listener lost voice here, and tells nobody else anything. A second
/// without voice sends nothing.
#[tokio::test]
async fn the_tick_tells_a_talker_on_air_its_voices_loss() {
    let state = make_state();
    let (alice, alice_sid, _alice_media) = add_user_with_media(&state, "alice");
    let (bob, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    let (carol, carol_sid, _carol_media) = add_user_with_media(&state, "carol");
    put_in_channel(
        &state,
        5,
        &[(alice, alice_sid), (bob, bob_sid), (carol, carol_sid)],
    )
    .await;
    let (tx, mut alice_rx) = voipc_relay_control::control_queue(Default::default());
    state.sessions.get_mut(&alice_sid).unwrap().control_tx = tx;
    let (tx, mut bob_rx) = voipc_relay_control::control_queue(Default::default());
    state.sessions.get_mut(&bob_sid).unwrap().control_tx = tx;

    // 50 sequence numbers, 47 arrive: 6 % uplink loss. Carol's queue (16) fills up
    let sent: Vec<u32> = (0..50).filter(|s| ![10, 11, 30].contains(s)).collect();
    for &s in &sent {
        crate::media::handle_packet(alice_sid, voice(alice_sid, s), &state).await;
        while bob_media.try_recv().is_ok() {}
    }
    tick(&state).await;
    // Carol got 16 of 47 before her queue was full: 31 dropped of 47 = 659 per thousand
    assert_eq!(summaries(&mut alice_rx).await, [(60, 2, 1, 659)]);
    assert!(summaries(&mut bob_rx).await.is_empty());
    // Nobody talked since: no summary
    tick(&state).await;
    assert!(summaries(&mut alice_rx).await.is_empty());
}

/// In a routed channel the summary counts every other member, not only those the game
/// server's table lets hear the talker: a talker never learns who is within its range,
/// silent players included (review F1).
#[tokio::test]
async fn a_routed_channels_summary_does_not_tell_who_is_in_range() {
    let state = make_state();
    let (alice, alice_sid, _alice_media) = add_user_with_media(&state, "alice");
    let (bob, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
    let (carol, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
    put_in_channel(
        &state,
        5,
        &[(alice, alice_sid), (bob, bob_sid), (carol, carol_sid)],
    )
    .await;
    state
        .channels
        .write()
        .await
        .get_mut(&5)
        .unwrap()
        .info
        .routed = true;
    // Only bob is within alice's range
    let mut hear = HashMap::new();
    hear.insert(bob, [alice].into_iter().collect());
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
            Instant::now(),
        )
        .unwrap();
    let (tx, mut alice_rx) = voipc_relay_control::control_queue(Default::default());
    state.sessions.get_mut(&alice_sid).unwrap().control_tx = tx;

    for s in 0..10 {
        crate::media::handle_packet(alice_sid, voice(alice_sid, s), &state).await;
    }
    assert!(
        bob_media.try_recv().is_ok(),
        "the routed listener heard nothing"
    );
    assert!(
        carol_media.try_recv().is_err(),
        "an unrouted member heard alice"
    );
    tick(&state).await;
    assert_eq!(summaries(&mut alice_rx).await, [(0, 2, 0, 0)]);
}

fn window(link: &mut VoiceLink) -> Window {
    link.take().expect("voice this second")
}

#[test]
fn gaps_in_the_sequence_are_uplink_loss() {
    let mut link = VoiceLink::default();
    assert!(link.arrived(100));
    assert!(!link.arrived(101));
    // 102 and 103 lost, 105 lost, 107 comes before 106
    for s in [104, 106, 108, 107, 109] {
        link.arrived(s);
    }
    let w = window(&mut link);
    assert_eq!((w.received, w.missing), (7, 3));
    assert_eq!(w.uplink_permille(), 300);
    // A fresh second, and the talker is on air again with its next packet
    assert!(link.take().is_none());
    assert!(link.arrived(110));
    assert_eq!(window(&mut link).uplink_permille(), 0);
}

#[test]
fn a_new_channel_starts_a_new_count() {
    let mut link = VoiceLink::default();
    for s in 0..10 {
        link.arrived(s);
    }
    // Moved: 15 frames numbered without the new channel's key, never sent
    link.new_channel();
    for s in 25..30 {
        link.arrived(s);
    }
    let w = window(&mut link);
    assert_eq!((w.received, w.missing), (15, 0));
}

#[test]
fn a_late_packet_from_the_second_before_is_not_lost() {
    let mut link = VoiceLink::default();
    link.arrived(1);
    link.arrived(3);
    assert_eq!(window(&mut link).missing, 1);
    link.arrived(2);
    link.arrived(4);
    assert_eq!(window(&mut link).missing, 0);
}

#[test]
fn a_restarted_counter_is_not_loss() {
    let mut link = VoiceLink::default();
    link.arrived(5_000);
    link.arrived(7);
    link.arrived(8);
    link.arrived(u32::MAX);
    link.arrived(0);
    let w = window(&mut link);
    assert_eq!((w.received, w.missing), (5, 0));
}

#[test]
fn the_summary_counts_listeners_not_names() {
    let mut link = VoiceLink::default();
    for s in 0..50 {
        link.arrived(s);
    }
    link.dropped_for(&[7]);
    link.dropped_for(&[7, 9]);
    let w = window(&mut link);
    assert_eq!(w.queue_permille(7), 40);
    assert_eq!(w.queue_permille(9), 20);
    assert_eq!(w.queue_permille(8), 0);
    let counts = |m: ServerMessage| match m {
        ServerMessage::VoiceLossSummary {
            uplink_permille,
            listeners,
            lossy_listeners,
            worst_downlink_permille,
        } => (
            uplink_permille,
            listeners,
            lossy_listeners,
            worst_downlink_permille,
        ),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        counts(summary(&w, &[0, 40, 20, 29, 30, 500])),
        (0, 6, 3, 500)
    );
    // Nobody to hear it: nothing lossy, nothing worst
    assert_eq!(counts(summary(&w, &[])), (0, 0, 0, 0));
}
