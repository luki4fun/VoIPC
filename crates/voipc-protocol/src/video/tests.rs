use super::*;

#[test]
fn roundtrip_video_packet() {
    let original = VideoPacket::fragment(true, 42, 1, 0, 3, 1000, vec![1, 2, 3, 4, 5]);
    let bytes = original.to_bytes();
    assert_eq!(bytes.len(), VIDEO_HEADER_SIZE + 5);
    let decoded = VideoPacket::from_bytes(&bytes).unwrap();

    assert_eq!(decoded.packet_type, VideoPacketType::VideoKeyframeFragment);
    assert_eq!(decoded.session_id, 42);
    assert_eq!(decoded.frame_id, 1);
    assert_eq!(decoded.fragment_index, 0);
    assert_eq!(decoded.fragment_count, 3);
    assert_eq!(decoded.timestamp, 1000);
    assert_eq!(decoded.payload, vec![1, 2, 3, 4, 5]);
}

#[test]
fn roundtrip_encrypted_video_packet() {
    let original =
        VideoPacket::encrypted_fragment(false, 42, 9, 1, 2, 77, 5, 0xABCD_1234, vec![1, 2, 3]);
    let bytes = original.to_bytes();
    assert_eq!(bytes.len(), ENCRYPTED_VIDEO_HEADER_SIZE + 3);
    let decoded = VideoPacket::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.packet_type, VideoPacketType::EncryptedVideoFragment);
    assert_eq!(decoded.frame_id, 9);
    assert_eq!(decoded.fragment_index, 1);
    assert_eq!(decoded.fragment_count, 2);
    assert_eq!(decoded.timestamp, 77);
    assert_eq!(decoded.key_id, 5);
    assert_eq!(decoded.stream_id, 0xABCD_1234);
    assert_eq!(decoded.payload, vec![1, 2, 3]);
}

/// The camera's types (protocol 28) carry the share's encrypted header and fragment rules,
/// as a kind of their own.
#[test]
fn camera_packets_are_the_shares_layout_as_their_own_kind() {
    for (byte, key) in [(0x16, false), (0x17, true)] {
        let mut p = VideoPacket::encrypted_fragment(key, 42, 9, 1, 2, 77, 5, 0xABCD_1234, vec![1]);
        p.packet_type = VideoPacketType::from_byte(byte).unwrap();
        let bytes = p.to_bytes();
        assert_eq!(bytes.len(), ENCRYPTED_VIDEO_HEADER_SIZE + 1);
        assert_eq!(bytes[0], byte);
        let back = VideoPacket::from_bytes(&bytes).unwrap();
        assert_eq!(back.packet_type as u8, byte);
        assert_eq!(
            (back.frame_id, back.fragment_index, back.fragment_count),
            (9, 1, 2)
        );
        assert_eq!((back.key_id, back.stream_id), (5, 0xABCD_1234));
        assert!(back.packet_type.is_encrypted());
        assert_eq!(back.packet_type.is_keyframe(), key);
        assert_eq!(back.packet_type.stream_kind(), Some(StreamKind::Camera));
        // Not the share's: the type byte, which the nonce and the AAD take, differs
        let share = VideoPacket::encrypted_fragment(key, 42, 9, 1, 2, 77, 5, 0xABCD_1234, vec![1]);
        assert_eq!(share.packet_type.stream_kind(), Some(StreamKind::Screen));
        assert_ne!(share.to_bytes()[0], byte);
        let mut odd = bytes.clone();
        odd[9] = 2; // fragment index at its count
        assert!(VideoPacket::from_bytes(&odd).is_err());
    }
    // The range reserved for droppable frames is no type yet
    for byte in 0x18..=0x1b {
        assert!(VideoPacketType::from_byte(byte).is_err(), "0x{byte:02x}");
    }
}

/// An assembler takes one sender's frames of one kind: a camera's keyframe after a share's
/// starts it over, so the two sequences of frame ids never mix.
#[test]
fn a_camera_frame_never_joins_a_share_sequence() {
    let mut assembler = FrameAssembler::new();
    let share = VideoPacket::encrypted_fragment(true, 1, 5, 0, 1, 0, 0, 0, vec![1]);
    assert_eq!(add(&mut assembler, &share, 0).len(), 1);
    let mut camera = VideoPacket::encrypted_fragment(false, 1, 6, 0, 1, 0, 0, 0, vec![2]);
    camera.packet_type = VideoPacketType::EncryptedCameraFragment;
    // A delta of another kind is no continuation of the share: nothing before its keyframe
    assert!(add(&mut assembler, &camera, 1).is_empty());
    camera.packet_type = VideoPacketType::EncryptedCameraKeyframeFragment;
    camera.frame_id = 7;
    let frames = add(&mut assembler, &camera, 2);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].data, vec![2]);
}

#[test]
fn packet_too_short() {
    let result = VideoPacket::from_bytes(&[0x10, 0x00]);
    assert!(result.is_err());
}

/// One fragment at `now` ms.
fn add(a: &mut FrameAssembler, p: &VideoPacket, now: u64) -> Vec<AssembledFrame> {
    a.add_fragment(p, now)
}

/// A whole one-fragment frame `id` of sender 1, its payload the id's low byte.
fn whole(key: bool, id: u32) -> VideoPacket {
    VideoPacket::fragment(key, 1, id, 0, 1, id.wrapping_mul(33), vec![id as u8])
}

/// The ids given back, each with its gap flag.
fn ids(frames: &[AssembledFrame]) -> Vec<(u8, bool)> {
    frames.iter().map(|f| (f.data[0], f.gap_before)).collect()
}

#[test]
fn fragment_and_reassemble() {
    // Create a frame larger than one fragment
    let frame_data: Vec<u8> = (0..3000).map(|i| (i % 256) as u8).collect();
    let packets = fragment_frame(&frame_data, true, 1, 0, 500, MAX_VIDEO_PAYLOAD_SIZE);

    assert!(packets.len() > 1);
    assert_eq!(packets[0].fragment_count, packets.len() as u8);

    let mut assembler = FrameAssembler::new();
    let mut out = Vec::new();
    for pkt in &packets {
        assert!(out.is_empty(), "nothing before the last fragment");
        out = add(&mut assembler, pkt, 0);
    }
    assert_eq!(out.len(), 1);
    assert!(out[0].is_keyframe && !out[0].gap_before);
    assert_eq!(out[0].timestamp, 500);
    assert_eq!(out[0].data, frame_data);
}

/// An incomplete frame is waited for while a later one is whole, then given up: the later
/// one carries the gap.
#[test]
fn an_incomplete_frame_is_given_up_after_the_reorder_wait() {
    let mut assembler = FrameAssembler::new();
    assert_eq!(ids(&add(&mut assembler, &whole(true, 0), 0)), [(0, false)]);

    // Only 1 of 2 fragments of frame 1, then frame 2 whole: 2 waits for 1
    let half = VideoPacket::fragment(false, 1, 1, 0, 2, 100, vec![1, 2, 3]);
    assert!(add(&mut assembler, &half, 0).is_empty());
    assert!(add(&mut assembler, &whole(false, 2), 10).is_empty());
    assert_eq!(assembler.deadline(), Some(10 + REORDER_WAIT_MIN_MS));
    assert!(assembler.poll(10 + REORDER_WAIT_MIN_MS - 1).is_empty());

    let out = assembler.poll(10 + REORDER_WAIT_MIN_MS);
    assert_eq!(ids(&out), [(2, true)], "frame 1 is lost, 2 says so");
    assert!(!out[0].is_keyframe);
    assert_eq!(assembler.deadline(), None);
    // Frame 1's other half, later: too late
    let rest = VideoPacket::fragment(false, 1, 1, 1, 2, 100, vec![4]);
    assert!(add(&mut assembler, &rest, 200).is_empty());
}

#[test]
fn assembler_waits_for_keyframe() {
    let mut assembler = FrameAssembler::new();

    // Send a delta frame first: held back, since no keyframe came yet
    assert!(add(&mut assembler, &whole(false, 0), 0).is_empty());
    assert!(!assembler.has_keyframe());

    // Now a keyframe: given back, without a gap (nothing before it is needed)
    assert_eq!(ids(&add(&mut assembler, &whole(true, 1), 0)), [(1, false)]);
    assert!(assembler.has_keyframe());
}

/// Before the first keyframe nothing waits for anything: the keyframe is the start, and the
/// whole frames after it follow it at once.
#[test]
fn frames_after_the_first_keyframe_that_came_before_it_follow_it() {
    let mut assembler = FrameAssembler::new();
    assert!(add(&mut assembler, &whole(false, 6), 0).is_empty());
    assert!(add(&mut assembler, &whole(false, 4), 0).is_empty());
    assert_eq!(
        ids(&add(&mut assembler, &whole(true, 5), 0)),
        [(5, false), (6, false)],
        "4 is before the keyframe: never shown"
    );
}

#[test]
fn assembler_out_of_order() {
    let mut assembler = FrameAssembler::new();
    // 3-fragment keyframe, arrive out of order: 2, 0, 1
    let pkt2 = VideoPacket::fragment(true, 1, 0, 2, 3, 0, vec![30]);
    let pkt0 = VideoPacket::fragment(true, 1, 0, 0, 3, 0, vec![10]);
    let pkt1 = VideoPacket::fragment(true, 1, 0, 1, 3, 0, vec![20]);

    assert!(add(&mut assembler, &pkt2, 0).is_empty());
    assert!(add(&mut assembler, &pkt0, 0).is_empty());
    let out = add(&mut assembler, &pkt1, 0);
    assert_eq!(out.len(), 1);
    assert!(out[0].is_keyframe);
    assert_eq!(out[0].data, vec![10, 20, 30]); // reassembled in index order
}

#[test]
fn assembler_duplicate_fragment() {
    let mut assembler = FrameAssembler::new();
    let pkt0 = VideoPacket::fragment(true, 1, 0, 0, 2, 0, vec![10]);
    let pkt1 = VideoPacket::fragment(true, 1, 0, 1, 2, 0, vec![20]);

    assert!(add(&mut assembler, &pkt0, 0).is_empty());
    // Send pkt0 again: must not count twice
    assert!(add(&mut assembler, &pkt0, 0).is_empty());
    assert_eq!(add(&mut assembler, &pkt1, 0).len(), 1); // completes with 2 unique fragments
}

/// The floor: once frame 9 is shown, an older frame or 9 again (an edge's replay, or
/// the relay's copy across a switch) is not, and 10 is.
#[test]
fn a_frame_behind_the_last_completed_is_dropped() {
    let mut assembler = FrameAssembler::new();
    assert_eq!(add(&mut assembler, &whole(true, 9), 0).len(), 1);

    for late in [whole(false, 7), whole(true, 7), whole(true, 9)] {
        assert!(
            add(&mut assembler, &late, 0).is_empty(),
            "frame {}",
            late.frame_id
        );
    }
    // Nor does an old frame of two fragments start being put together
    let first = VideoPacket::fragment(false, 1, 8, 0, 2, 800, vec![1]);
    let second = VideoPacket::fragment(false, 1, 8, 1, 2, 800, vec![2]);
    assert!(add(&mut assembler, &first, 0).is_empty());
    assert!(add(&mut assembler, &second, 0).is_empty());
    assert_eq!(assembler.deadline(), None, "nothing waits for frame 8");

    assert_eq!(
        ids(&add(&mut assembler, &whole(false, 10), 0)),
        [(10, false)]
    );
    // The floor is 1000 frames: one further back counts as ahead, waits like any frame after
    // a gap, and shows stale content until the next keyframe (THREAT-MODEL, an edge's replay)
    let mut assembler = FrameAssembler::new();
    assert_eq!(add(&mut assembler, &whole(true, 1500), 0).len(), 1);
    assert!(add(&mut assembler, &whole(false, 501), 0).is_empty());
    assert!(add(&mut assembler, &whole(false, 500), 0).is_empty());
    assert_eq!(assembler.poll(REORDER_WAIT_MAX_MS).len(), 1);
}

#[test]
fn assembler_reset() {
    let mut assembler = FrameAssembler::new();
    // Send partial frame
    let pkt = VideoPacket::fragment(true, 1, 0, 0, 2, 0, vec![10]);
    add(&mut assembler, &pkt, 0);
    assembler.reset();

    // After reset, needs keyframe again
    let pkt = VideoPacket::fragment(false, 1, 1, 0, 1, 0, vec![20]);
    assert!(add(&mut assembler, &pkt, 0).is_empty()); // no keyframe yet

    let pkt = VideoPacket::fragment(true, 1, 2, 0, 1, 0, vec![30]);
    assert_eq!(add(&mut assembler, &pkt, 0).len(), 1); // keyframe works
}

#[test]
fn assembler_detects_frame_id_gap() {
    let mut assembler = FrameAssembler::new();
    assert_eq!(ids(&add(&mut assembler, &whole(true, 0), 0)), [(0, false)]);
    // Sequential: no gap
    assert_eq!(ids(&add(&mut assembler, &whole(false, 1), 0)), [(1, false)]);
    // Frame 2 is entirely lost (no fragments arrive at all): 3 waits, then carries the gap
    assert!(add(&mut assembler, &whole(false, 3), 0).is_empty());
    assert_eq!(ids(&assembler.poll(REORDER_WAIT_MIN_MS)), [(3, true)]);
}

/// Frames 10 (key), 12, 11, every byte there, 11 a moment after 12, as a WebTransport
/// endpoint hands two frame streams over that came together (fa1-findings F2): both are
/// given back, in order, and nothing is lost.
#[test]
fn a_frame_overtaken_by_the_next_is_put_back_in_order() {
    let mut a = FrameAssembler::new();
    assert_eq!(ids(&add(&mut a, &whole(true, 10), 0)), [(10, false)]);
    assert!(
        add(&mut a, &whole(false, 12), 5).is_empty(),
        "12 waits for 11"
    );
    assert_eq!(
        ids(&add(&mut a, &whole(false, 11), 6)),
        [(11, false), (12, false)]
    );
    assert_eq!(ids(&add(&mut a, &whole(false, 13), 7)), [(13, false)]);
    assert_eq!(a.deadline(), None);
}

/// Two frames' fragments interleaved, as when two frame streams are read at once: both are
/// put together.
#[test]
fn fragments_of_two_frames_interleaved_both_complete() {
    let mut a = FrameAssembler::new();
    assert_eq!(add(&mut a, &whole(true, 10), 0).len(), 1);
    let frag = |id: u32, idx: u8| VideoPacket::fragment(false, 1, id, idx, 2, id, vec![id as u8]);
    assert!(add(&mut a, &frag(11, 0), 0).is_empty());
    assert!(add(&mut a, &frag(12, 0), 0).is_empty());
    assert_eq!(ids(&add(&mut a, &frag(11, 1), 0)), [(11, false)]);
    assert_eq!(ids(&add(&mut a, &frag(12, 1), 0)), [(12, false)]);
}

/// Feeds `arrivals` ((ms, fragment), in the order they came) to an assembler the way both viewers
/// drive it (the browser's `armReorderTimer` in video.ts, the desktop's receive loop): each
/// deadline that passes before the next fragment is polled at its time. Every frame given back,
/// with the time it was.
fn drive(arrivals: &[(u64, VideoPacket)]) -> Vec<(u64, AssembledFrame)> {
    let mut a = FrameAssembler::new();
    let mut out = Vec::new();
    let poll_until = |a: &mut FrameAssembler, now: u64, out: &mut Vec<(u64, AssembledFrame)>| {
        while let Some(due) = a.deadline().filter(|due| *due <= now) {
            out.extend(a.poll(due).into_iter().map(|f| (due, f)));
        }
    };
    for (at, p) in arrivals {
        poll_until(&mut a, *at, &mut out);
        out.extend(a.add_fragment(p, *at).into_iter().map(|f| (*at, f)));
    }
    poll_until(&mut a, u64::MAX / 2, &mut out);
    out
}

/// The order regression (row 6.3; fa1-findings F2, the analysis' `fa1_frame_order.rs`): a
/// WebTransport endpoint hands frame streams over as their headers are read, so a stream whose
/// first packet was lost comes one resend later, behind the frames after it, and two streams read
/// at once interleave their fragments. Four seconds at 30 fps, three fragments a frame, every 10th
/// frame a round trip (100 ms) late, one 140 ms late, two interleaved, and one that never comes:
/// driven as the viewers drive it, every frame that came is shown, in order, and only the frame
/// after the lost one says a frame is missing, held at most `REORDER_WAIT_MAX_MS`. A window that
/// never waits gives each late frame up (the gap the old assembler flagged at each one: a frozen
/// picture and a keyframe asked for); one that never gives up holds the picture behind the lost
/// frame for good.
#[test]
fn frames_that_come_late_or_interleaved_are_shown_in_order_without_a_gap() {
    const LOST: u32 = 77;
    let frag = |id: u32, idx: u8| {
        VideoPacket::fragment(id == 0, 1, id, idx, 3, id * 33, vec![id as u8, idx])
    };
    let mut arrivals: Vec<(u64, VideoPacket)> = Vec::new();
    for id in 0..120u32 {
        if id == LOST {
            continue;
        }
        let late = match id {
            45 => 140,
            _ if id % 10 == 5 => 100,
            _ => 0,
        };
        let at = id as u64 * 33 + late;
        for idx in 0..3u8 {
            arrivals.push((at + idx as u64, frag(id, idx)));
        }
    }
    // 60 and 61 read at once: their fragments alternate
    for (at, p) in arrivals.iter_mut() {
        if p.frame_id == 61 {
            *at = 60 * 33 + p.fragment_index as u64 * 2 + 1;
        }
        if p.frame_id == 60 {
            *at = 60 * 33 + p.fragment_index as u64 * 2;
        }
    }
    arrivals.sort_by_key(|(at, p)| (*at, p.frame_id, p.fragment_index));

    let shown = drive(&arrivals);
    let ids: Vec<u32> = shown.iter().map(|(_, f)| f.timestamp / 33).collect();
    let want: Vec<u32> = (0..120).filter(|id| *id != LOST).collect();
    assert_eq!(ids, want, "every frame that came, once, in order");
    for (at, f) in &shown {
        let id = f.timestamp / 33;
        assert_eq!(
            f.gap_before,
            id == LOST + 1,
            "frame {id}: only the one after the lost frame flags a gap"
        );
        assert_eq!(
            f.data,
            [id as u8, 0, id as u8, 1, id as u8, 2],
            "frame {id} put together in fragment order"
        );
        if id == LOST + 1 {
            // Whole at its own arrival, held for the lost one no longer than the longest wait
            let whole_at = id as u64 * 33 + 2;
            assert!(
                *at <= whole_at + REORDER_WAIT_MAX_MS,
                "frame {id} held {} ms",
                at - whole_at
            );
        }
    }
}

/// The wait runs from the missing frame's last progress: a frame still arriving is waited
/// for, one that stopped is given up.
#[test]
fn a_frame_still_arriving_is_waited_for() {
    let mut a = FrameAssembler::new();
    assert_eq!(add(&mut a, &whole(true, 10), 0).len(), 1);
    let part = |idx: u8| VideoPacket::fragment(false, 1, 11, idx, 3, 11, vec![idx]);
    assert!(add(&mut a, &part(0), 0).is_empty());
    assert!(add(&mut a, &whole(false, 12), 10).is_empty());
    assert_eq!(a.deadline(), Some(10 + REORDER_WAIT_MIN_MS));
    assert!(add(&mut a, &part(1), 100).is_empty());
    assert_eq!(a.deadline(), Some(100 + REORDER_WAIT_MIN_MS));
    assert!(a.poll(100 + REORDER_WAIT_MIN_MS - 1).is_empty());
    assert_eq!(ids(&a.poll(100 + REORDER_WAIT_MIN_MS)), [(12, true)]);
    assert!(add(&mut a, &part(2), 300).is_empty(), "11 is too late now");
}

/// A keyframe needs nothing before it: whole, it is given back at once, and the frames it
/// skipped are a gap (counted as today), never waited for.
#[test]
fn a_keyframe_never_waits() {
    let mut a = FrameAssembler::new();
    assert_eq!(add(&mut a, &whole(true, 10), 0).len(), 1);
    assert!(add(&mut a, &whole(false, 12), 0).is_empty());
    let out = add(&mut a, &whole(true, 13), 1);
    assert_eq!(ids(&out), [(13, true)]);
    assert!(out[0].is_keyframe);
    assert_eq!(a.deadline(), None);
    assert!(
        add(&mut a, &whole(false, 11), 2).is_empty(),
        "11 and 12 are past"
    );
}

/// The wait follows how late frames came lately: twice the longest, within its bounds.
#[test]
fn the_reorder_wait_follows_lateness_within_its_bounds() {
    let mut a = FrameAssembler::new();
    assert_eq!(a.reorder_wait(), REORDER_WAIT_MIN_MS);
    assert_eq!(add(&mut a, &whole(true, 0), 0).len(), 1);
    // 2 whole at 1000, 1 at 1100: 100 ms late
    assert!(add(&mut a, &whole(false, 2), 1000).is_empty());
    assert_eq!(add(&mut a, &whole(false, 1), 1100).len(), 2);
    assert_eq!(a.reorder_wait(), 200);
    // 4 at 2000, 3 at 2350: past the bound
    assert!(add(&mut a, &whole(false, 4), 2000).is_empty());
    assert_eq!(add(&mut a, &whole(false, 3), 2350).len(), 2);
    assert_eq!(a.reorder_wait(), REORDER_WAIT_MAX_MS);
}

/// What waits is bounded: past `MAX_HELD_FRAMES` frames held, the missing one is given up.
#[test]
fn what_waits_is_bounded() {
    let mut a = FrameAssembler::new();
    assert_eq!(add(&mut a, &whole(true, 0), 0).len(), 1);
    // Frame 1 never comes
    let mut out = Vec::new();
    for id in 2..2 + MAX_HELD_FRAMES as u32 {
        assert!(add(&mut a, &whole(false, id), 0).is_empty());
    }
    out.extend(add(&mut a, &whole(false, 2 + MAX_HELD_FRAMES as u32), 0));
    assert_eq!(out.len(), MAX_HELD_FRAMES + 1);
    assert!(out[0].gap_before && out[1..].iter().all(|f| !f.gap_before));
    assert!(a.held.is_empty() && a.held_bytes == 0);
}

/// One assembler is one sender's frames of one kind: another sender's start it over, and
/// share audio is not a frame.
#[test]
fn another_sender_starts_the_assembler_over() {
    let mut a = FrameAssembler::new();
    assert_eq!(add(&mut a, &whole(true, 0), 0).len(), 1);
    assert_eq!(a.sender(), Some(1));
    let theirs = |key: bool, id: u32| VideoPacket::fragment(key, 2, id, 0, 1, 0, vec![id as u8]);
    assert!(
        add(&mut a, &theirs(false, 1), 0).is_empty(),
        "waits for 2's keyframe"
    );
    assert_eq!(a.sender(), Some(2));
    assert_eq!(ids(&add(&mut a, &theirs(true, 7), 0)), [(7, false)]);

    let mut audio = whole(true, 8);
    audio.packet_type = VideoPacketType::EncryptedScreenShareAudio;
    assert!(add(&mut a, &audio, 0).is_empty());
    assert_eq!(a.sender(), Some(2));
}

#[test]
fn fragment_frame_single() {
    let data = vec![1u8; 100]; // well under MAX_VIDEO_PAYLOAD_SIZE
    let packets = fragment_frame(&data, false, 1, 0, 0, MAX_VIDEO_PAYLOAD_SIZE);
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].fragment_index, 0);
    assert_eq!(packets[0].fragment_count, 1);
    assert_eq!(packets[0].payload, data);
}

#[test]
fn fragment_frame_exact_mtu() {
    let data = vec![0u8; MAX_VIDEO_PAYLOAD_SIZE];
    let packets = fragment_frame(&data, true, 1, 0, 0, MAX_VIDEO_PAYLOAD_SIZE);
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].to_bytes().len(), MAX_VIDEO_PACKET_SIZE);
}

#[test]
fn fragment_frame_two() {
    let data = vec![0u8; MAX_VIDEO_PAYLOAD_SIZE + 1];
    let packets = fragment_frame(&data, false, 1, 0, 0, MAX_VIDEO_PAYLOAD_SIZE);
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[0].fragment_index, 0);
    assert_eq!(packets[1].fragment_index, 1);
    assert_eq!(packets[0].fragment_count, 2);
    assert_eq!(packets[1].fragment_count, 2);
}

#[test]
fn fragment_frame_consistent_count() {
    let data = vec![0u8; MAX_VIDEO_PAYLOAD_SIZE * 5 + 100];
    let packets = fragment_frame(&data, true, 1, 0, 0, MAX_VIDEO_PAYLOAD_SIZE);
    let expected_count = packets.len() as u8;
    for pkt in &packets {
        assert_eq!(pkt.fragment_count, expected_count);
    }
}

// ── FrameGrouper tests ──

fn grouper_fragment(frame_id: u32, index: u8, count: u8) -> Vec<u8> {
    let mut packet = vec![0x13u8; 5]; // type + session_id
    packet.extend_from_slice(&frame_id.to_be_bytes());
    packet.push(index);
    packet.push(count);
    packet.extend_from_slice(&[0u8; 4]); // timestamp
    packet.push(index); // payload marker
    packet
}

/// Applies placements the way the stream writers do and returns the
/// records of every stream that was opened.
fn group(packets: &[Vec<u8>]) -> Vec<Vec<Vec<u8>>> {
    let mut grouper = FrameGrouper::default();
    let mut streams: Vec<Vec<Vec<u8>>> = Vec::new();
    for packet in packets {
        let place = grouper.place(packet).unwrap();
        if place.new_frame {
            streams.push(Vec::new());
        }
        streams.last_mut().unwrap().push(packet.clone());
    }
    streams
}

#[test]
fn grouper_matches_real_packets() {
    // The grouper's hand-parsed offsets must agree with VideoPacket::to_bytes
    let pkt = VideoPacket::encrypted_fragment(true, 7, 0x01020304, 0, 1, 9, 3, 1, vec![1]);
    let mut grouper = FrameGrouper::default();
    assert_eq!(
        grouper.place(&pkt.to_bytes()),
        Some(Placement {
            new_frame: true,
            last: true
        })
    );
}

#[test]
fn grouper_finishes_on_fragment_count() {
    let mut grouper = FrameGrouper::default();
    assert_eq!(
        grouper.place(&grouper_fragment(1, 0, 2)),
        Some(Placement {
            new_frame: true,
            last: false
        })
    );
    assert_eq!(
        grouper.place(&grouper_fragment(1, 1, 2)),
        Some(Placement {
            new_frame: false,
            last: true
        })
    );
    // The frame is closed: a late duplicate opens a new stream
    assert_eq!(
        grouper.place(&grouper_fragment(1, 1, 2)),
        Some(Placement {
            new_frame: true,
            last: false
        })
    );
}

#[test]
fn grouper_interleaved_frames_become_two_streams() {
    // Frame 7 is cut short by frame 8 arriving, frame 8 completes by count
    let streams = group(&[
        grouper_fragment(7, 0, 3),
        grouper_fragment(7, 1, 3),
        grouper_fragment(8, 0, 2),
        grouper_fragment(8, 1, 2),
    ]);
    assert_eq!(
        streams,
        vec![
            vec![grouper_fragment(7, 0, 3), grouper_fragment(7, 1, 3)],
            vec![grouper_fragment(8, 0, 2), grouper_fragment(8, 1, 2)],
        ]
    );
    // Frame 7's straggler starts a stream of its own
    let mut grouper = FrameGrouper::default();
    for packet in [grouper_fragment(7, 0, 3), grouper_fragment(8, 0, 1)] {
        grouper.place(&packet);
    }
    assert_eq!(
        grouper.place(&grouper_fragment(7, 2, 3)),
        Some(Placement {
            new_frame: true,
            last: false
        })
    );
}

#[test]
fn grouper_short_packets_are_dropped() {
    assert_eq!(
        FrameGrouper::default().place(&[0x13; VIDEO_HEADER_SIZE - 1]),
        None
    );
}

/// A record payload of `MIN_STREAM_RECORD_SIZE + extra` bytes of `fill`.
fn payload(fill: u8, extra: usize) -> Vec<u8> {
    vec![fill; MIN_STREAM_RECORD_SIZE + extra]
}

#[test]
fn stream_records_stop_at_truncation_or_oversize() {
    let mut data = Vec::new();
    data.extend_from_slice(&record(&payload(1, 3)));
    data.extend_from_slice(&((MIN_STREAM_RECORD_SIZE + 5) as u16).to_be_bytes());
    data.extend_from_slice(&[4, 5]); // truncated
    assert_eq!(stream_records(&data), vec![&payload(1, 3)[..]]);

    let mut oversized = Vec::new();
    oversized.extend_from_slice(&((MAX_STREAM_RECORD_SIZE + 1) as u16).to_be_bytes());
    oversized.extend_from_slice(&[0; 2000]);
    assert!(stream_records(&oversized).is_empty());
    assert!(stream_records(&[]).is_empty());
}

// ── RecordReader tests ──

fn record(payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u16).to_be_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

#[test]
fn record_reader_handles_splits_anywhere() {
    // Length prefix split across two pushes
    let mut reader = RecordReader::default();
    let data = record(&payload(1, 3));
    assert!(reader.push(&data[..1]).is_empty());
    assert_eq!(reader.push(&data[1..]), vec![payload(1, 3)]);

    // Record body split across pushes, second record arrives with the tail
    let mut reader = RecordReader::default();
    let mut data = record(&payload(4, 4));
    data.extend_from_slice(&record(&payload(8, 0)));
    assert!(reader.push(&data[..4]).is_empty());
    assert_eq!(reader.push(&data[4..]), vec![payload(4, 4), payload(8, 0)]);

    // Many records in one push, and a partial one left for the next
    let mut reader = RecordReader::default();
    let mut data = Vec::new();
    for i in 0..5u8 {
        data.extend_from_slice(&record(&payload(i, 3)));
    }
    let next = record(&payload(9, 1));
    data.extend_from_slice(&next[..3]);
    assert_eq!(reader.push(&data).len(), 5);
    assert_eq!(reader.push(&next[3..]), vec![payload(9, 1)]);
}

#[test]
fn record_reader_stops_on_bad_length() {
    // Oversized length: broken, and it stays broken
    let mut reader = RecordReader::default();
    let mut data = ((MAX_STREAM_RECORD_SIZE + 1) as u16).to_be_bytes().to_vec();
    data.extend_from_slice(&[0; 2000]);
    assert!(reader.push(&data).is_empty());
    assert!(reader.is_broken());
    assert!(reader.push(&record(&payload(1, 3))).is_empty());

    // Zero length, after a good record
    let mut reader = RecordReader::default();
    let mut data = record(&payload(9, 0));
    data.extend_from_slice(&0u16.to_be_bytes());
    data.extend_from_slice(&record(&payload(10, 0)));
    assert_eq!(reader.push(&data), vec![payload(9, 0)]);
    assert!(reader.is_broken());
}

/// S-043: a record shorter than a video header is not a packet, and
/// breaks the stream like an empty one; both readers agree.
#[test]
fn a_record_shorter_than_a_header_breaks_the_stream() {
    let mut data = record(&payload(1, 0));
    data.extend_from_slice(&record(&[2; MIN_STREAM_RECORD_SIZE - 1]));
    data.extend_from_slice(&record(&payload(3, 0)));
    let mut reader = RecordReader::default();
    assert_eq!(reader.push(&data), vec![payload(1, 0)]);
    assert!(reader.is_broken());
    assert_eq!(stream_records(&data), vec![&payload(1, 0)[..]]);
}

/// S-043: one read's records cost time in proportion to its bytes. The
/// reader drained its buffer once per record, which is quadratic: 8 MiB
/// (a frame stream's cap at the relay) of the smallest records took tens
/// of seconds.
#[test]
fn a_read_full_of_small_records_takes_linear_time() {
    let one = record(&payload(7, 0));
    let count = 8 * 1024 * 1024 / one.len();
    let data = one.repeat(count);
    let started = std::time::Instant::now();
    let records = RecordReader::default().push(&data);
    assert_eq!(records.len(), count);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn record_reader_matches_stream_records() {
    let mut data = Vec::new();
    for (fill, extra) in [(1, 3), (4, 0), (5, 2)] {
        data.extend_from_slice(&record(&payload(fill, extra)));
    }
    // A truncated tail: neither emits it
    data.extend_from_slice(&((MIN_STREAM_RECORD_SIZE + 9) as u16).to_be_bytes());
    data.extend_from_slice(&[7, 8]);

    let expected: Vec<Vec<u8>> = stream_records(&data)
        .into_iter()
        .map(|r| r.to_vec())
        .collect();
    assert_eq!(expected.len(), 3);
    assert_eq!(RecordReader::default().push(&data), expected);
}

// ── ScreenShareAudioPacket tests ──

#[test]
fn roundtrip_screen_audio_packet() {
    let original = ScreenShareAudioPacket::new(42, 100, 5000, vec![1, 2, 3, 4, 5]);
    let bytes = original.to_bytes();
    assert_eq!(bytes[0], 0x12);
    assert_eq!(bytes.len(), SCREEN_AUDIO_HEADER_SIZE + 5);

    let decoded = ScreenShareAudioPacket::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.session_id, 42);
    assert_eq!(decoded.sequence, 100);
    assert_eq!(decoded.timestamp, 5000);
    assert_eq!(decoded.opus_data, vec![1, 2, 3, 4, 5]);
}

#[test]
fn roundtrip_encrypted_screen_audio_packet() {
    let original = ScreenShareAudioPacket::new_encrypted(42, 100, 5000, 9, 0xFEED_F00D, vec![1, 2]);
    let bytes = original.to_bytes();
    assert_eq!(bytes[0], 0x15);
    assert_eq!(bytes.len(), ENCRYPTED_SCREEN_AUDIO_HEADER_SIZE + 2);
    let decoded = ScreenShareAudioPacket::from_bytes(&bytes).unwrap();
    assert!(decoded.encrypted);
    assert_eq!(decoded.key_id, 9);
    assert_eq!(decoded.sequence, 100);
    assert_eq!(decoded.timestamp, 5000);
    assert_eq!(decoded.opus_data, vec![1, 2]);
}

#[test]
fn screen_audio_packet_too_short() {
    let result = ScreenShareAudioPacket::from_bytes(&[0x12, 0x00]);
    assert!(result.is_err());
}

#[test]
fn screen_audio_packet_type_0x12() {
    assert_eq!(
        VideoPacketType::from_byte(0x12).unwrap(),
        VideoPacketType::ScreenShareAudio
    );
}

#[test]
fn screen_audio_not_keyframe() {
    assert!(!VideoPacketType::ScreenShareAudio.is_keyframe());
}

#[test]
fn screen_audio_packet_empty_data() {
    let original = ScreenShareAudioPacket::new(1, 0, 0, vec![]);
    let bytes = original.to_bytes();
    let decoded = ScreenShareAudioPacket::from_bytes(&bytes).unwrap();
    assert!(decoded.opus_data.is_empty());
    assert_eq!(bytes.len(), SCREEN_AUDIO_HEADER_SIZE);
}

// ── Edge case tests (audit fixes) ──

#[test]
fn video_packet_rejects_invalid_fragment_index() {
    // fragment_index=5 >= fragment_count=3 → InvalidFragmentIndex
    let mut pkt = VideoPacket::fragment(false, 1, 0, 0, 3, 0, vec![1, 2]);
    pkt.fragment_index = 5;
    pkt.fragment_count = 3;
    let bytes = pkt.to_bytes();
    let err = VideoPacket::from_bytes(&bytes).unwrap_err();
    assert!(matches!(
        err,
        ProtocolError::InvalidFragmentIndex { index: 5, count: 3 }
    ));
}

#[test]
fn video_packet_allows_zero_fragment_count() {
    // fragment_count=0 with fragment_index=0 passes from_bytes (assembler rejects it)
    let mut pkt = VideoPacket::fragment(false, 1, 0, 0, 1, 0, vec![1]);
    pkt.fragment_count = 0;
    pkt.fragment_index = 0;
    let bytes = pkt.to_bytes();
    assert!(VideoPacket::from_bytes(&bytes).is_ok());
}

#[test]
fn assembler_rejects_zero_fragment_count() {
    let mut assembler = FrameAssembler::new();
    let mut pkt = VideoPacket::fragment(true, 1, 0, 0, 1, 0, vec![1]);
    pkt.fragment_count = 0;
    assert!(add(&mut assembler, &pkt, 0).is_empty());
    assert!(assembler.held.is_empty());
}

#[test]
fn assembler_frame_id_wraparound_gap_detection() {
    let mut assembler = FrameAssembler::new();
    assert_eq!(add(&mut assembler, &whole(true, u32::MAX - 1), 0).len(), 1);
    // Sequential across the wrap: no gap
    assert_eq!(
        ids(&add(&mut assembler, &whole(false, u32::MAX), 0)),
        [(255, false)]
    );
    assert_eq!(ids(&add(&mut assembler, &whole(false, 0), 0)), [(0, false)]);
    // Frame 1 missing: 2 waits, then carries the gap
    assert!(add(&mut assembler, &whole(false, 2), 0).is_empty());
    assert_eq!(ids(&assembler.poll(REORDER_WAIT_MIN_MS)), [(2, true)]);
}

#[test]
fn assembler_old_frame_wraparound() {
    let mut assembler = FrameAssembler::new();
    assert_eq!(add(&mut assembler, &whole(true, 5), 0).len(), 1);
    // Frame u32::MAX (7 behind the next one, 6, in wrapping terms): old, ignored
    assert!(add(&mut assembler, &whole(false, u32::MAX), 0).is_empty());
    assert!(assembler.held.is_empty());
}

#[test]
fn screen_audio_rejects_wrong_packet_type() {
    // Build a valid-length packet but with video fragment type (0x10)
    let mut buf = vec![0u8; SCREEN_AUDIO_HEADER_SIZE + 5];
    buf[0] = 0x10; // VideoFragment, not ScreenShareAudio
    let err = ScreenShareAudioPacket::from_bytes(&buf).unwrap_err();
    assert!(matches!(err, ProtocolError::UnknownPacketType(0x10)));
}

#[test]
fn screen_audio_accepts_both_types() {
    let unenc = ScreenShareAudioPacket::new(1, 0, 0, vec![1, 2, 3]);
    let bytes = unenc.to_bytes();
    assert!(ScreenShareAudioPacket::from_bytes(&bytes).is_ok());

    let enc = ScreenShareAudioPacket::new_encrypted(1, 0, 0, 42, 7, vec![1, 2, 3]);
    let bytes = enc.to_bytes();
    assert!(ScreenShareAudioPacket::from_bytes(&bytes).is_ok());
}
