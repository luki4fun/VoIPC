use super::*;

fn header(kind: u8, sender: u32, frame: u32) -> Vec<u8> {
    let mut packet = vec![kind];
    packet.extend_from_slice(&sender.to_be_bytes());
    packet.extend_from_slice(&frame.to_be_bytes());
    packet.extend_from_slice(&[0, 1, 0, 0, 0, 0]);
    packet
}

/// A camera's frame 7 and a share's frame 7 of the same sender are two frames, and the same
/// frame of two senders too: the counters are per stream.
#[test]
fn a_frame_is_known_by_its_sender_and_kind_as_well_as_its_id() {
    let share = FrameKey::of(&header(0x13, 4, 7)).unwrap();
    let share_key = FrameKey::of(&header(0x14, 4, 7)).unwrap();
    let camera = FrameKey::of(&header(0x16, 4, 7)).unwrap();
    let camera_key = FrameKey::of(&header(0x17, 4, 7)).unwrap();
    let other = FrameKey::of(&header(0x16, 5, 7)).unwrap();
    assert_eq!(share, share_key, "a delta and a key fragment of one frame");
    assert_eq!(camera, camera_key);
    assert_ne!(share, camera);
    assert_ne!(camera, other);
    assert_eq!(camera.stream, Stream::camera(4));
    assert_eq!(share.stream, Stream::share(4));
    assert!(camera.stream.is_camera() && !share.stream.is_camera());
    assert_eq!(
        FrameKey::of(&header(0x13, 4, 7)[..VIDEO_HEADER_SIZE - 1]),
        None
    );
}

#[test]
fn only_video_types_have_a_kind() {
    for (byte, kind) in [
        (0x13, Some(Kind::Share)),
        (0x14, Some(Kind::Share)),
        (0x15, None),
        (0x16, Some(Kind::Camera)),
        (0x17, Some(Kind::Camera)),
        (0x18, None),
        (0x05, None),
    ] {
        assert_eq!(Kind::of_type(byte), kind, "0x{byte:02x}");
    }
}
