//! Fuzz targets: bytes a peer or the relay controls, through every parser of
//! this crate. `fuzz/fuzz_targets/<name>.rs` calls `fuzz_<name>` under
//! cargo-fuzz; the test below replays `fuzz/regressions/<name>/*` on stable,
//! so an input that once crashed stays a test.

use crate::{codec, pool, video, voice, ws};
use bytes::BytesMut;

/// Client and server messages, the edge pool's (1.15), and the length-prefixed frames
/// around them.
pub fn fuzz_codec(data: &[u8]) {
    let _ = codec::decode_client_msg(data);
    let _ = codec::decode_server_msg(data);
    let _ = pool::decode_edge_msg(data);
    let _ = pool::decode_core_msg(data);
    let _ = pool::decode_viewer_msg(data);
    let _ = pool::decode_edge_view_msg(data);
    let _ = pool::decode_ticket_body(data);
    let _ = pool::hello_version(data);
    let _ = pool::refused_version(data);
    let mut buf = BytesMut::from(data);
    loop {
        let before = buf.len();
        match codec::try_decode_frame(&mut buf) {
            Ok(Some(_)) => assert!(
                buf.len() < before,
                "a frame was read without consuming bytes"
            ),
            _ => break,
        }
    }
}

/// An older relay's messages, as the app reads them through `compat` for each protocol it
/// still talks to (W3-35: `fuzz_codec` reached today's decoders only), and today's client
/// messages as the app writes them for such a relay (the older shapes, the refusals).
pub fn fuzz_compat(data: &[u8]) {
    let ours = codec::decode_client_msg(data).ok();
    for proto in crate::compat::OLDEST_RELAY_PROTOCOL..codec::PROTOCOL_VERSION {
        let _ = crate::compat::decode_server_msg_from(data, proto);
        if let Some(msg) = &ours {
            if let Ok(frames) = crate::compat::encode_client_msg_for(msg, proto) {
                for f in frames {
                    assert!(f.len() <= 4 + codec::MAX_MSG_SIZE as usize);
                }
            }
        }
    }
}

/// Voice, position, video and screen-audio packets as the relay forwards them.
pub fn fuzz_media_packets(data: &[u8]) {
    if let Ok(p) = voice::VoicePacket::from_bytes(data) {
        p.to_bytes();
    }
    let _ = voice::PositionPayload::from_bytes(data);
    if let Ok(p) = video::VideoPacket::from_bytes(data) {
        p.to_bytes();
    }
    if let Ok(p) = video::ScreenShareAudioPacket::from_bytes(data) {
        p.to_bytes();
    }
    for record in video::stream_records(data) {
        assert!(record.len() <= video::MAX_STREAM_RECORD_SIZE);
    }
}

/// A viewer's side of a share: length-prefixed records off a QUIC stream, in
/// two reads (so a record split across reads is covered), grouped by frame
/// and reassembled.
pub fn fuzz_video_assembly(data: &[u8]) {
    let mut reader = video::RecordReader::default();
    let mut grouper = video::FrameGrouper::default();
    let mut assembler = video::FrameAssembler::new();
    let cut = data.first().map_or(0, |&b| b as usize % (data.len() + 1));
    for part in [&data[..cut], &data[cut..]] {
        for record in reader.push(part) {
            let _ = grouper.place(&record);
            if let Ok(packet) = video::VideoPacket::from_bytes(&record) {
                // Records, not packets, bound a fragment here: a peer's may
                // be up to 1500 bytes, past the 1280 a sharer sends (S-049)
                for frame in assembler.add_fragment(&packet, 0) {
                    assert!(
                        frame.data.len()
                            <= video::MAX_FRAGMENTS_PER_FRAME * video::MAX_STREAM_RECORD_SIZE
                    );
                }
            }
        }
    }
    // What waited is given up in the end, within the same bound
    for frame in assembler.poll(u64::MAX / 2) {
        assert!(frame.data.len() <= video::MAX_FRAGMENTS_PER_FRAME * video::MAX_STREAM_RECORD_SIZE);
    }
}

/// The TCP fallback's WebSocket: a frame in either direction, the decoder
/// that strings frames into messages, and the upgrade request.
pub fn fuzz_ws(data: &[u8]) {
    const MAX: usize = 64 * 1024;
    for from_client in [true, false] {
        if let Ok(Some((_, used))) = ws::parse_frame(data, from_client, MAX) {
            assert!(used <= data.len());
        }
        let mut decoder = ws::Decoder::new(from_client, MAX);
        decoder.feed(data);
        while let Ok(Some(_)) = decoder.next() {}
    }
    let head = &data[..data.len().min(8192)];
    if let Some(end) = ws::find_header_end(head) {
        if let Ok(text) = std::str::from_utf8(&head[..end]) {
            let _ = ws::parse_upgrade(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Edge inputs, a valid one, and every file in fuzz/regressions/<target>/.
    fn replay(target: &str, valid: &[u8], f: fn(&[u8])) {
        for input in [&[][..], &[0xff; 64], &[0; 64], valid] {
            f(input);
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/regressions")
            .join(target);
        for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            f(&std::fs::read(file.path()).unwrap());
        }
    }

    /// S-049: 255 fragments in records of the largest size a stream takes
    /// make a frame past 255 * 1280, and that is no bug.
    #[test]
    fn a_frame_of_the_largest_records_is_no_crash() {
        let payload = video::MAX_STREAM_RECORD_SIZE - video::VIDEO_HEADER_SIZE;
        let packets = video::fragment_frame(
            &vec![7; video::MAX_FRAGMENTS_PER_FRAME * payload],
            true,
            1,
            2,
            3,
            payload,
        );
        assert_eq!(packets.len(), video::MAX_FRAGMENTS_PER_FRAME);
        let records: Vec<u8> = packets
            .iter()
            .flat_map(|p| {
                let b = p.to_bytes();
                assert_eq!(b.len(), video::MAX_STREAM_RECORD_SIZE);
                [(b.len() as u16).to_be_bytes().to_vec(), b].concat()
            })
            .collect();
        fuzz_video_assembly(&records);
    }

    #[test]
    fn the_fuzz_targets_replay_on_stable() {
        let packets =
            video::fragment_frame(&[7; 3000], true, 1, 2, 3, video::MAX_VIDEO_PAYLOAD_SIZE);
        let records: Vec<u8> = packets
            .iter()
            .flat_map(|p| {
                let b = p.to_bytes();
                [(b.len() as u16).to_be_bytes().to_vec(), b].concat()
            })
            .collect();
        let ping = codec::encode_client_msg(&crate::messages::ClientMessage::Ping { timestamp: 1 })
            .unwrap();
        replay("codec", &ping, fuzz_codec);
        replay("compat", &ping, fuzz_compat);
        replay(
            "media_packets",
            &voice::VoicePacket::voice(1, 2, vec![1, 2, 3]).to_bytes(),
            fuzz_media_packets,
        );
        replay("video_assembly", &records, fuzz_video_assembly);
        replay(
            "ws",
            b"GET / HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n",
            fuzz_ws,
        );
    }

    /// Protocol 28's messages and the camera's packets, whole and cut short, through the
    /// targets that read them: the codec, compat both ways, the media parsers and assembly.
    #[test]
    fn protocol_28_reaches_the_fuzz_targets() {
        use crate::messages::{ClientMessage, ServerMessage};
        use crate::types::{ChannelInfo, ChannelOptions, VideoCodec};
        let client = [
            ClientMessage::StartCamera {
                codec: VideoCodec::Av1,
                width: 640,
                height: 360,
                same_clock: true,
            },
            ClientMessage::StopCamera,
            ClientMessage::WatchCameras {
                user_ids: vec![1, 2, 3],
                decodes: 0x1f,
            },
            ClientMessage::RequestCameraKeyframe { user_id: 2 },
            ClientMessage::CameraLossReport {
                user_id: 2,
                frames_dropped: 1,
                frames_received: 30,
            },
            ClientMessage::StartScreenShare {
                source: "s".into(),
                resolution: 1080,
                codec: VideoCodec::Av1,
                same_clock: true,
            },
            ClientMessage::WatchScreenShare {
                sharer_user_id: 2,
                decodes: 0x11,
            },
            ClientMessage::SetChannelOptions {
                channel_id: 4,
                options: ChannelOptions {
                    cameras: Some(true),
                    nsfw: Some(true),
                    ..Default::default()
                },
            },
        ];
        let server = [
            ServerMessage::ShareLinkSummary {
                viewers: 3,
                dropped: 1,
                behind: 2,
            },
            ServerMessage::ShareViewerCodecs { codecs: 0x11 },
            ServerMessage::CameraStarted {
                user_id: 2,
                codec: VideoCodec::H264,
                width: 640,
                height: 360,
                same_clock: true,
            },
            ServerMessage::CameraStopped { user_id: 2 },
            ServerMessage::CameraViewerCount {
                count: 4,
                decodes: 1,
            },
            ServerMessage::CameraKeyframeRequested,
            ServerMessage::CameraLinkSummary {
                viewers: 4,
                reporters: 1,
                dropped: 0,
                behind: 1,
            },
            ServerMessage::CameraRefused { reason: "r".into() },
            ServerMessage::WatchingScreenShare {
                sharer_user_id: 2,
                codec: VideoCodec::Av1,
                same_clock: true,
            },
            ServerMessage::ChannelList {
                channels: vec![ChannelInfo::default()],
            },
        ];
        let encoded = client
            .iter()
            .map(|m| codec::encode_client_msg(m).unwrap())
            .chain(server.iter().map(|m| codec::encode_server_msg(m).unwrap()));
        for framed in encoded {
            for input in [&framed[..], &framed[4..], &framed[4..framed.len() - 1]] {
                fuzz_codec(input);
                fuzz_compat(input);
            }
        }
        for key in [false, true] {
            let mut packets =
                video::fragment_frame(&[7; 3000], key, 1, 2, 3, video::MAX_VIDEO_PAYLOAD_SIZE);
            for p in &mut packets {
                p.packet_type = match key {
                    true => video::VideoPacketType::EncryptedCameraKeyframeFragment,
                    false => video::VideoPacketType::EncryptedCameraFragment,
                };
            }
            let records: Vec<u8> = packets
                .iter()
                .flat_map(|p| {
                    let b = p.to_bytes();
                    fuzz_media_packets(&b);
                    [(b.len() as u16).to_be_bytes().to_vec(), b].concat()
                })
                .collect();
            fuzz_video_assembly(&records);
        }
    }
}
