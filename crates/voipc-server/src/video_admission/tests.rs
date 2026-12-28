use super::*;

use voipc_protocol::video::VideoPacket;

#[test]
fn video_is_admitted_a_whole_frame_at_a_time() {
    // Fragments as a sharer writes them, so the hand-read header offsets
    // are checked against the real encoder.
    let fragment = |key: bool, id: u32, index: u8, count: u8| {
        VideoPacket::encrypted_fragment(key, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
            .to_bytes()
    };
    let plenty = 512;
    let mut admission = VideoAdmission::default();

    assert!(admission.admit(&fragment(false, 1, 0, 3), plenty, || false));
    // A started frame is finished even when the queue has filled up
    assert!(admission.admit(&fragment(false, 1, 1, 3), 0, || false));
    assert!(admission.admit(&fragment(false, 1, 2, 3), 0, || false));

    // A delta may not eat the room the next keyframe needs
    assert!(!admission.admit(
        &fragment(false, 2, 0, 3),
        MAX_FRAGMENTS_PER_FRAME + 2,
        || false
    ));
    // It is dropped whole, not per fragment, and so is every delta after
    // it: none of them decode without it
    assert!(!admission.admit(&fragment(false, 2, 1, 3), plenty, || false));
    assert!(!admission.admit(&fragment(false, 3, 0, 3), plenty, || false));

    // A keyframe needs room for all of itself, and a refused one keeps
    // the drop going
    assert!(!admission.admit(&fragment(true, 4, 0, 200), 199, || false));
    assert!(!admission.admit(&fragment(false, 5, 0, 3), plenty, || false));
    // One that fits ends it, even in a tight queue
    assert!(admission.admit(&fragment(true, 6, 0, 200), 200, || false));
    assert!(admission.admit(&fragment(false, 7, 0, 3), plenty, || false));
}

#[test]
fn a_viewer_that_is_behind_is_refused_deltas_until_a_keyframe_while_it_is_not() {
    // 1.16 row 4.2: by time, not only by room. A viewer whose link cannot carry the share
    // loses frames instead of running seconds behind.
    let fragment = |key: bool, id: u32, index: u8, count: u8| {
        VideoPacket::encrypted_fragment(key, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
            .to_bytes()
    };
    let plenty = 512;
    let mut admission = VideoAdmission::default();

    assert!(admission.admit(&fragment(false, 1, 0, 2), plenty, || false));
    // Behind: the next delta is refused with room to spare, and a frame already let in is
    // finished, whatever the link says now
    assert!(admission.admit(&fragment(false, 1, 1, 2), plenty, || true));
    assert!(!admission.admit(&fragment(false, 2, 0, 2), plenty, || true));
    // Caught up: the deltas still wait for the keyframe they all need
    assert!(!admission.admit(&fragment(false, 3, 0, 2), plenty, || false));
    // A keyframe is let in behind or not: it is what ends a drop
    assert!(admission.admit(&fragment(true, 4, 0, 2), plenty, || true));
    // ... and the deltas after it while the link is not behind
    assert!(admission.admit(&fragment(false, 5, 0, 2), plenty, || false));
    // `behind` is asked only for a delta that would be let in otherwise
    let mut asked = false;
    assert!(!admission.admit(&fragment(false, 6, 0, 2), 1, || {
        asked = true;
        false
    }));
    assert!(!asked, "a refusal for room asked the link too");
}

#[test]
fn a_delta_that_waited_goes_only_with_room_for_a_keyframe_behind_it() {
    // W3f review R4: `decide` lets a delta in only with room for a whole keyframe after it; a
    // delta that waited for its viewer's window leaves that room too, or the keyframe right
    // after it could be refused for room (a drop, and an ask)
    let fragment = |key: bool, id: u32, index: u8, count: u8| {
        Bytes::from(
            VideoPacket::encrypted_fragment(key, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
                .to_bytes(),
        )
    };
    let now = tokio::time::Instant::now();
    let mut admission = VideoAdmission::default();
    // A delta of 3 fragments that does not fit its window waits, whole
    for index in 0..3 {
        let packet = fragment(false, 1, index, 3);
        let verdict = admission.decide(&packet, 512, now, || false, |_| false);
        assert_eq!(verdict, Admit::Waits);
    }
    // Room for itself, but not for a keyframe after it: it keeps waiting
    assert!(admission.ready(|_| true, 3).is_none());
    assert!(admission
        .ready(|_| true, MAX_FRAGMENTS_PER_FRAME + 2)
        .is_none());
    let frame = admission.ready(|_| true, MAX_FRAGMENTS_PER_FRAME + 3);
    assert_eq!(frame.map(|frame| frame.packets.len()), Some(3));
    // A keyframe that waited needs room for itself only
    for index in 0..2 {
        let packet = fragment(true, 2, index, 2);
        let verdict = admission.decide(&packet, 512, now, || false, |_| false);
        assert_eq!(verdict, Admit::Waits);
    }
    assert!(admission.ready(|_| true, 1).is_none());
    assert!(admission.ready(|_| true, 2).is_some());
}

/// Row 6.2: every frame the admission drops is noted once, with its share and why: the rest of
/// a refused frame and a keyframe that passes note nothing.
#[test]
fn each_dropped_frame_is_noted_once_with_its_share_and_why() {
    use crate::video_drops::Why;
    let fragment = |key: bool, id: u32, index: u8, count: u8| {
        Bytes::from(
            VideoPacket::encrypted_fragment(key, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
                .to_bytes(),
        )
    };
    let now = tokio::time::Instant::now();
    let plenty = 512;
    let mut admission = VideoAdmission::default();
    let noted = |admission: &mut VideoAdmission| admission.take_drops().collect::<Vec<_>>();
    let decide =
        |admission: &mut VideoAdmission, packet: &Bytes, room: usize, behind: bool, fits: bool| {
            admission.decide(packet, room, now, || behind, |_| fits)
        };

    // No room for the whole frame: admission; its second fragment notes nothing more
    decide(&mut admission, &fragment(false, 1, 0, 2), 1, false, true);
    decide(
        &mut admission,
        &fragment(false, 1, 1, 2),
        plenty,
        false,
        true,
    );
    assert_eq!(
        noted(&mut admission),
        vec![(Stream::share(7), Why::Admission, 1)]
    );
    // The deltas after it, given up until the keyframe
    decide(
        &mut admission,
        &fragment(false, 2, 0, 1),
        plenty,
        false,
        true,
    );
    decide(
        &mut admission,
        &fragment(false, 3, 0, 1),
        plenty,
        false,
        true,
    );
    assert_eq!(
        noted(&mut admission),
        vec![
            (Stream::share(7), Why::GiveUp, 1),
            (Stream::share(7), Why::GiveUp, 1)
        ]
    );
    // The keyframe passes and notes nothing; a delta while behind is refused for that
    assert_eq!(
        decide(&mut admission, &fragment(true, 4, 0, 1), plenty, true, true),
        Admit::Pass
    );
    decide(
        &mut admission,
        &fragment(false, 5, 0, 1),
        plenty,
        true,
        true,
    );
    assert_eq!(
        noted(&mut admission),
        vec![(Stream::share(7), Why::Behind, 1)]
    );

    // Frames waiting for the window: past two whole frames the deltas go (overflow), and a
    // wait that ran out drops every frame waiting (window)
    let mut admission = VideoAdmission::default();
    let big = MAX_FRAGMENTS_PER_FRAME as u8;
    for id in 10..13 {
        for index in 0..big {
            decide(
                &mut admission,
                &fragment(false, id, index, big),
                plenty * 4,
                false,
                false,
            );
        }
    }
    let overflow = noted(&mut admission);
    assert!(!overflow.is_empty());
    assert!(
        overflow
            .iter()
            .all(|&d| d == (Stream::share(7), Why::Overflow, 1)),
        "{overflow:?}"
    );
    let mut admission = VideoAdmission::default();
    for id in 20..22 {
        decide(
            &mut admission,
            &fragment(false, id, 0, 1),
            plenty,
            false,
            false,
        );
    }
    assert!(noted(&mut admission).is_empty(), "waiting is no drop");
    assert_eq!(admission.drop_all_waiting(), Some(7));
    assert_eq!(
        noted(&mut admission),
        vec![
            (Stream::share(7), Why::Window, 1),
            (Stream::share(7), Why::Window, 1)
        ]
    );
}

/// 1.17: a camera's frames never wait for the viewer's window. One that would wait is refused
/// (yield) and its deltas after it until a keyframe; it starts on a keyframe (a viewer joins a
/// camera mid-stream); and its drops are the camera's, not its sender's share's.
#[test]
fn a_cameras_frame_never_waits_it_yields_until_a_keyframe() {
    use crate::video_drops::Why;
    let fragment = |key: bool, id: u32, index: u8, count: u8| {
        let mut bytes =
            VideoPacket::encrypted_fragment(key, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
                .to_bytes();
        // The camera's types: 0x16 delta, 0x17 key
        bytes[0] = if key { 0x17 } else { 0x16 };
        Bytes::from(bytes)
    };
    let now = tokio::time::Instant::now();
    let plenty = 512;
    let mut admission = VideoAdmission::camera();
    let mut decide =
        |packet: &Bytes, fits: bool| admission.decide(packet, plenty, now, || false, |_| fits);

    // Joined mid-stream: a delta waits for the first keyframe
    assert_eq!(decide(&fragment(false, 1, 0, 2), true), Admit::Refused);
    assert_eq!(decide(&fragment(true, 2, 0, 2), true), Admit::Pass);
    assert_eq!(
        decide(&fragment(true, 2, 1, 2), false),
        Admit::Pass,
        "a frame let in is finished"
    );
    assert_eq!(decide(&fragment(false, 3, 0, 1), true), Admit::Pass);
    // No room beside the share: refused, never kept to wait, and so is a keyframe
    assert_eq!(decide(&fragment(false, 4, 0, 1), false), Admit::Refused);
    assert_eq!(
        decide(&fragment(false, 5, 0, 1), true),
        Admit::Refused,
        "given up to a key"
    );
    assert_eq!(decide(&fragment(true, 6, 0, 1), false), Admit::Refused);
    assert_eq!(decide(&fragment(true, 7, 0, 1), true), Admit::Pass);
    assert!(!admission.is_waiting());
    let noted: Vec<_> = admission.take_drops().collect();
    let camera = Stream::camera(7);
    assert_eq!(
        noted,
        vec![
            (camera, Why::GiveUp, 1),
            (camera, Why::Yield, 1),
            (camera, Why::GiveUp, 1),
            (camera, Why::Yield, 1),
        ]
    );
}

/// The room a camera decides its frame against is what the other cameras' frames let in and not
/// yet whole leave of the queue; a frame whose rest stopped coming (its camera stopped mid-frame)
/// is owed nothing after `OWED_FOR` (cam-a review F7).
#[test]
fn a_cameras_room_is_what_the_others_frames_let_in_still_need() {
    let fragment = |sender: u32, index: u8, count: u8| {
        let mut bytes = VideoPacket::encrypted_fragment(
            true,
            sender,
            1,
            index,
            count,
            0,
            1,
            0x5EED,
            vec![0; 16],
        )
        .to_bytes();
        bytes[0] = 0x17;
        bytes
    };
    let now = tokio::time::Instant::now();
    let mut cameras = CameraAdmissions::default();
    cameras.of(8, now);
    cameras.queued(8, &fragment(8, 0, 30), true, now);
    assert_eq!(
        cameras.room_for(9, 100, now),
        71,
        "29 fragments still to come"
    );
    assert_eq!(
        cameras.room_for(8, 100, now),
        100,
        "its own rest is its frame's"
    );
    cameras.of(8, now);
    cameras.queued(8, &fragment(8, 1, 30), false, now);
    assert_eq!(cameras.room_for(9, 100, now), 72);
    let later = now + OWED_FOR;
    assert_eq!(
        cameras.room_for(9, 100, later),
        100,
        "its camera stopped mid-frame"
    );
}

/// REL-8: the fragments of one waiting keyframe sent again and again, which no app does, grew
/// the relay's memory for as long as its viewer kept the link full.
#[test]
fn a_waiting_keyframe_takes_no_more_fragments_than_it_has() {
    let fragment = |index: u8, count: u8| {
        Bytes::from(
            VideoPacket::encrypted_fragment(true, 7, 1, index, count, 0, 1, 0x5EED, vec![0; 16])
                .to_bytes(),
        )
    };
    let now = tokio::time::Instant::now();
    let mut admission = VideoAdmission::default();
    for _ in 0..2000 {
        // Its count claimed larger halfway changes nothing
        for packet in [fragment(0, 4), fragment(0, 255)] {
            let verdict = admission.decide(&packet, 512, now, || false, |_| false);
            assert_eq!(verdict, Admit::Waits);
        }
    }
    let frame = admission.ready(|_| true, 512).expect("it goes");
    assert_eq!(frame.packets.len(), 4);
}

/// The room is decided on what a frame's first fragment says it has: more of them would pass
/// without end, past the queue and the viewer's window.
#[test]
fn a_frame_passes_no_more_fragments_than_its_first_said_it_has() {
    let fragment = |key: bool, id: u32, index: u8, count: u8| {
        Bytes::from(
            VideoPacket::encrypted_fragment(key, 7, id, index, count, 0, 1, 0x5EED, vec![0; 16])
                .to_bytes(),
        )
    };
    let mut admission = VideoAdmission::default();
    let mut passed = |packet: &Bytes| admission.admit(packet, 512, || false);
    assert!(passed(&fragment(true, 1, 0, 2)) && passed(&fragment(true, 1, 1, 2)));
    for _ in 0..100 {
        // Its count claimed larger halfway changes nothing
        assert!(!passed(&fragment(true, 1, 1, 2)) && !passed(&fragment(true, 1, 1, 255)));
    }
    assert!(passed(&fragment(false, 2, 0, 1)), "no drop starts by it");

    // Nor one that waited and went on its way before it was whole
    let now = tokio::time::Instant::now();
    for index in 0..2 {
        let packet = fragment(true, 3, index, 4);
        let verdict = admission.decide(&packet, 512, now, || false, |_| false);
        assert_eq!(verdict, Admit::Waits);
    }
    let frame = admission.ready(|_| true, 512).expect("it goes");
    assert_eq!(frame.packets.len(), 2);
    let rest: Vec<bool> = (0..4)
        .map(|_| admission.admit(&fragment(true, 3, 2, 4), 512, || false))
        .collect();
    assert_eq!(rest, [true, true, false, false]);
}

/// The room is decided on the length of a frame's first fragment too: a small one in front of
/// large ones made a frame weigh next to nothing.
#[test]
fn a_frame_passes_no_longer_fragments_than_its_first_and_a_short_last_one_may_come_first() {
    let fragment = |id: u32, index: u8, count: u8, len: usize| {
        Bytes::from(
            VideoPacket::encrypted_fragment(true, 7, id, index, count, 0, 1, 0x5EED, vec![0; len])
                .to_bytes(),
        )
    };
    let mut admission = VideoAdmission::default();
    let mut passed = |packet: &Bytes| admission.admit(packet, 512, || false);
    assert!(passed(&fragment(1, 0, 3, 20)));
    assert!(!passed(&fragment(1, 1, 3, 1_200)));
    assert!(passed(&fragment(1, 1, 3, 20)) && passed(&fragment(1, 2, 3, 5)));

    // An honest frame whose short last piece overtook the others, and what it weighs
    let last = fragment(2, 2, 3, 5);
    assert!(passed(&last));
    assert!(passed(&fragment(2, 0, 3, 1_200)) && passed(&fragment(2, 1, 3, 1_200)));
    assert_eq!(frame_bytes(&last), 3 * (MAX_VIDEO_PACKET_SIZE as u64 + 2));
    let alone = fragment(3, 0, 1, 5);
    assert_eq!(
        frame_bytes(&alone),
        alone.len() as u64 + 2,
        "a small frame stays small"
    );

    // Nor one that waits
    let now = tokio::time::Instant::now();
    let mut admission = VideoAdmission::default();
    let mut decide = |packet: Bytes| admission.decide(&packet, 512, now, || false, |_| false);
    assert_eq!(decide(fragment(4, 0, 3, 20)), Admit::Waits);
    assert_eq!(decide(fragment(4, 1, 3, 1_200)), Admit::Refused);
    assert_eq!(decide(fragment(4, 1, 3, 20)), Admit::Waits);
}
