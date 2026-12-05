//! Host-target round trips through the plain Rust core (the wasm-bindgen
//! layer is a thin wrapper over it). They also prove that the libsignal
//! futures resolve on the first poll and that the Kyber stub is never reached.

use voipc_crypto::file::{self, FileError, MAX_FILE_PLAIN};
use voipc_crypto::{build_aad, media_encrypt, MediaKey, MediaKeyRing};
use voipc_protocol::video::{
    fragment_frame, stream_records, ScreenShareAudioPacket, VideoPacket,
    MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE, MAX_VIDEO_PACKET_SIZE,
};
use voipc_web::media::{self, VideoAssemblerCore};
use voipc_web::signal::SignalCore;

const ALICE: u32 = 1;
const BOB: u32 = 2;

/// A ring holding one freshly minted generation, as a client does once it has
/// the channel's key.
fn ring(channel_id: u32, key_id: u16) -> MediaKeyRing {
    let mut ring = MediaKeyRing::default();
    ring.install(
        MediaKey::generate(channel_id, key_id, ALICE).unwrap(),
        channel_id,
    );
    ring
}

#[test]
fn signal_pairwise_and_group_round_trip() {
    let mut alice = SignalCore::new().unwrap();
    let mut bob = SignalCore::new().unwrap();
    alice.set_own_user_id(ALICE);
    bob.set_own_user_id(BOB);

    let bob_bundle = bob.bundle().unwrap();
    assert_eq!(bob_bundle.prekey_bundle.prekeys.len(), 100);
    assert_eq!(
        bob_bundle.prekey_bundle.kyber_prekey.len(),
        1569,
        "a Kyber1024 last-resort key"
    );
    assert_eq!(
        bob_bundle.identity_key,
        bob_bundle.prekey_bundle.identity_key
    );
    assert_eq!(bob_bundle.prekey_bundle.device_id, 1);
    assert_eq!(bob_bundle.prekey_bundle.signed_prekey_id, 1);

    alice
        .establish_session(BOB, &bob_bundle.prekey_bundle)
        .unwrap();

    let (ct, ty) = alice.encrypt(BOB, b"hello bob").unwrap();
    assert_eq!(ty, 1, "first message is a PreKeySignalMessage");
    assert_eq!(bob.decrypt(ALICE, &ct, ty).unwrap(), b"hello bob");

    // Bob now has a session too and answers with a normal SignalMessage.
    let (ct, ty) = bob.encrypt(ALICE, b"hi alice").unwrap();
    assert_eq!(ty, 2);
    assert_eq!(alice.decrypt(BOB, &ct, ty).unwrap(), b"hi alice");

    // The one-time pre-key Alice used is no longer advertised.
    assert_eq!(bob.bundle().unwrap().prekey_bundle.prekeys.len(), 99);

    // A refill gets ids no key ever had, so none the relay still holds is reused.
    let more = bob.more_prekeys().unwrap();
    assert_eq!(more.len(), 50);
    assert!(more.iter().all(|k| k.id > 100));
    assert_eq!(bob.bundle().unwrap().prekey_bundle.prekeys.len(), 149);

    // Sender keys for channel 5.
    let dist = alice.create_sender_key_distribution(ALICE, 5).unwrap();
    bob.process_sender_key_distribution(ALICE, 5, &dist)
        .unwrap();
    let ct = alice.group_encrypt(ALICE, 5, b"channel text").unwrap();
    assert_eq!(bob.group_decrypt(ALICE, 5, &ct).unwrap(), b"channel text");
}

#[test]
fn voice_packet_round_trip() {
    let mut keys = ring(7, 3);
    let opus = [0x11u8, 0x22, 0x33, 0x44, 0x55];
    let packet = media::build_voice_packet(&keys, 42, 10, &opus).unwrap();
    assert_eq!(packet[0], 0x05);

    let info = media::parse_voice_packet(Some(&mut keys), 7, &packet).unwrap();
    assert_eq!(info.packet_type, 0x05);
    assert_eq!(info.session_id, 42);
    assert_eq!(info.sequence, 10);
    assert_eq!(info.opus.as_deref(), Some(&opus[..]));

    // Encrypted voice needs the key, and another key fails authentication.
    assert!(media::parse_voice_packet(None, 7, &packet).is_err());
    let mut other = ring(7, 3);
    assert!(media::parse_voice_packet(Some(&mut other), 7, &packet).is_err());
    // A generation we no longer hold is refused rather than guessed at.
    assert!(media::parse_voice_packet(Some(&mut ring(7, 4)), 7, &packet).is_err());

    // EOT and ping are header only and need no key.
    let eot = media::parse_voice_packet(None, 7, &media::build_eot_packet(42, 11)).unwrap();
    assert_eq!(
        (eot.packet_type, eot.session_id, eot.sequence),
        (0x02, 42, 11)
    );
    assert!(eot.opus.is_none());
    let ping = media::parse_voice_packet(None, 7, &media::build_ping_packet(42, 12)).unwrap();
    assert_eq!((ping.packet_type, ping.sequence), (0x03, 12));
}

#[test]
fn position_packet_round_trip() {
    let mut keys = ring(7, 3);
    let packet = media::build_position_packet(&keys, 42, 5, 1.5, -2.25, 0.75).unwrap();
    assert_eq!(packet[0], 0x06);
    assert_eq!(packet.len(), voipc_protocol::voice::POSITION_PACKET_SIZE);

    let info = media::parse_position_packet(&mut keys, 7, &packet).unwrap();
    assert_eq!(info.session_id, 42);
    assert_eq!((info.x, info.y, info.z), (1.5, -2.25, 0.75));

    // Wrong key fails authentication, and a voice packet is not a position
    let mut other = ring(7, 3);
    assert!(media::parse_position_packet(&mut other, 7, &packet).is_err());
    let voice = media::build_voice_packet(&keys, 42, 10, &[1, 2, 3]).unwrap();
    assert!(media::parse_position_packet(&mut keys, 7, &voice).is_err());
    assert!(media::parse_voice_packet(Some(&mut keys), 7, &packet).is_err());
}

#[test]
fn screen_audio_round_trip() {
    let mut keys = ring(7, 0);
    let key = keys.current().unwrap();
    let opus = [9u8; 40];
    let aad = build_aad(7, 0x15, 8);
    let stream = keys.stream_id();
    let encrypted = media_encrypt(key, stream, 100, 0, &aad, &opus).unwrap();
    let packet = ScreenShareAudioPacket::new_encrypted(8, 100, 2500, key.key_id, stream, encrypted)
        .to_bytes();

    let info = media::parse_screen_audio_packet(&mut keys, 7, &packet).unwrap();
    assert_eq!(
        (info.session_id, info.sequence, info.timestamp),
        (8, 100, 2500)
    );
    assert_eq!(info.opus, opus);

    // Plaintext screen audio is refused.
    let plain = ScreenShareAudioPacket::new(8, 101, 2520, opus.to_vec()).to_bytes();
    assert!(media::parse_screen_audio_packet(&mut keys, 7, &plain).is_err());
}

#[test]
fn video_fragments_reassemble() {
    let mut keys = ring(7, 0);
    let key = keys.current().unwrap();
    let stream = keys.stream_id();
    let frame: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let (session_id, frame_id, timestamp) = (9, 0, 1234);

    // Encrypted exactly like the native sharer (crates/voipc-share/src/sender.rs).
    let packets: Vec<Vec<u8>> = fragment_frame(
        &frame,
        true,
        session_id,
        frame_id,
        timestamp,
        MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE,
    )
    .into_iter()
    .map(|pkt| {
        let aad = build_aad(key.channel_id, 0x14, session_id);
        let encrypted = media_encrypt(
            key,
            stream,
            frame_id,
            pkt.fragment_index as u32,
            &aad,
            &pkt.payload,
        )
        .unwrap();
        VideoPacket::encrypted_fragment(
            true,
            session_id,
            frame_id,
            pkt.fragment_index,
            pkt.fragment_count,
            timestamp,
            key.key_id,
            stream,
            encrypted,
        )
        .to_bytes()
    })
    .collect();
    assert_eq!(packets.len(), 5);
    assert!(packets.iter().all(|p| p.len() <= MAX_VIDEO_PACKET_SIZE));

    let mut assembler = VideoAssemblerCore::new();
    let (last, rest) = packets.split_last().unwrap();
    for packet in rest {
        let r = assembler.push(&mut keys, 7, packet, 0).unwrap();
        assert!(r.frames.is_empty());
        assert!(r.is_keyframe);
    }
    let r = assembler.push(&mut keys, 7, last, 0).unwrap();
    assert_eq!(r.frames.len(), 1);
    assert_eq!(r.frames[0].data, frame);
    assert!(r.frames[0].is_keyframe);
    assert_eq!(r.frames[0].timestamp, timestamp);
    assert!(!r.frames[0].gap_before);

    // A wrong key fails authentication instead of feeding garbage to the decoder.
    let mut other = ring(7, 0);
    assert!(assembler.push(&mut other, 7, &packets[0], 0).is_err());
}

/// A browser sharer's frame stream must come apart exactly like the native
/// sharer's: `stream_records` splits it, the assembler puts the frame back.
#[test]
fn video_frame_stream_round_trip() {
    let mut keys = ring(7, 2);
    let frame: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let (session_id, frame_id, timestamp) = (9, 4, 777);

    let stream =
        media::build_video_frame_stream(&keys, session_id, frame_id, timestamp, true, &frame)
            .unwrap();
    let records = stream_records(&stream);
    assert_eq!(records.len(), 5);
    assert!(records.iter().all(|r| r.len() <= MAX_VIDEO_PACKET_SIZE));
    // Keyframe fragments, and the native fragmenter agrees on the count
    assert!(records.iter().all(|r| r[0] == 0x14));

    let mut assembler = VideoAssemblerCore::new();
    let (last, rest) = records.split_last().unwrap();
    for record in rest {
        assert!(assembler
            .push(&mut keys, 7, record, 0)
            .unwrap()
            .frames
            .is_empty());
    }
    let r = assembler.push(&mut keys, 7, last, 0).unwrap();
    assert_eq!(r.frames.len(), 1);
    assert_eq!(r.frames[0].data, frame);
    assert!(r.frames[0].is_keyframe);
    assert_eq!(r.frames[0].timestamp, timestamp);

    // A delta frame is tagged 0x13 and reassembles on the same assembler
    let delta = vec![0xABu8; 900];
    let stream = media::build_video_frame_stream(
        &keys,
        session_id,
        frame_id + 1,
        timestamp + 33,
        false,
        &delta,
    )
    .unwrap();
    let records = stream_records(&stream);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0][0], 0x13);
    let r = assembler.push(&mut keys, 7, records[0], 0).unwrap();
    assert_eq!(r.frames.len(), 1);
    assert_eq!(r.frames[0].data, delta);
    assert!(!r.frames[0].is_keyframe);

    // Too big for the 255-fragment wire format: refused, never truncated
    let huge = vec![0u8; MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE * 256];
    assert!(
        media::build_video_frame_stream(&keys, session_id, 2, 0, true, &huge).is_err(),
        "an oversized frame must be refused, not silently cut short"
    );
}

/// The browser sharer's screen audio must parse with the receive path both
/// clients use.
#[test]
fn screen_audio_packet_round_trip() {
    let mut keys = ring(7, 5);
    let opus = [3u8; 60];
    let packet = media::build_screen_audio_packet(&keys, 8, 101, 2540, &opus).unwrap();
    assert_eq!(packet[0], 0x15);

    let info = media::parse_screen_audio_packet(&mut keys, 7, &packet).unwrap();
    assert_eq!(
        (info.session_id, info.sequence, info.timestamp),
        (8, 101, 2540)
    );
    assert_eq!(info.opus, opus);

    // Another key fails authentication instead of playing noise
    let mut other = ring(7, 5);
    assert!(media::parse_screen_audio_packet(&mut other, 7, &packet).is_err());
}

/// The browser's voice packets must decrypt with the native receive path, and
/// the native sender's packets must parse in the browser. Both sides go through
/// the same crates, so this pins the byte layout rather than the crypto: the
/// native steps below are copied from client/src-tauri/src/network.rs
/// (`udp_receiver_task`, `spawn_capture_encode_task`).
#[test]
fn voice_interoperates_with_the_native_client() {
    let channel_id = 7;
    let mut keys = ring(channel_id, 0);
    let key = keys.current().unwrap();
    let stream = keys.stream_id();
    let opus: Vec<u8> = (0..80u8).collect();
    let (session_id, sequence) = (3, 99);

    // Browser sends → native client receives.
    let packet = media::build_voice_packet(&keys, session_id, sequence, &opus).unwrap();
    let header = voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
    assert_eq!(header, 15);
    assert_eq!(packet[0], 0x05);
    assert_eq!(
        u32::from_be_bytes(packet[1..5].try_into().unwrap()),
        session_id
    );
    assert_eq!(
        u32::from_be_bytes(packet[5..9].try_into().unwrap()),
        sequence
    );
    assert_eq!(
        u16::from_be_bytes(packet[9..11].try_into().unwrap()),
        key.key_id
    );
    assert_eq!(
        u32::from_be_bytes(packet[11..15].try_into().unwrap()),
        stream
    );
    let decrypted = voipc_crypto::media_decrypt(
        key,
        stream,
        sequence,
        0,
        &build_aad(channel_id, 0x05, session_id),
        &packet[header..],
    )
    .unwrap();
    assert_eq!(decrypted, opus);

    // Native client sends → browser receives.
    let encrypted = media_encrypt(
        key,
        stream,
        sequence,
        0,
        &build_aad(channel_id, 0x05, session_id),
        &opus,
    )
    .unwrap();
    let native = voipc_protocol::voice::VoicePacket::encrypted_voice(
        session_id, sequence, key.key_id, stream, encrypted,
    )
    .to_bytes();
    let info = media::parse_voice_packet(Some(&mut keys), channel_id, &native).unwrap();
    assert_eq!(info.opus.as_deref(), Some(&opus[..]));
    assert_eq!(info.sequence, sequence);
}

/// A file sealed here opens from what JS hands back (`openFile`): the hash
/// and key as hex, the size as a JS number. Anything else is refused before it
/// reaches the blob, under the name JS will see.
#[test]
fn a_file_round_trips_through_what_js_hands_over() {
    let plain = b"a line of a text file\n".repeat(400);
    let (meta, blob) = file::seal(&plain, true).unwrap();
    assert!(meta.deflated);
    let (hash, key) = (meta.hash_hex(), meta.key_hex());
    let back = voipc_web::file_meta(&hash, &key, meta.size as f64, meta.deflated).unwrap();
    assert_eq!(back, meta);
    assert_eq!(file::open(&back, &blob).unwrap(), plain);

    let size = meta.size as f64;
    let refused = |h: &str, k: &str, s: f64| voipc_web::file_meta(h, k, s, true).err();
    for bad in [f64::NAN, -1.0, 0.5, -0.5] {
        assert_eq!(
            refused(&hash, &key, bad),
            Some(FileError::Malformed),
            "{bad}"
        );
    }
    for big in [f64::INFINITY, MAX_FILE_PLAIN as f64 + 1.0, 2f64.powi(64)] {
        assert_eq!(
            refused(&hash, &key, big),
            Some(FileError::TooLarge),
            "{big}"
        );
    }
    assert_eq!(refused(&hash, &key, -0.0), None, "minus zero is zero");
    assert_eq!(
        refused(&hash.to_uppercase(), &key, size),
        Some(FileError::Malformed)
    );
    assert_eq!(refused(&hash, &key[2..], size), Some(FileError::Malformed));
}

/// What JS hands `envelope` for a forward's label and for an event (JSON
/// text) arrives as the same label and event: the page's own shapes are the
/// ones a reader checks (`Forwarded::checked`, `ChatEvent::checked`).
#[test]
fn a_label_and_an_event_cross_from_js_as_json_text() {
    let fwd = r#"{"name":"ann#0001","at":1700000000000}"#;
    let packed =
        voipc_web::envelope("m1", "look", None, None, None, None, Some(fwd.into()), None).unwrap();
    let m = voipc_crypto::open_envelope(&packed);
    assert_eq!(
        m.extras.fwd,
        Some(voipc_crypto::Forwarded {
            name: "ann#0001".into(),
            at: 1_700_000_000_000,
            report: None
        })
    );
    let report =
        r#"{"name":"dan","at":7,"report":{"channel":"lobby-chat","id":"m1","why":"spam"}}"#;
    let packed = voipc_web::envelope(
        "r1",
        "look",
        None,
        None,
        None,
        None,
        Some(report.into()),
        None,
    )
    .unwrap();
    let mark = voipc_crypto::open_envelope(&packed)
        .extras
        .fwd
        .unwrap()
        .report
        .unwrap();
    assert_eq!(
        (mark.channel.as_str(), mark.why.as_str()),
        ("lobby-chat", "spam")
    );
    let react = r#"{"kind":"react","target":"m1","emoji":"👍","on":true}"#;
    let packed = voipc_web::envelope(
        "e1",
        "",
        Some(60),
        None,
        None,
        None,
        None,
        Some(react.into()),
    )
    .unwrap();
    let m = voipc_crypto::open_envelope(&packed);
    assert_eq!(
        (m.ttl_secs, m.extras.event),
        (
            Some(60),
            Some(voipc_crypto::ChatEvent::React {
                target: "m1".into(),
                emoji: "👍".into(),
                on: true
            })
        )
    );
}

// ── The live path, through what the page holds ───────────────────────────

mod live {
    use serde_json::{json, Value};
    use voipc_crypto::{envelope, open_sealed, LiveOut, Sealed};
    use voipc_protocol::messages::{ClientMessage, ServerMessage};
    use voipc_protocol::types::UserInfo;
    use voipc_web::signal::SignalCore;

    const CH: u32 = 7;
    const NOW: u64 = 1_000_000;

    fn row(user_id: u32, account: Option<[u8; 16]>) -> UserInfo {
        UserInfo {
            user_id,
            username: format!("user{user_id}"),
            channel_id: 0,
            is_muted: false,
            is_deafened: false,
            is_screen_sharing: false,
            is_admin: false,
            shares_history: true,
            account,
            is_moderator: false,
            badges: Vec::new(),
        }
    }

    /// Someone on the live path, following the one channel.
    fn follower(id: u32) -> SignalCore {
        let mut c = SignalCore::new().unwrap();
        joined(&mut c, id);
        c
    }

    fn joined(c: &mut SignalCore, id: u32) {
        c.set_own_user_id(id);
        c.keying.live_start(NOW);
        let out = c.live_frame(
            0,
            &ServerMessage::TextJoined {
                joined: vec![(CH, false, false, 0)],
                refused: vec![],
            },
            NOW,
        );
        assert_eq!(out.entered, vec![CH], "a new one, for its log");
        assert_eq!(out.emit[0].0, "text-joined");
    }

    fn keys_owed(rows: Vec<UserInfo>) -> ServerMessage {
        ServerMessage::KeysOwed {
            channel_id: CH,
            ids: vec![],
            rows,
            more: false,
            refused: false,
        }
    }

    /// A post, as the relay hands it on.
    fn post_to_reader(frame: &ClientMessage, from: u32) -> ServerMessage {
        let ClientMessage::SendEncryptedChannelMessage { ciphertext, .. } = frame else {
            panic!("{frame:?}");
        };
        ServerMessage::TextPost {
            channel_id: CH,
            user_id: from,
            username: format!("user{from}"),
            account: None,
            is_admin: false,
            is_moderator: false,
            ciphertext: ciphertext.clone(),
            timestamp: NOW,
        }
    }

    fn shown(out: &LiveOut) -> Vec<String> {
        out.emit
            .iter()
            .filter(|(name, _)| *name == "channel-chat-message")
            .map(|(_, p)| p["content"].as_str().unwrap().to_string())
            .collect()
    }

    /// Posted, checked, held: then the session a reader opens, and the key behind the post.
    #[test]
    fn a_post_goes_first_the_reader_opens_and_the_key_follows() {
        let (mut w, mut r) = (follower(1), follower(2));

        let out = w.live_post(CH, envelope("m1", "hello", None), NOW).unwrap();
        assert!(matches!(
            out.send[..],
            [ClientMessage::KeyCheck {
                channel_id: CH,
                restart: true
            }]
        ));
        let out = w.live_frame(0, &keys_owed(vec![row(2, None)]), NOW);
        assert_eq!(out.send.len(), 1, "the post, before any key");
        assert!(out.work);
        let held = r.live_frame(0, &post_to_reader(&out.send[0], 1), NOW);
        assert!(held.emit.is_empty(), "nothing shows until it opens");

        let Some(ClientMessage::OpenSessions { targets, .. }) = w.live_next_frame(NOW, false)
        else {
            panic!("the reader opens the session");
        };
        assert_eq!(targets, vec![2]);
        let hello = r.live_frame(
            0,
            &ServerMessage::SessionAsked {
                channel_id: CH,
                from: 1,
                account: None,
                name: "user1".into(),
                bundle: w.bundle().unwrap().prekey_bundle,
            },
            NOW,
        );
        assert_eq!(hello.made, vec![1]);
        let [ClientMessage::SessionHello {
            message_type,
            ciphertext,
            ..
        }] = &hello.send[..]
        else {
            panic!("{:?}", hello.send);
        };
        let out = w.live_frame(
            0,
            &ServerMessage::SessionHello {
                from: 2,
                message_type: *message_type,
                ciphertext: ciphertext.clone(),
            },
            NOW,
        );
        assert_eq!(out.made, vec![2]);
        assert!(out.work);
        let Some(ClientMessage::DistributeSenderKeys { keys, .. }) = w.live_next_frame(NOW, false)
        else {
            panic!("the key, after the hello");
        };
        let (_, message_type, ciphertext) = keys.into_iter().next().unwrap();
        let out = r.live_frame(
            0,
            &ServerMessage::TextKeyReceived {
                channel_id: CH,
                from: 1,
                account: None,
                message_type,
                ciphertext,
            },
            NOW,
        );
        assert_eq!(shown(&out), vec!["hello"], "the held post opens");
    }

    /// A session opened through a writer's ask.
    fn open(writer: &mut SignalCore, writer_id: u32, reader: &mut SignalCore, reader_id: u32) {
        let hello = reader.live_frame(
            0,
            &ServerMessage::SessionAsked {
                channel_id: CH,
                from: writer_id,
                account: None,
                name: "w".into(),
                bundle: writer.bundle().unwrap().prekey_bundle,
            },
            NOW,
        );
        let [ClientMessage::SessionHello {
            message_type,
            ciphertext,
            ..
        }] = &hello.send[..]
        else {
            panic!("no hello: {:?}", hello.send);
        };
        writer.live_frame(
            0,
            &ServerMessage::SessionHello {
                from: reader_id,
                message_type: *message_type,
                ciphertext: ciphertext.clone(),
            },
            NOW,
        );
    }

    #[test]
    fn a_browser_in_a_call_makes_eight_wraps_at_a_time() {
        let mut w = follower(1);
        let mut readers: Vec<(u32, SignalCore)> = (10..19).map(|id| (id, follower(id))).collect();
        w.live_post(CH, envelope("m1", "hello", None), NOW).unwrap();
        w.live_frame(
            0,
            &keys_owed(readers.iter().map(|(id, _)| row(*id, None)).collect()),
            NOW,
        );
        assert!(matches!(
            w.live_next_frame(NOW, true),
            Some(ClientMessage::OpenSessions { .. })
        ));
        for (id, r) in &mut readers {
            open(&mut w, 1, r, *id);
        }
        let sizes: Vec<usize> = std::iter::from_fn(|| match w.live_next_frame(NOW, true) {
            Some(ClientMessage::DistributeSenderKeys { keys, .. }) => Some(keys.len()),
            _ => None,
        })
        .collect();
        assert_eq!(sizes, vec![8, 1]);
    }

    #[test]
    fn a_session_kept_from_before_wraps_at_once() {
        const ACCOUNT: [u8; 16] = [9; 16];
        let (mut w, mut r) = (follower(1), follower(2));
        w.live_post(CH, envelope("m1", "first", None), NOW).unwrap();
        w.live_frame(0, &keys_owed(vec![row(2, Some(ACCOUNT))]), NOW);
        w.live_next_frame(NOW, false);
        open(&mut w, 1, &mut r, 2);
        assert!(matches!(
            w.live_next_frame(NOW, false),
            Some(ClientMessage::DistributeSenderKeys { .. })
        ));

        // The same device on its next connection: a new id for the writer, same memory
        let kept = w.live_keep_sessions(NOW);
        assert_eq!(kept.len(), 1, "an account's session goes on");
        let mut again = follower(5);
        again.live_adopt_kept(kept);

        again
            .live_post(CH, envelope("m2", "second", None), NOW + 1)
            .unwrap();
        again.live_frame(0, &keys_owed(vec![row(2, Some(ACCOUNT))]), NOW + 1);
        assert!(
            matches!(
                again.live_next_frame(NOW + 1, false),
                Some(ClientMessage::DistributeSenderKeys { .. })
            ),
            "a wrap, with no one asked to open"
        );
        // Moved in under their id for a key's sake: their pin still has the last word
        assert!(again.live_drop_kept_session(2), "it read as a kept session");
        assert!(!again.live_drop_kept_session(2), "and it is gone");
    }

    #[test]
    fn a_guest_keeps_no_session_for_the_next_connection() {
        let (mut w, mut r) = (follower(1), follower(2));
        w.live_post(CH, envelope("m1", "first", None), NOW).unwrap();
        w.live_frame(0, &keys_owed(vec![row(2, None)]), NOW);
        w.live_next_frame(NOW, false);
        open(&mut w, 1, &mut r, 2);
        assert!(w.live_keep_sessions(NOW).is_empty());
    }

    /// What a reader read goes with the sessions it keeps, into the stores of its next
    /// connection: a wrap the relay held back from before (an ask it made up) opens there, and
    /// the post read before does not open again (review 6).
    #[test]
    fn what_was_read_goes_with_the_kept_sessions() {
        const WRITER: [u8; 16] = [8; 16];
        let wrap = |frame: Option<ClientMessage>| {
            let Some(ClientMessage::DistributeSenderKeys { keys, .. }) = frame else {
                panic!("a wrap: {frame:?}");
            };
            let (_, message_type, ciphertext) = keys.into_iter().next().unwrap();
            ServerMessage::TextKeyReceived {
                channel_id: CH,
                from: 1,
                account: Some(WRITER),
                message_type,
                ciphertext,
            }
        };
        let (mut w, mut r) = (follower(1), follower(2));
        w.live_post(CH, envelope("m1", "first", None), NOW).unwrap();
        let out = w.live_frame(0, &keys_owed(vec![row(2, None)]), NOW);
        let post = post_to_reader(&out.send[0], 1);
        assert!(r.live_frame(0, &post, NOW).emit.is_empty());
        assert!(matches!(
            w.live_next_frame(NOW, false),
            Some(ClientMessage::OpenSessions { .. })
        ));
        let hello = r.live_frame(
            0,
            &ServerMessage::SessionAsked {
                channel_id: CH,
                from: 1,
                account: Some(WRITER),
                name: "w".into(),
                bundle: w.bundle().unwrap().prekey_bundle,
            },
            NOW,
        );
        let [ClientMessage::SessionHello {
            message_type,
            ciphertext,
            ..
        }] = &hello.send[..]
        else {
            panic!("no hello: {:?}", hello.send);
        };
        w.live_frame(
            0,
            &ServerMessage::SessionHello {
                from: 2,
                message_type: *message_type,
                ciphertext: ciphertext.clone(),
            },
            NOW,
        );
        let first = wrap(w.live_next_frame(NOW, false));
        assert_eq!(shown(&r.live_frame(0, &first, NOW)), vec!["first"]);

        // An ask the relay made up in the reader's name, and the wrap it keeps
        w.live_frame(
            0,
            &ServerMessage::KeyWanted {
                channel_id: CH,
                from: 2,
                reset: false,
            },
            NOW,
        );
        let held = wrap(w.live_next_frame(NOW, false));

        let kept = r.live_keep_sessions(NOW);
        assert_eq!(kept.len(), 1, "the writer's session goes on");
        let mut again = follower(12);
        again.live_adopt_kept(kept);
        assert!(shown(&again.live_frame(0, &held, NOW + 1)).is_empty());
        assert!(
            shown(&again.live_frame(0, &post, NOW + 1)).is_empty(),
            "a post read before the reconnect opened again"
        );
    }

    /// An ask and its answer: both pass the relay as direct messages, and are known for what
    /// they are before anything could show them.
    #[test]
    fn a_hand_off_is_sealed_both_ways_and_an_answer_nobody_asked_for_is_not_wanted() {
        let (mut asker, mut sharer) = (follower(1), follower(2));
        asker.live_note_rows(&[row(2, None)]);
        open(&mut sharer, 2, &mut asker, 1);

        assert_eq!(asker.keying.live_ask_history(CH, &[2], NOW), vec![2]);
        let Some(ClientMessage::SendEncryptedDirectMessage {
            target_user_id: 2,
            ciphertext,
            message_type,
        }) = asker.live_next_frame(NOW + 2_000, false)
        else {
            panic!("the ask");
        };
        let opened = sharer.decrypt(1, &ciphertext, message_type).unwrap();
        assert_eq!(open_sealed(&opened), Some(Sealed::Ask { channel_id: CH }));

        let messages: Value = json!([{ "content": "older", "timestamp": 1 }]);
        let ClientMessage::SendEncryptedDirectMessage {
            ciphertext,
            message_type,
            ..
        } = sharer.live_seal_answer(CH, 1, &messages, NOW).unwrap()
        else {
            panic!("the answer");
        };
        let opened = asker.decrypt(2, &ciphertext, message_type).unwrap();
        let Some(Sealed::Answer {
            channel_id,
            messages: back,
        }) = open_sealed(&opened)
        else {
            panic!("not sealed");
        };
        assert_eq!(channel_id, CH);
        assert_eq!(back[0]["content"], "older");
        assert!(asker.keying.live_answer_wanted(CH, 2, NOW + 2_000));
        assert!(
            !asker.keying.live_answer_wanted(CH, 2, NOW + 2_000),
            "one answer per ask"
        );
        assert!(!asker.keying.live_answer_wanted(CH, 3, NOW + 2_000));
    }

    /// An ordinary direct message is no hand-off, and stays text.
    #[test]
    fn an_ordinary_direct_message_is_not_taken_for_a_hand_off() {
        assert_eq!(open_sealed(&envelope("m1", "hello", None)), None);
    }
}
