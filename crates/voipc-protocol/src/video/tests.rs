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

#[test]
fn packet_too_short() {
    let result = VideoPacket::from_bytes(&[0x10, 0x00]);
    assert!(result.is_err());
}

#[test]
fn fragment_and_reassemble() {
    // Create a frame larger than one fragment
    let frame_data: Vec<u8> = (0..3000).map(|i| (i % 256) as u8).collect();
    let packets = fragment_frame(&frame_data, true, 1, 0, 500, MAX_VIDEO_PAYLOAD_SIZE);

    assert!(packets.len() > 1);
    assert_eq!(packets[0].fragment_count, packets.len() as u8);

    let mut assembler = FrameAssembler::new();
    let mut result = FragmentResult {
        frame: None,
        frame_dropped: false,
    };
    for pkt in &packets {
        result = assembler.add_fragment(pkt);
    }

    assert!(!result.frame_dropped);
    let (reassembled, is_keyframe) = result.frame.expect("frame should be complete");
    assert!(is_keyframe);
    assert_eq!(reassembled, frame_data);
}

#[test]
fn assembler_discards_incomplete_on_new_frame() {
    let mut assembler = FrameAssembler::new();

    // First, send a complete keyframe so has_received_keyframe is set
    let pkt = VideoPacket::fragment(true, 1, 0, 0, 1, 0, vec![10, 20]);
    let result = assembler.add_fragment(&pkt);
    assert!(result.frame.is_some()); // keyframe completes
    assert!(!result.frame_dropped);

    // Send only 1 of 2 fragments for frame 1 (incomplete delta)
    let pkt = VideoPacket::fragment(false, 1, 1, 0, 2, 100, vec![1, 2, 3]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_none());
    assert!(!r.frame_dropped);

    // Now send a complete single-fragment frame 2 — should discard frame 1
    let pkt = VideoPacket::fragment(false, 1, 2, 0, 1, 200, vec![4, 5, 6]);
    let result = assembler.add_fragment(&pkt);
    assert!(result.frame_dropped); // frame 1 was incomplete
    let (data, is_kf) = result.frame.expect("frame 2 should complete");
    assert!(!is_kf);
    assert_eq!(data, vec![4, 5, 6]);
}

#[test]
fn assembler_waits_for_keyframe() {
    let mut assembler = FrameAssembler::new();

    // Send a delta frame first — should be silently dropped since no keyframe yet
    let pkt = VideoPacket::fragment(false, 1, 0, 0, 1, 0, vec![1, 2, 3]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_none());

    // Now send a keyframe
    let pkt = VideoPacket::fragment(true, 1, 1, 0, 1, 100, vec![4, 5, 6]);
    let result = assembler.add_fragment(&pkt);
    assert!(result.frame.is_some());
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

#[test]
fn assembler_out_of_order() {
    let mut assembler = FrameAssembler::new();
    // 3-fragment keyframe, arrive out of order: 2, 0, 1
    let pkt2 = VideoPacket::fragment(true, 1, 0, 2, 3, 0, vec![30]);
    let pkt0 = VideoPacket::fragment(true, 1, 0, 0, 3, 0, vec![10]);
    let pkt1 = VideoPacket::fragment(true, 1, 0, 1, 3, 0, vec![20]);

    assert!(assembler.add_fragment(&pkt2).frame.is_none());
    assert!(assembler.add_fragment(&pkt0).frame.is_none());
    let result = assembler.add_fragment(&pkt1);
    let (data, is_kf) = result.frame.expect("should complete");
    assert!(is_kf);
    assert_eq!(data, vec![10, 20, 30]); // reassembled in index order
}

#[test]
fn assembler_duplicate_fragment() {
    let mut assembler = FrameAssembler::new();
    let pkt0 = VideoPacket::fragment(true, 1, 0, 0, 2, 0, vec![10]);
    let pkt1 = VideoPacket::fragment(true, 1, 0, 1, 2, 0, vec![20]);

    assert!(assembler.add_fragment(&pkt0).frame.is_none());
    // Send pkt0 again — should not break received_count
    assert!(assembler.add_fragment(&pkt0).frame.is_none());
    let result = assembler.add_fragment(&pkt1);
    assert!(result.frame.is_some()); // still completes with 2 unique fragments
}

#[test]
fn assembler_old_frame_ignored() {
    let mut assembler = FrameAssembler::new();
    // Complete keyframe 0 to set has_received_keyframe
    let pkt = VideoPacket::fragment(true, 1, 0, 0, 1, 0, vec![10]);
    assert!(assembler.add_fragment(&pkt).frame.is_some());

    // Start assembling frame 5 (partial — 1 of 2 fragments)
    let pkt = VideoPacket::fragment(false, 1, 5, 0, 2, 0, vec![50]);
    assert!(assembler.add_fragment(&pkt).frame.is_none());

    // Now try frame 3 (older than current_frame_id=5) — should be ignored
    let pkt = VideoPacket::fragment(false, 1, 3, 0, 1, 0, vec![30]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_none());
    assert!(!r.frame_dropped); // old frame ignored, not a drop
}

/// The floor: once frame 9 is shown, an older frame or 9 again (an edge's replay, or
/// the relay's copy across a switch) is not, and 10 is.
#[test]
fn a_frame_behind_the_last_completed_is_dropped() {
    let mut assembler = FrameAssembler::new();
    let frame =
        |id: u32, key: bool| VideoPacket::fragment(key, 1, id, 0, 1, id * 100, vec![id as u8]);
    assert!(assembler.add_fragment(&frame(9, true)).frame.is_some());

    for late in [frame(7, false), frame(7, true), frame(9, true)] {
        let r = assembler.add_fragment(&late);
        assert!(r.frame.is_none(), "frame {}", late.frame_id);
        assert!(!r.frame_dropped);
    }
    // Nor does an old frame of two fragments start being put together
    let first = VideoPacket::fragment(false, 1, 8, 0, 2, 800, vec![1]);
    let second = VideoPacket::fragment(false, 1, 8, 1, 2, 800, vec![2]);
    assert!(assembler.add_fragment(&first).frame.is_none());
    assert!(assembler.add_fragment(&second).frame.is_none());

    let r = assembler.add_fragment(&frame(10, false));
    assert_eq!(r.frame, Some((vec![10], false)));
    assert!(!r.frame_dropped);
    // The window is 1000 frames, as for `current_frame_id`: one further back passes,
    // and shows stale content until the next keyframe (THREAT-MODEL, an edge's replay)
    let mut assembler = FrameAssembler::new();
    assert!(assembler.add_fragment(&frame(1500, true)).frame.is_some());
    assert!(assembler.add_fragment(&frame(501, false)).frame.is_none());
    assert!(assembler.add_fragment(&frame(500, false)).frame.is_some());
}

#[test]
fn assembler_reset() {
    let mut assembler = FrameAssembler::new();
    // Send partial frame
    let pkt = VideoPacket::fragment(true, 1, 0, 0, 2, 0, vec![10]);
    assembler.add_fragment(&pkt);
    assembler.reset();

    // After reset, needs keyframe again
    let pkt = VideoPacket::fragment(false, 1, 1, 0, 1, 0, vec![20]);
    assert!(assembler.add_fragment(&pkt).frame.is_none()); // no keyframe yet

    let pkt = VideoPacket::fragment(true, 1, 2, 0, 1, 0, vec![30]);
    assert!(assembler.add_fragment(&pkt).frame.is_some()); // keyframe works
}

#[test]
fn assembler_detects_frame_id_gap() {
    let mut assembler = FrameAssembler::new();

    // Complete keyframe frame 0
    let pkt = VideoPacket::fragment(true, 1, 0, 0, 1, 0, vec![10]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_some());
    assert!(!r.frame_dropped);

    // Complete delta frame 1 (sequential — no gap)
    let pkt = VideoPacket::fragment(false, 1, 1, 0, 1, 100, vec![20]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_some());
    assert!(!r.frame_dropped); // frame 0→1, no gap

    // Frame 2 is entirely lost (no fragments arrive at all)

    // Complete delta frame 3 — should detect the gap (frame 2 missing)
    let pkt = VideoPacket::fragment(false, 1, 3, 0, 1, 300, vec![40]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_some());
    assert!(r.frame_dropped); // frame 1→3, gap detected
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
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_none());
    assert!(!r.frame_dropped);
}

#[test]
fn assembler_frame_id_wraparound_gap_detection() {
    let mut assembler = FrameAssembler::new();

    // Complete keyframe at frame_id = u32::MAX - 1
    let pkt = VideoPacket::fragment(true, 1, u32::MAX - 1, 0, 1, 0, vec![10]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_some());

    // Complete frame at u32::MAX (sequential, no gap)
    let pkt = VideoPacket::fragment(false, 1, u32::MAX, 0, 1, 100, vec![20]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_some());
    assert!(!r.frame_dropped);

    // Complete frame at 0 (wrapped, sequential, no gap)
    let pkt = VideoPacket::fragment(false, 1, 0, 0, 1, 200, vec![30]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_some());
    assert!(!r.frame_dropped);

    // Complete frame at 2 (gap: frame 1 missing)
    let pkt = VideoPacket::fragment(false, 1, 2, 0, 1, 400, vec![50]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_some());
    assert!(r.frame_dropped);
}

#[test]
fn assembler_old_frame_wraparound() {
    let mut assembler = FrameAssembler::new();

    // Complete keyframe at frame_id 5
    let pkt = VideoPacket::fragment(true, 1, 5, 0, 1, 0, vec![10]);
    assert!(assembler.add_fragment(&pkt).frame.is_some());

    // Start assembling frame 10
    let pkt = VideoPacket::fragment(false, 1, 10, 0, 2, 100, vec![20]);
    assert!(assembler.add_fragment(&pkt).frame.is_none());

    // Frame u32::MAX arrives (behind by 11 in wrapping terms) — should be ignored as old
    let pkt = VideoPacket::fragment(false, 1, u32::MAX, 0, 1, 50, vec![99]);
    let r = assembler.add_fragment(&pkt);
    assert!(r.frame.is_none());
    assert!(!r.frame_dropped);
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
