use super::*;

/// T4.3 (op F4/P2): a capture stream that dies is rebuilt at once the
/// first time, even right after it started; only repeats wait a second
/// after the previous attempt.
#[test]
fn a_dead_stream_is_rebuilt_at_once_the_first_time() {
    let t = std::time::Instant::now();
    let ms = std::time::Duration::from_millis;
    assert!(rebuild_due(None, t));
    assert!(!rebuild_due(Some(t), t + ms(50)));
    assert!(!rebuild_due(Some(t), t + ms(999)));
    assert!(rebuild_due(Some(t), t + ms(1000)));
}

/// Mic privacy (w3-warm review F1): a microphone opened for the call
/// sends nothing until a press it sees, even when the key log says
/// "down" (a press whose own start failed left it so, and nothing will
/// release it); a press's own start sends from its first sample.
#[test]
fn a_microphone_opened_for_the_call_waits_for_a_press() {
    use l4f_audio::voice_send::{KeyLog, PttGate};
    assert!(gate_starts_held(MicOpener::Press, true));
    assert!(!gate_starts_held(MicOpener::Press, false));
    assert!(!gate_starts_held(MicOpener::Call, true));
    assert!(!gate_starts_held(MicOpener::Call, false));

    // The failed press: its task began (taking the edge), then the open
    // failed; the key stays "down"
    let keys = KeyLog::new();
    keys.set(true);
    assert!(keys.begin());
    // The seat, an unmute, the mic test's end: the call's microphone
    let gate = PttGate::new(gate_starts_held(MicOpener::Call, keys.begin()));
    assert!(
        !gate.held() && gate.idle(),
        "nothing pressed, nothing to send"
    );
    // A press's own start
    let gate = PttGate::new(gate_starts_held(MicOpener::Press, keys.begin()));
    assert!(gate.held());
}

/// An end of transmission says where the next phrase starts, and its two
/// repeats follow 20 ms apart; once a new phrase is numbered, no repeat
/// follows its voice.
#[tokio::test(start_paused = true)]
async fn an_eot_carries_the_next_sequence_and_repeats_until_voice_moves_on() {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(8);
    let sequence = Arc::new(AtomicU32::new(41));
    let first = end_of_transmission(7, &sequence, &tx);
    let eot = VoicePacket::from_bytes(&first).unwrap();
    assert_eq!(eot.packet_type, VoicePacketType::EndOfTransmission);
    assert_eq!((eot.session_id, eot.sequence), (7, 41));
    assert_eq!(first.len(), voipc_protocol::voice::VOICE_HEADER_SIZE);
    tokio::time::sleep(EOT_REPEAT_GAP * 3).await;
    assert_eq!(rx.recv().await.unwrap(), first);
    assert_eq!(rx.recv().await.unwrap(), first);
    assert!(rx.try_recv().is_err(), "three copies in all");

    // Talking again before the first repeat: no repeat at all
    let _ = end_of_transmission(7, &sequence, &tx);
    sequence.fetch_add(1, Ordering::Relaxed);
    tokio::time::sleep(EOT_REPEAT_GAP * 3).await;
    assert!(rx.try_recv().is_err());
}

/// The connection bars count what is heard (1.15.0): a frame FEC rebuilt
/// is network loss but not concealed, a frame bridging a late packet is
/// concealed but not network loss, and a screen-share lane is not the call.
/// The first two counters keep counting every lane, as before.
#[test]
fn the_bars_count_voice_lanes_by_what_is_heard() {
    use l4f_audio::jitter::PopKind;
    use l4f_audio::voice_mix::LaneEvents;
    let (played, lost, q) = (
        AtomicU32::new(0),
        AtomicU32::new(0),
        VoiceQuality::default(),
    );
    let share = crate::network::ShareSoundCounts::default();
    let mut events = PlayedLost {
        played: &played,
        lost: &lost,
        quality: &q,
        share_sound: &share,
        voice: true,
    };
    events.ready();
    events.ready();
    events.lost(PopKind::LostGap, true); // rebuilt from the next packet's FEC
    events.lost(PopKind::LostGap, false); // lost, concealed
    events.lost(PopKind::StallPlc, false); // not here yet, bridged
    events.lost(PopKind::LostResync, false); // a gap too long, one frame concealed
    events.voice = false; // a screen-share lane
    events.ready();
    events.lost(PopKind::LostGap, false);
    let get = |a: &AtomicU32| a.load(Ordering::Relaxed);
    assert_eq!((get(&played), get(&lost)), (3, 5));
    // The share's sound has counts of its own (row 6.1): played, lost on the way, concealed
    assert_eq!(
        (
            get(&share.frames),
            get(&share.network_lost),
            get(&share.concealed)
        ),
        (2, 1, 1)
    );
    assert_eq!(
        (get(&q.frames), get(&q.concealed), get(&q.network_lost)),
        (6, 3, 3)
    );
}

/// L-5: a quit tells every server it is going, all of them at once, and a relay that
/// never answers holds the quit up for `QUIT_GOODBYE` and no longer.
#[tokio::test(start_paused = true)]
async fn a_quit_says_goodbye_to_every_server_at_once_and_never_hangs() {
    use std::time::Duration;
    let heard = Arc::new(AtomicUsize::new(0));
    let goodbyes = |relays: &[Option<u64>]| {
        let mut set = tokio::task::JoinSet::new();
        for relay in relays {
            let heard = heard.clone();
            let answers_in = *relay;
            set.spawn(async move {
                match answers_in {
                    Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                    None => std::future::pending::<()>().await,
                }
                heard.fetch_add(1, Ordering::Relaxed);
            });
        }
        set
    };
    // Two relays that answer, one after the other would take 1.2 s
    let t = tokio::time::Instant::now();
    assert!(all_within(goodbyes(&[Some(300), Some(900)]), QUIT_GOODBYE).await);
    assert_eq!(
        t.elapsed(),
        Duration::from_millis(900),
        "one after the other"
    );
    assert_eq!(heard.swap(0, Ordering::Relaxed), 2);
    // A relay that never answers beside them
    let t = tokio::time::Instant::now();
    assert!(!all_within(goodbyes(&[None, Some(300), Some(900)]), QUIT_GOODBYE).await);
    assert_eq!(t.elapsed(), QUIT_GOODBYE, "the quit waited past its bound");
    assert_eq!(
        heard.load(Ordering::Relaxed),
        2,
        "the relays that answered were cut short"
    );
    assert!(QUIT_GOODBYE <= Duration::from_millis(1500));
}

/// L-5 (review): what a quit does, in order, as its source says it, since its goodbyes
/// need live connections: first the flag that keeps the goodbyes' own ends of the links
/// from being told as lost ones (the page still lists every server, and would play the
/// lost sound and start a reconnect); then, under the connections' lock, every microphone
/// and screen capture off and the connections taken; then the teardowns. And every
/// `connection-lost` goes by `emit_lost`, which says nothing while the app quits.
#[test]
fn a_quit_closes_every_microphone_takes_every_connection_and_loses_none() {
    // The connection's code: network.rs and its modules, these tests left out (a new module of
    // network/ joins this list, or `connection-lost` could be told past emit_lost unseen)
    let code: String = [
        include_str!("../network.rs"),
        include_str!("capture.rs"),
        include_str!("compat.rs"),
        include_str!("connect.rs"),
        include_str!("control.rs"),
        include_str!("e2e.rs"),
        include_str!("kept.rs"),
        include_str!("lifecycle.rs"),
        include_str!("live.rs"),
        include_str!("messaging.rs"),
        include_str!("mixer.rs"),
        include_str!("moderation.rs"),
        include_str!("receive.rs"),
        include_str!("roster.rs"),
        include_str!("seat.rs"),
        include_str!("send.rs"),
        include_str!("share.rs"),
        include_str!("spatial.rs"),
    ]
    .concat();
    let code = code.as_str();
    let body = |from: &str| -> &str {
        let at = code.find(from).expect(from);
        let body = &code[at..];
        &body[..body.find("\n}\n").expect("the end of the fn")]
    };
    let quit = body("pub(crate) async fn quit_all(");
    let pos = |s: &str| {
        quit.find(s)
            .unwrap_or_else(|| panic!("quit_all does not {s}"))
    };
    let flag = pos("QUITTING.store(true");
    let lock = pos("state.connections.write().await");
    let mic = pos("c.transmitting.store(false");
    let share = pos("c.screen.active.store(false");
    let take = pos("conns.drain()");
    let locked = lock + quit[lock..].find("\n    };").expect("the lock's block");
    let bye = pos("teardown(");
    assert!(flag < lock, "the flag after the connections");
    assert!(
        lock < mic && lock < share && mic < take && share < take && take < locked,
        "the microphones are not all closed under the lock, before the connections go"
    );
    assert!(locked < bye, "a teardown under the connections' lock");
    assert!(
        !quit[..take].contains("return"),
        "quit_all returns before it takes the connections"
    );

    let undone = body("pub(crate) fn quit_undone(");
    let again = undone
        .find("QUITTING.store(false")
        .expect("quit_undone keeps quitting");
    assert!(
        again
            < undone
                .find("emit_lost(")
                .expect("quit_undone tells nothing")
    );

    // Every `connection-lost` goes by `emit_lost`, which goes by the flag
    let lost = body("fn emit_lost(");
    assert!(
        lost.contains("lost_unless(&QUITTING,"),
        "emit_lost asks no flag"
    );
    assert!(lost.contains("\"connection-lost\""));
    assert_eq!(
        code.matches("\"connection-lost\"").count(),
        1,
        "a connection-lost told past emit_lost"
    );
    let quitting = AtomicBool::new(false);
    let mut told = Vec::new();
    lost_unless(&quitting, "s", "Server closed connection".into(), |p| {
        told.push(p)
    });
    assert_eq!(told.len(), 1, "a lost link was not told");
    assert_eq!(told[0]["reason"], "Server closed connection");
    quitting.store(true, Ordering::SeqCst);
    lost_unless(&quitting, "s", "Server closed connection".into(), |p| {
        told.push(p)
    });
    assert_eq!(
        told.len(),
        1,
        "a quit's own goodbye was told as a lost link"
    );
}

/// S-045: a share's 60 fps (with its bursts) always passes; a flood of
/// frames is held to `MAX_VIEW_FPS` a second.
#[test]
fn general_asks_no_bundles_and_a_room_asks_only_its_own() {
    assert!(!asks_bundles(true, 0, 0), "General, standing in it");
    assert!(!asks_bundles(true, 0, 5), "General, seen from a room");
    assert!(!asks_bundles(true, 7, 5), "someone else's room");
    assert!(asks_bundles(true, 5, 5), "the room we stand in");
    // An older relay's apps expect the whole mesh
    assert!(asks_bundles(false, 0, 0));
    assert!(asks_bundles(false, 7, 5));
}

/// A member as the relay lists one.
fn listed(user_id: u32, channel_id: u32, shares_history: bool) -> UserInfo {
    UserInfo {
        user_id,
        username: format!("u{user_id}"),
        channel_id,
        is_muted: false,
        is_deafened: false,
        is_screen_sharing: false,
        is_admin: false,
        shares_history,
        account: None,
        is_moderator: false,
        badges: vec![],
    }
}

/// The frames after `Authenticated` the old-path gates read: no `GroupKeys` (a relay below
/// 26), the switch off, the switch on.
fn first_frames() -> [ServerMessage; 3] {
    let keys = |on| ServerMessage::GroupKeys {
        on,
        run: [7; 16],
        clock: 0,
    };
    [
        ServerMessage::ChannelList { channels: vec![] },
        keys(false),
        keys(true),
    ]
}

/// A member's own stores, with their pre-keys, to open a session with them and read what
/// reaches them over it.
fn peer_stores(user_id: u32) -> voipc_crypto::SignalStores {
    let ik = voipc_crypto::generate_identity_key_pair();
    let mut stores = voipc_crypto::SignalStores::new(&ik, 1000 + user_id);
    stores.own_user_id = user_id;
    voipc_crypto::prekey::generate_prekeys(&mut stores, &ik).unwrap();
    stores
}

/// The live task's frames over `secs` seconds from `from`: each second, as many as it
/// sends before it has none (`live_task`).
fn live_frames(signal: &std::sync::Mutex<SignalState>, from: u64, secs: u64) -> Vec<ClientMessage> {
    let mut out = Vec::new();
    for s in 0..secs {
        for _ in 0..8 {
            let frame = with_keys(signal, |stores, keying| {
                keying.live_next_frame(
                    stores,
                    from + s * 1000,
                    true,
                    voipc_crypto::channel_state::WRAPS_A_FRAME,
                )
            })
            .flatten();
            let Some(frame) = frame else { break };
            out.push(frame);
        }
    }
    out
}

/// What a direct message from member 1 reads as to the member it went to.
async fn read_as(peer: &mut voipc_crypto::SignalStores, dm: &ClientMessage) -> Vec<u8> {
    let ClientMessage::SendEncryptedDirectMessage {
        target_user_id,
        ciphertext,
        message_type,
    } = dm
    else {
        panic!("not a direct message: {dm:?}");
    };
    assert_eq!(*target_user_id, peer.own_user_id);
    voipc_crypto::session::decrypt_message(peer, 1, ciphertext, *message_type)
        .await
        .unwrap()
}

/// Spec §5.9: a voice join under the group key is one welcome in all. The room we stand in
/// asks no member's bundle, at its roster or at a `UserJoined` (both ask here), while the
/// old path's room still does, with no `GroupKeys` or `on: false`. A text channel keeps its
/// own rule under every switch: on the live path no text channel's list asks any, so its
/// case shows on an older relay's rule, which asks the whole mesh.
#[tokio::test]
async fn under_the_group_key_a_voice_join_asks_no_bundles_but_a_text_channel_and_the_old_path_do() {
    const TEXT: u32 = 4;
    for first in first_frames() {
        for (proto, channel, text) in [
            (PROTOCOL_VERSION, ROOM, false),
            (LIVE_PATH_SINCE - 1, TEXT, true),
        ] {
            let mut sig = SignalState {
                initialized: true,
                ..Default::default()
            };
            sig.gk.first_frame(&first);
            let gk_room = sig.gk.on() && !text;
            let signal = Arc::new(std::sync::Mutex::new(sig));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let tcp_tx = ControlTx::new(tx, proto);
            let member = listed(2, channel, true);
            let one = std::slice::from_ref(&member);
            ask_listed_bundles(channel, text, ROOM, one, 1, &signal, &tcp_tx).await;
            let sent: Vec<Vec<u8>> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            if gk_room {
                assert!(sent.is_empty(), "the room, after {first:?}: {sent:?}");
                continue;
            }
            assert_eq!(sent.len(), 1, "channel {channel}, after {first:?}");
            if proto == PROTOCOL_VERSION {
                assert!(matches!(
                    voipc_protocol::codec::decode_client_msg(&sent[0][4..]).unwrap(),
                    ClientMessage::RequestPreKeyBundle { target_user_id: 2 }
                ));
            }
        }
    }
}

/// Plan 2k (the history hand-off, DM path) under the group key: entering a voice room asks
/// its sharers for its recent chat at once and sealed, since no sender key comes to wait
/// for. A sharer we hold a session with gets the ask as a direct message, one we do not
/// gets a bundle asked to open one, a member who does not share gets nothing, and no plain
/// frame goes. On the old path, with no `GroupKeys` or `on: false`, the entry only lines
/// the sharers up for their sender keys (`take_history_wanted`), as before.
#[tokio::test(flavor = "multi_thread")]
async fn under_the_group_key_entering_a_voice_room_asks_its_sharers_sealed() {
    let (own, held, unheld, quiet) = (1u32, 2u32, 3u32, 4u32);
    let users = [
        listed(own, ROOM, true),
        listed(held, ROOM, true),
        listed(unheld, ROOM, true),
        listed(quiet, ROOM, false),
    ];
    for first in first_frames() {
        let mut peer = peer_stores(held);
        let bundle = voipc_crypto::prekey::bundle(&peer).unwrap();
        let own_ik = voipc_crypto::generate_identity_key_pair();
        let mut stores = voipc_crypto::SignalStores::new(&own_ik, 1001);
        stores.own_user_id = own;
        voipc_crypto::session::establish_session(&mut stores, held, &bundle)
            .await
            .unwrap();
        let mut sig = SignalState {
            stores: Some(stores),
            initialized: true,
            ..Default::default()
        };
        sig.session_up(held);
        sig.channels
            .set_members(ROOM, users.iter().map(|u| u.user_id));
        sig.gk.first_frame(&first);
        let group_key = sig.gk.on();
        let signal = Arc::new(std::sync::Mutex::new(sig));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);

        let sources = history_sources_of(&users, own);
        assert_eq!(sources, HashSet::from([held, unheld]));
        ask_room_history(&signal, &tcp_tx, ROOM, sources).await;
        assert_eq!(rx.try_recv().ok(), None, "no plain ask, after {first:?}");
        let out = live_frames(&signal, voipc_crypto::time::now_millis(), 3);
        let bundles: Vec<u32> = out
            .iter()
            .filter_map(|m| match m {
                ClientMessage::RequestPreKeyBundle { target_user_id } => Some(*target_user_id),
                _ => None,
            })
            .collect();
        let dms: Vec<&ClientMessage> = out
            .iter()
            .filter(|m| matches!(m, ClientMessage::SendEncryptedDirectMessage { .. }))
            .collect();
        if !group_key {
            assert!(
                bundles.is_empty() && dms.is_empty(),
                "after {first:?}: {out:?}"
            );
            let mut sig = signal.lock().unwrap();
            assert!(sig.channels.take_history_wanted(ROOM, held));
            assert!(sig.channels.take_history_wanted(ROOM, unheld));
            continue;
        }
        assert_eq!(bundles, [unheld], "{out:?}");
        assert_eq!(dms.len(), 1, "{out:?}");
        let read = read_as(&mut peer, dms[0]).await;
        assert!(matches!(
            voipc_crypto::open_sealed(&read),
            Some(voipc_crypto::Sealed::Ask { channel_id: ROOM })
        ));
        // Nothing lined up for a sender key that never comes
        let mut sig = signal.lock().unwrap();
        assert!(!sig.channels.take_history_wanted(ROOM, held));
    }
}

/// The manual resync (`request_channel_history` asks through `ask_history`) in a voice room
/// under the group key reaches a member we hold no session with: sealed, it asks their
/// bundle, and once the session is up the ask goes as a direct message they read as one.
/// With no `GroupKeys` or `on: false` it asks only who holds a session already, so nobody
/// here. A text channel's ask went sealed before and still does. Under the new-member wait,
/// which refuses a direct message, a plain frame asks a member with a session, as before.
#[tokio::test(flavor = "multi_thread")]
async fn under_the_group_key_a_resync_in_a_voice_room_reaches_a_member_with_no_session_sealed() {
    let (own, member) = (1u32, 2u32);
    for first in first_frames() {
        for text in [false, true] {
            let mut peer = peer_stores(member);
            let bundle = voipc_crypto::prekey::bundle(&peer).unwrap();
            let own_ik = voipc_crypto::generate_identity_key_pair();
            let mut stores = voipc_crypto::SignalStores::new(&own_ik, 1001);
            stores.own_user_id = own;
            let mut sig = SignalState {
                stores: Some(stores),
                initialized: true,
                ..Default::default()
            };
            sig.gk.first_frame(&first);
            let sealed = text || sig.gk.on();
            let signal = Arc::new(std::sync::Mutex::new(sig));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);

            let asked = ask_history(&signal, &tcp_tx, ROOM, &[member], text)
                .await
                .unwrap();
            assert_eq!(rx.try_recv().ok(), None, "no plain ask");
            if !sealed {
                assert!(asked.is_empty(), "nobody with a session, after {first:?}");
                continue;
            }
            assert_eq!(asked, [member], "text {text}, after {first:?}");
            let t0 = voipc_crypto::time::now_millis();
            let out = live_frames(&signal, t0, 1);
            assert!(
                matches!(
                    out.as_slice(),
                    [ClientMessage::RequestPreKeyBundle { target_user_id }] if *target_user_id == member
                ),
                "{out:?}"
            );
            // Their bundle comes: the session the ask waits for
            let mut stores = signal.lock().unwrap().stores.take().unwrap();
            voipc_crypto::session::establish_session(&mut stores, member, &bundle)
                .await
                .unwrap();
            {
                let mut sig = signal.lock().unwrap();
                sig.stores = Some(stores);
                sig.session_up(member);
            }
            let out = live_frames(&signal, t0 + 1000, 1);
            assert_eq!(out.len(), 1, "{out:?}");
            let read = read_as(&mut peer, &out[0]).await;
            assert!(matches!(
                voipc_crypto::open_sealed(&read),
                Some(voipc_crypto::Sealed::Ask { channel_id: ROOM })
            ));

            // The new-member wait: a plain frame, to the member who has a session now
            signal.lock().unwrap().direct_held = true;
            let asked = ask_history(&signal, &tcp_tx, ROOM, &[member, 3], text)
                .await
                .unwrap();
            assert_eq!(asked, [member]);
            let plain = rx.try_recv().unwrap();
            assert!(matches!(
                voipc_protocol::codec::decode_client_msg(&plain[4..]).unwrap(),
                ClientMessage::RequestChannelHistory { channel_id: ROOM, target_user_id } if target_user_id == member
            ));
        }
    }
}

/// The "waiting for the key" warning is taken back by the first frame with a key, also
/// when the press that said it ended first: under the group key no handover takes it
/// back (the keys' arrival does since, `gk_net::install_voice`), and it stayed up for the
/// whole call.
#[test]
fn a_said_wait_for_the_key_is_taken_back_by_the_next_frame_with_one() {
    let said = AtomicBool::new(false);
    let t0 = std::time::Instant::now();
    let at = |ms| t0 + std::time::Duration::from_millis(ms);
    // One press: its frames wait, and the warning goes once, after 2 s
    let (mut since, mut emitted) = (None, false);
    assert!(!key_news(false, &mut since, &mut emitted, &said, at(0)));
    assert!(!key_news(false, &mut since, &mut emitted, &said, at(2000)));
    assert!(
        key_news(false, &mut since, &mut emitted, &said, at(2001)),
        "said after 2 s"
    );
    assert!(
        !key_news(false, &mut since, &mut emitted, &said, at(3000)),
        "said once a wait"
    );
    // It ends, the welcome lands, and the next press's first frame takes it back, once
    let (mut since, mut emitted) = (None, false);
    assert!(
        key_news(true, &mut since, &mut emitted, &said, at(9000)),
        "taken back"
    );
    assert!(
        !key_news(true, &mut since, &mut emitted, &said, at(9020)),
        "once"
    );
    // A wait under 2 s says nothing, either way
    let (mut since, mut emitted) = (None, false);
    assert!(
        !key_news(false, &mut since, &mut emitted, &said, at(10_000)),
        "a short wait"
    );
    assert!(
        !key_news(true, &mut since, &mut emitted, &said, at(11_000)),
        "nothing to take back"
    );
}

/// A key job's frames go one at a time, however long the job: a seat frame queued in
/// the middle waits for one key frame at most, with no lanes and no reorder.
#[tokio::test]
async fn a_seat_passes_a_big_key_job() {
    let (tx, rx) = mpsc::unbounded_channel();
    let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
    let (mut read, write) = tokio::io::duplex(1 << 20);
    let writer = tokio::spawn(control_writer_task(write, rx, tcp_tx.queued.clone()));
    let key_frame = ClientMessage::DistributeSenderKeys {
        channel_id: 1,
        keys: vec![(2, 2, vec![0; 256])],
    };
    let seat = ClientMessage::JoinChannel {
        channel_id: 9,
        password: None,
    };
    // What `live_task` does: each frame out of the queue before the next goes in
    let job = {
        let tcp_tx = tcp_tx.clone();
        tokio::spawn(async move {
            for _ in 0..6 {
                tcp_tx.drained().await;
                tcp_tx.send(&key_frame).unwrap();
            }
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let queued = tcp_tx.queued.load(Ordering::Relaxed);
    assert!(queued <= 1, "{queued} frames waiting ahead of a seat");
    tcp_tx.send(&seat).unwrap();
    job.await.unwrap();
    tcp_tx.drained().await;
    assert_eq!(tcp_tx.queued.load(Ordering::Relaxed), 0);

    let mut buf = BytesMut::new();
    let mut frames = Vec::new();
    while frames.len() < 7 {
        read.read_buf(&mut buf).await.unwrap();
        while let Some(frame) = try_decode_frame(&mut buf).unwrap() {
            frames.push(voipc_protocol::codec::decode_client_msg(&frame).unwrap());
        }
    }
    let at = frames
        .iter()
        .position(|m| matches!(m, ClientMessage::JoinChannel { .. }))
        .unwrap();
    assert!(at < 6, "the seat waited for the whole job: frame {at}");
    drop(tcp_tx);
    writer.await.unwrap();
}

#[tokio::test]
async fn waiting_for_the_queue_ends_when_the_writer_has_gone() {
    let (tx, rx) = mpsc::unbounded_channel();
    let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
    tcp_tx.send(&ClientMessage::Disconnect).unwrap();
    drop(rx);
    tokio::time::timeout(std::time::Duration::from_secs(1), tcp_tx.drained())
        .await
        .expect("no writer left to wait for");
}

/// D1-05: a microphone the system refuses says where to allow it, in any
/// language Windows words E_ACCESSDENIED in; other errors stay as said.
#[test]
fn a_blocked_microphone_says_where_to_allow_it() {
    let ru = "A backend-specific error has occurred: Отказано в доступе. (0x80070005)";
    for raw in [ru, "Permission denied (os error 13)"] {
        let said = mic_error_text(raw);
        assert!(said.contains("blocking the microphone"), "{said}");
    }
    assert_eq!(mic_error_text("no input device"), "no input device");
}

#[test]
fn an_address_is_split_only_where_it_is_unambiguous() {
    assert_eq!(
        parse_address("example.com:9987"),
        Ok(("example.com".into(), 9987))
    );
    assert_eq!(parse_address("[::1]:9000"), Ok(("::1".into(), 9000)));
    // H5-09: this was host ":" and port 1
    assert!(parse_address("::1").is_err());
    assert!(parse_address("::1:9987").is_err());
    assert!(
        parse_address("example.com").is_err(),
        "the port is required here"
    );
    assert!(parse_address(":9987").is_err());
}

#[test]
fn a_flooding_server_runs_out_of_budget_and_an_honest_one_never_does() {
    let t0 = std::time::Instant::now();
    let mut inbound = Inbound::new(t0);
    // A burst the size of the bucket goes through at once…
    for _ in 0..INBOUND_BURST as usize {
        assert!(inbound.take(t0));
    }
    // …and the next message in the same instant is over
    assert!(!inbound.take(t0), "a line-rate flood was never cut off");
    // A second later there is a second's worth again
    let t1 = t0 + std::time::Duration::from_secs(1);
    for _ in 0..INBOUND_PER_SEC as usize {
        assert!(inbound.take(t1));
    }
    assert!(!inbound.take(t1));
    // A busy relay at a tenth of the rate, for a minute, is never refused
    let mut honest = Inbound::new(t0);
    for i in 0..6000u64 {
        let at = t0 + std::time::Duration::from_millis(i * 10);
        assert!(
            honest.take(at),
            "an honest relay was cut off at message {i}"
        );
    }
}

/// The pacer is what keeps an honest client's busy connect — a pre-key
/// bundle per person, then a sender key per person per channel — from
/// being dropped frame by frame by a budget it cannot see.
#[test]
fn the_control_pacer_stays_under_what_the_server_accepts() {
    assert!(
        ControlPacer::RATE < voipc_protocol::codec::CONTROL_MSGS_PER_SEC as f64,
        "pacing at or above the server's own rate paces nothing"
    );
    let start = tokio::time::Instant::now();
    let mut pacer = ControlPacer::new(start);
    // A burst goes out at once — that is what a connect looks like...
    let burst = ControlPacer::RATE as usize;
    for _ in 0..burst {
        assert!(pacer.take(start).is_zero());
    }
    // ...and the rest is spread, at the rate and not faster.
    let mut waited = std::time::Duration::ZERO;
    for _ in 0..burst * 2 {
        waited += pacer.take(start + waited);
    }
    let seconds = waited.as_secs_f64();
    assert!(
        (1.9..2.1).contains(&seconds),
        "{seconds} s for two seconds' traffic"
    );
}

/// The media receive path reads the key generation and the sender's nonce
/// prefix straight out of the datagram, because parsing a whole
/// `VoicePacket` per packet would allocate on the hot path. Nothing in the
/// compiler checks those two offsets against what the sender writes, and
/// getting either wrong is silent: every packet simply fails to decrypt,
/// which looks exactly like a key that has not arrived yet.
#[test]
fn the_hand_parsed_media_header_matches_what_a_sender_writes() {
    use voipc_protocol::voice::{VoicePacket, ENCRYPTED_VOICE_HEADER_SIZE};

    let (session_id, sequence, key_id, stream_id) = (7u32, 99u32, 3u16, 0xDEAD_BEEFu32);
    let buf = VoicePacket::encrypted_voice(session_id, sequence, key_id, stream_id, vec![1, 2, 3])
        .to_bytes();

    assert_eq!(
        u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]),
        session_id
    );
    assert_eq!(
        u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]),
        sequence
    );
    assert_eq!(u16::from_be_bytes([buf[9], buf[10]]), key_id);
    assert_eq!(
        u32::from_be_bytes([buf[11], buf[12], buf[13], buf[14]]),
        stream_id
    );
    assert_eq!(&buf[ENCRYPTED_VOICE_HEADER_SIZE..], &[1, 2, 3]);
}
use std::time::Duration;

fn sample(rtt_ms: u64, lost: u64, sent: u64) -> PathSample {
    PathSample {
        rtt: Duration::from_millis(rtt_ms),
        lost_packets: lost,
        sent_packets: sent,
    }
}

#[test]
fn congestion_needs_real_loss_or_a_growing_queue() {
    let min_rtt = Duration::from_millis(20);
    let prev = sample(20, 0, 1_000);

    // A quiet second: no loss, RTT at the session minimum
    assert!(!congested(&prev, &sample(20, 0, 1_500), min_rtt));
    // One lost packet in 500 is normal wireless noise, not congestion
    assert!(!congested(&prev, &sample(20, 1, 1_500), min_rtt));
    // 1% of the window lost
    assert!(congested(&prev, &sample(20, 5, 1_500), min_rtt));
    // RTT doubled (the 2× branch, which decides while min_rtt is large)
    assert!(congested(&prev, &sample(200, 0, 1_500), min_rtt));
    // Doubling a tiny min_rtt is not enough on its own: +100 ms is the floor
    assert!(!congested(&prev, &sample(50, 0, 1_500), min_rtt));
    assert!(congested(&prev, &sample(150, 0, 1_500), min_rtt));
    // On a link whose minimum is already high, doubling is the wider bound,
    // so +100 ms of jitter is not yet congestion
    let far = Duration::from_millis(300);
    assert!(!congested(&prev, &sample(450, 0, 1_500), far));
    assert!(congested(&prev, &sample(700, 0, 1_500), far));
}

#[test]
fn a_strict_majority_of_viewers_steps_the_share_down() {
    assert!(majority_reached(1, 1)); // the only viewer
    assert!(!majority_reached(1, 2)); // one of two is that viewer's own link (row 4.1)
    assert!(majority_reached(2, 2));
    assert!(!majority_reached(1, 3)); // one of three is not
    assert!(majority_reached(2, 3));
    assert!(!majority_reached(2, 5));
    assert!(majority_reached(3, 5));
    assert!(!majority_reached(500, 1_000));
    assert!(majority_reached(501, 1_000));
    // No viewer count seen yet: trust the report we did get
    assert!(majority_reached(1, 0));
    assert!(!majority_reached(0, 0));
}

/// Row 4.1 (share-rules.test.ts the same): one viewer's report steps the share only with the
/// relay's link counts (protocol 28) behind it; the counts alone when most viewers are dropped
/// for or behind; one slow viewer of two pays alone.
#[test]
fn one_viewers_loss_steps_the_share_only_with_the_relays_link_counts() {
    assert!(!reports_step_down(1, 1, true, false));
    assert!(reports_step_down(1, 1, true, true));
    assert!(
        reports_step_down(1, 1, false, false),
        "a relay before 28 counts nothing: as before"
    );
    assert!(!reports_step_down(1, 2, true, true));
    assert!(reports_step_down(2, 2, true, false));
    assert!(link_counts_step_down(1, 1, 0));
    assert!(link_counts_step_down(1, 0, 1));
    assert!(!link_counts_step_down(2, 1, 1));
    assert!(link_counts_step_down(3, 2, 0));
    assert!(!link_counts_step_down(0, 0, 0));
    // The summary marks the link and steps the share when most are behind
    let (loss, link) = (AtomicU64::new(0), AtomicU64::new(0));
    assert!(!link_summary_steps_down(2, 1, 0, &loss, &link, 1_000));
    assert_eq!(
        (loss.load(Ordering::Relaxed), link.load(Ordering::Relaxed)),
        (0, 1_000)
    );
    assert!(link_summary_steps_down(1, 0, 1, &loss, &link, 2_000));
    assert_eq!(loss.load(Ordering::Relaxed), 2_000);
    // The all-clear says nothing of a link
    assert!(!link_summary_steps_down(1, 0, 0, &loss, &link, 3_000));
    assert_eq!(link.load(Ordering::Relaxed), 2_000);
}

/// A state with no geometry, so a layer's gains are its own volume and pan
/// and nothing else — which is what makes the sums below readable.
fn flat_state() -> crate::app_state::SpatialState {
    crate::app_state::SpatialState::default()
}

fn layer(volume: f32, pan: f32, delay_frames: u8) -> l4f_audio::spatial::Source {
    l4f_audio::spatial::Source {
        volume,
        pan,
        delay_frames,
        direct: true,
        ..Default::default()
    }
}

#[test]
fn every_layer_is_another_render_of_the_same_voice() {
    // One speaker, heard twice at once: the phone in the left ear and the
    // person themselves across the room. Both come out of one Opus frame.
    let sp = flat_state();
    let mut layers = Vec::new();
    let specs = [layer(1.0, -1.0, 0), layer(0.5, 1.0, 0)];
    let pcm = vec![0.25f32; 960];
    let mut stereo = vec![0.0f32; 1920];

    let played = mix_layers(
        &mut layers,
        &specs,
        &sp,
        &mut stereo,
        Some(&pcm),
        1.0,
        false,
        false,
        0,
        0,
        std::time::Instant::now(),
    );
    assert!(played);
    assert_eq!(layers.len(), 2, "a chain per layer, grown on demand");
    // Hard left and hard right, so each ear carries exactly one of them
    let root2 = core::f32::consts::SQRT_2;
    assert!(
        (stereo[0] - 0.25 * root2).abs() < 1e-5,
        "left ear: {}",
        stereo[0]
    );
    assert!(
        (stereo[1] - 0.25 * 0.5 * root2).abs() < 1e-5,
        "right ear: {}",
        stereo[1]
    );
}

#[test]
fn a_delayed_layer_arrives_late_and_keeps_playing_after_the_voice_stops() {
    // The radio double: one voice reaching you twice, once through the air
    // and once a beat later over the radio.
    let sp = flat_state();
    let mut layers = Vec::new();
    let specs = [layer(1.0, 0.0, 2)];
    let pcm = vec![0.25f32; 960];
    let now = std::time::Instant::now();
    let mut run = |frame: Option<&[f32]>| {
        let mut stereo = vec![0.0f32; 1920];
        mix_layers(
            &mut layers,
            &specs,
            &sp,
            &mut stereo,
            frame,
            1.0,
            false,
            false,
            0,
            0,
            now,
        );
        stereo[0]
    };

    // Two frames held back: nothing comes out yet
    assert_eq!(run(Some(&pcm)), 0.0);
    assert_eq!(run(Some(&pcm)), 0.0);
    assert!(run(Some(&pcm)).abs() > 0.1, "the delay never let go");
    // And the line drains after the speaker stops, rather than being cut
    assert!(run(None).abs() > 0.1, "the tail of the delay was dropped");
    assert!(run(None).abs() > 0.1);
    assert_eq!(run(None), 0.0, "a drained line kept playing");
}

#[test]
fn a_shorter_delay_takes_effect_without_waiting_for_a_pause() {
    // The line pops one frame per push, so it keeps whatever length it grew
    // to: a mod dropping `delay` from 100 ms to 40 left the layer arriving
    // 100 ms late for the rest of the sentence.
    let mut layer = LayerMix::default();
    let frame = |n: f32| vec![n; 4];
    for i in 0..5 {
        layer.delayed(Some(&frame(i as f32)), 5);
    }
    assert_eq!(layer.ring.len(), 5, "the line did not fill");
    // Same tick the mod shortens it: the surplus is dropped, and what comes
    // out is one frame old rather than five
    let out = layer
        .delayed(Some(&frame(5.0)), 1)
        .expect("nothing came out");
    assert_eq!(out[0], 4.0, "the layer stayed at the old delay");
    assert_eq!(layer.ring.len(), 1);
    // And zero clears it entirely, as it always did
    assert!(layer.delayed(Some(&frame(6.0)), 0).is_none());
    assert!(layer.ring.is_empty());
}

#[test]
fn dropping_a_layer_drops_its_chain() {
    let sp = flat_state();
    let mut layers = Vec::new();
    let pcm = vec![0.25f32; 960];
    let mut stereo = vec![0.0f32; 1920];
    let now = std::time::Instant::now();
    let three = [layer(1.0, 0.0, 0), layer(1.0, 0.0, 0), layer(1.0, 0.0, 0)];
    mix_layers(
        &mut layers,
        &three,
        &sp,
        &mut stereo,
        Some(&pcm),
        1.0,
        false,
        false,
        0,
        0,
        now,
    );
    assert_eq!(layers.len(), 3);
    mix_layers(
        &mut layers,
        &[],
        &sp,
        &mut stereo,
        Some(&pcm),
        1.0,
        false,
        false,
        0,
        0,
        now,
    );
    assert!(layers.is_empty(), "a layer the game dropped kept its chain");
}

#[test]
fn only_an_ask_we_made_lately_lets_a_server_seat_us() {
    assert!(!voice_ask_fresh(0, 50_000), "never asked");
    assert!(voice_ask_fresh(40_000, 40_000));
    assert!(voice_ask_fresh(40_000, 40_000 + VOICE_ASK_TTL_MS - 1));
    assert!(!voice_ask_fresh(40_000, 40_000 + VOICE_ASK_TTL_MS), "stale");
    // A clock that stepped back is not an ask from the future
    assert!(voice_ask_fresh(40_000, 39_000));
    // Two joins clicked within one round trip: two seats, each with its ask (review F7-R1)
    let asks = VoiceAsks::default();
    ask_voice(&asks);
    ask_voice(&asks);
    assert!(take_voice_ask(&asks), "the first seat");
    assert!(take_voice_ask(&asks), "the second seat");
    assert!(!take_voice_ask(&asks), "a third, unasked, is refused");
}

/// The relay that carries the call moved it into another of its rooms with no ask, and
/// the open microphone went along (dive 6 F7). No honest relay does: it seats a session
/// only where it asked, or kicks it to the lobby.
#[test]
fn a_relay_moving_the_call_needs_an_ask_too() {
    assert!(seat_wants_ask(2, 1, true), "the call moved to another room");
    // Controls: the room the call stands in (a roster refresh) and the lobby (a leave, a
    // kick) need none; a seat on a connection without the call needs one, as before
    assert!(!seat_wants_ask(1, 1, true));
    assert!(!seat_wants_ask(0, 1, true));
    assert!(!seat_wants_ask(0, 0, false));
    assert!(seat_wants_ask(2, 0, false));
    assert!(
        seat_wants_ask(1, 1, false),
        "the same room while voice is elsewhere"
    );
}

/// A join of the room the call stands in moves nobody and is not sent: until 1.18.0-rc.2 the
/// relay took it as a leave and a join, which exited our seat in the room's keys (ivy,
/// 2026-12-22: a second click on the room's row, and no voice, camera or share to or from us
/// for the rest of the call). The lobby is the leave, and the same room while the call is
/// on another server is the way back: both go out.
#[test]
fn a_join_of_the_room_the_call_stands_in_moves_nobody() {
    assert!(super::seat::join_moves_nobody(7, 7, true));
    assert!(!super::seat::join_moves_nobody(8, 7, true), "another room");
    assert!(!super::seat::join_moves_nobody(0, 0, true), "the lobby");
    assert!(
        !super::seat::join_moves_nobody(7, 7, false),
        "the way back to a call held elsewhere"
    );
}

/// A keyframe leaves over two of the path's round trips, at most 100 ms (the browser's
/// keySpreadMs): its first fragments at once, then each its share; a delta (no spread) at once.
#[test]
fn a_keyframe_is_spread_over_two_round_trips_and_a_delta_goes_at_once() {
    let ms = Duration::from_millis;
    // A 72 KB key among 13 KB frames: a burst
    assert_eq!(key_spread(Some(ms(40)), 72_000, 13_000), ms(80));
    assert_eq!(
        key_spread(Some(ms(300)), 72_000, 13_000),
        KEY_SPREAD_MAX,
        "a far path: 100 ms at most"
    );
    assert_eq!(
        key_spread(None, 72_000, 13_000),
        Duration::ZERO,
        "no round trip yet: at once"
    );
    assert_eq!(
        key_spread(Some(Duration::ZERO), 72_000, 13_000),
        Duration::ZERO
    );
    // A 60-fragment key on a 40 ms path: the burst at once, the last near 80 ms, evenly between
    let spread = key_spread(Some(ms(40)), 72_000, 13_000);
    let due: Vec<Duration> = (0..60).map(|i| fragment_due(i, 60, spread)).collect();
    assert!(due[..KEY_SPREAD_BURST as usize].iter().all(|d| d.is_zero()));
    assert_eq!(due[30], ms(40), "half of it by half the spread");
    assert!(due[59] > ms(75) && due[59] < ms(80), "{:?}", due[59]);
    assert!(due.windows(2).all(|w| w[0] <= w[1]), "in order");
    // A delta has no spread: every fragment at once
    assert!((0..60).all(|i| fragment_due(i, 60, Duration::ZERO).is_zero()));
    // A malformed count never divides by zero
    assert!(fragment_due(10, 0, spread).is_zero());
}

/// rc.3: only a key that is a burst among our frames is spread (lib/video-pacer.ts keySpreadMs,
/// the same numbers): a share's first key, and a key of a delta's size (the browser's encoder makes
/// them in runs), go at once; held two round trips each, they kept the frames behind them back to
/// leave in one burst. A key twice our frames' size or more still spreads over the round trips.
#[test]
fn only_a_key_that_is_a_burst_among_our_frames_is_spread() {
    let ms = Duration::from_millis;
    let t0 = std::time::Instant::now();
    let mut handed = HandedFrames::default();
    assert_eq!(handed.mean_bytes(t0), 0, "nothing came: no frames");
    assert_eq!(
        key_spread(Some(ms(43)), 72_000, handed.mean_bytes(t0)),
        Duration::ZERO,
        "a share's first key: at once, whatever its size"
    );
    // A second of 13 KB frames at 30 fps
    for i in 0..30u32 {
        handed.add(13_000, t0 + ms(33) * i);
    }
    let now = t0 + ms(990);
    assert_eq!(handed.mean_bytes(now), 13_000);
    assert_eq!(
        key_spread(Some(ms(43)), 16_000, handed.mean_bytes(now)),
        Duration::ZERO,
        "a key of a delta's size: at once"
    );
    assert_eq!(
        key_spread(
            Some(ms(43)),
            KEY_BURST_FRAMES * 13_000 - 1,
            handed.mean_bytes(now)
        ),
        Duration::ZERO
    );
    assert_eq!(
        key_spread(
            Some(ms(43)),
            KEY_BURST_FRAMES * 13_000,
            handed.mean_bytes(now)
        ),
        ms(86),
        "twice their size: a burst, spread"
    );
    // Frames older than the window no longer count; a still share has none
    handed.add(16_000, t0 + ms(1254));
    assert_eq!(handed.mean_bytes(t0 + ms(1253) + HANDED_WINDOW), 16_000);
    assert_eq!(handed.mean_bytes(t0 + HANDED_WINDOW * 3), 0);
}

/// W3f review R2: what of our video the connection took and has not delivered. A frame waits
/// for the link once it is not delivered the least round trip and 50 ms after it was written;
/// streams are acked on their own, so frames are reported in any order; one never reported is
/// forgotten after 30 s, so a lost report cannot hold the bottom rung for ever.
#[test]
fn a_frame_not_delivered_a_round_trip_after_it_was_written_waits_for_the_link() {
    let ms = Duration::from_millis;
    let in_flight = VideoInFlight::default();
    let t0 = std::time::Instant::now();
    // The least round trip is kept
    assert_eq!(in_flight.saw_rtt(ms(60)), ms(60));
    assert_eq!(in_flight.saw_rtt(ms(40)), ms(40));
    assert_eq!(in_flight.saw_rtt(ms(900)), ms(40));
    assert!(!in_flight.waits(t0), "nothing written");
    let first = in_flight.written(t0);
    let second = in_flight.written(t0 + ms(30));
    assert!(!in_flight.waits(t0 + ms(90)), "on its way: 40 + 50 ms");
    assert!(in_flight.waits(t0 + ms(91)));
    // The second one's stream is acked first: the first still waits
    in_flight.delivered(second);
    assert!(in_flight.waits(t0 + ms(91)));
    in_flight.delivered(first);
    assert!(!in_flight.waits(t0 + ms(91)));
    // A frame never reported is forgotten
    in_flight.written(t0 + ms(100));
    assert!(in_flight.waits(t0 + Duration::from_secs(29)));
    assert!(!in_flight.waits(t0 + ms(100) + Duration::from_secs(30)));
}

/// Past 8 viewers the relay counts the reports itself: the same majority steps the
/// share down.
#[test]
fn a_loss_summary_of_a_majority_steps_the_share_down() {
    let loss = AtomicU64::new(0);
    assert!(!loss_summary_steps_down(3, 9, &loss, 1_000));
    assert_eq!(loss.load(Ordering::Relaxed), 0);
    assert!(loss_summary_steps_down(5, 9, &loss, 2_000));
    assert_eq!(loss.load(Ordering::Relaxed), 2_000);
    assert!(!loss_summary_steps_down(0, 1_000, &loss, 3_000));
    assert_eq!(loss.load(Ordering::Relaxed), 2_000);
}

/// The relay's voice-loss summary (protocol 27): a lossy path turns our voice's burst
/// protection on for the encoder to follow, and gives the uplink figure, which goes
/// once no summary came for 3 s (we stopped talking).
#[test]
fn a_voice_loss_summary_protects_our_voice_and_shows_the_uplink() {
    use l4f_audio::encoder::{LossReport, Protection};
    let q = VoiceQuality::default();
    assert_eq!(q.uplink_percent(1_000), None);
    q.on_summary(
        LossReport {
            listeners: 3,
            ..Default::default()
        },
        1_000,
    );
    assert_eq!(q.protection.get(), Protection::Fec);
    assert_eq!(q.uplink_percent(1_500), Some(0));
    q.on_summary(
        LossReport {
            uplink_permille: 64,
            listeners: 3,
            ..Default::default()
        },
        2_000,
    );
    assert_eq!(q.protection.get(), Protection::Dred);
    assert_eq!(q.uplink_percent(2_500), Some(6));
    assert_eq!(q.uplink_percent(2_000 + UPLINK_FIGURE_MS), None);
    // A listener's lossy downlink protects too, and shows no uplink loss
    let q = VoiceQuality::default();
    q.on_summary(
        LossReport {
            listeners: 2,
            lossy_listeners: 1,
            worst_downlink_permille: 120,
            ..Default::default()
        },
        1_000,
    );
    assert_eq!(q.protection.get(), Protection::Dred);
    assert_eq!(q.uplink_percent(1_000), Some(0));
}

/// The call's stats panel (1.15 T5.1): every lost voice frame lands in exactly one of
/// FEC, DRED, PLC and stall; screen-share audio is not the call; the playback holes and
/// the relay's listener counts come through; and nothing of it is a new number on the
/// wire (it is read from counts this device already keeps).
#[test]
fn the_call_stats_split_every_lost_frame_once() {
    use l4f_audio::encoder::LossReport;
    use l4f_audio::jitter::PopKind;
    use l4f_audio::voice_mix::LaneEvents as _;
    let (played, lost) = (AtomicU32::new(0), AtomicU32::new(0));
    let q = VoiceQuality::default();
    let share = crate::network::ShareSoundCounts::default();
    let mut ev = PlayedLost {
        played: &played,
        lost: &lost,
        quality: &q,
        share_sound: &share,
        voice: true,
    };
    for _ in 0..10 {
        ev.ready();
    }
    ev.lost(PopKind::LostGap, true); // the next packet's FEC
    ev.lost(PopKind::LostGap, true); // a later packet's DRED
    ev.dred();
    ev.lost(PopKind::LostGap, false); // PLC
    ev.lost(PopKind::LostResync, false); // PLC
    ev.lost(PopKind::StallPlc, false); // a stall
    ev.rebuffer();
    // Screen-share audio counts in the old pair and its own counts only
    ev.voice = false;
    ev.lost(PopKind::StallPlc, false);
    ev.dred();
    ev.rebuffer();
    assert_eq!(share.concealed.load(Ordering::Relaxed), 1);
    assert_eq!(
        share.network_lost.load(Ordering::Relaxed),
        0,
        "late, not lost"
    );
    q.jitter_frames.store(3, Ordering::Relaxed);
    let stats = crate::network::mixer::CallStats::of(&q, 1_000);
    assert_eq!(
        stats,
        crate::network::mixer::CallStats {
            frames: 15,
            network_lost: 4,
            fec: 1,
            dred: 1,
            plc: 2,
            stall: 1,
            rebuffers: 1,
            underruns: 0,
            jitter_ms: 60,
            uplink_percent: None,
            listeners: None,
            lossy_listeners: None,
        }
    );
    assert_eq!(
        stats.fec + stats.dred + stats.plc + stats.stall,
        lost.load(Ordering::Relaxed) - 1,
        "the voice lanes' lost frames, split once"
    );
    q.on_summary(
        LossReport {
            uplink_permille: 20,
            listeners: 4,
            lossy_listeners: 1,
            ..Default::default()
        },
        2_000,
    );
    let stats = crate::network::mixer::CallStats::of(&q, 2_500);
    assert_eq!(
        (stats.uplink_percent, stats.listeners, stats.lossy_listeners),
        (Some(2), Some(4), Some(1))
    );
    // The listener counts go with the uplink figure, after 3 s of no summary
    let stats = crate::network::mixer::CallStats::of(&q, 2_000 + UPLINK_FIGURE_MS);
    assert_eq!((stats.uplink_percent, stats.listeners), (None, None));
}

async fn until(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !done() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} within 5 s"));
}

/// The edge watchdog's stamp comes from a whole frame of the watched share that
/// decrypted, from the edge link in force: a frame that does not decrypt leaves it,
/// and one an older link queued never gets to the assembler.
#[tokio::test]
async fn only_a_frame_that_decrypts_feeds_the_edge_watchdog() {
    const CHANNEL: u32 = 3;
    const SHARER: u32 = 7;
    let key = MediaKey::new(CHANNEL, 1, SHARER, [5; 32]);
    let forged = MediaKey::new(CHANNEL, 1, SHARER, [6; 32]);
    let frame = |frame_id: u32, key: &MediaKey| {
        let aad = voipc_crypto::build_aad(CHANNEL, 0x14, SHARER);
        let sealed =
            voipc_crypto::media_encrypt(key, 11, frame_id, 0, &aad, b"a keyframe").unwrap();
        VideoPacket::encrypted_fragment(true, SHARER, frame_id, 0, 1, 0, 1, 11, sealed).to_bytes()
    };
    let mut ring = MediaKeyRing::default();
    assert!(ring.install(key.clone(), CHANNEL));
    let watching = Arc::new(AtomicU32::new(SHARER));
    let edge_view::Pipes {
        out, gen, video_in, ..
    } = edge_view::Pipes::new(watching.clone());
    let stamp = Arc::new(AtomicU64::new(0));
    let received = Arc::new(AtomicU32::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    let (_core, core_rx) = mpsc::channel(8);
    let (decode_tx, _decode_rx) = mpsc::channel(8);
    let (tx, _control) = mpsc::unbounded_channel();
    tokio::spawn(video_stream_receiver_task(
        VideoIn::Tunnel(core_rx),
        video_in,
        stamp.clone(),
        decode_tx,
        Arc::new(std::sync::Mutex::new(ring)),
        Arc::new(AtomicU32::new(CHANNEL)),
        received.clone(),
        Arc::default(),
        bytes.clone(),
        ControlTx::new(tx.clone(), PROTOCOL_VERSION),
        super::share::WatchedIds::only(watching),
        Arc::default(),
        Arc::default(),
        no_cameras(tx),
        super::key_health::KeyHealth::quiet(),
    ));
    gen.store(1, Ordering::Release);

    out.video.send((1, vec![frame(1, &key)])).await.unwrap();
    until("the first frame", || stamp.load(Ordering::Relaxed) > 0).await;
    stamp.store(0, Ordering::Relaxed);

    let before = bytes.load(Ordering::Relaxed);
    out.video.send((1, vec![frame(2, &forged)])).await.unwrap();
    until("the forged frame read", || {
        bytes.load(Ordering::Relaxed) > before
    })
    .await;
    assert_eq!(
        stamp.load(Ordering::Relaxed),
        0,
        "a frame that does not decrypt"
    );

    out.video.send((0, vec![frame(3, &key)])).await.unwrap();
    out.video.send((1, vec![frame(4, &key)])).await.unwrap();
    until("the last frame", || stamp.load(Ordering::Relaxed) > 0).await;
    assert_eq!(
        received.load(Ordering::Relaxed),
        2,
        "frames 1 and 4: the older link's 3 never came in"
    );
}

/// A member's share the viewer did not ask for opens under the room's key as well, and a relay
/// that sent it drew it under the name of the one watched, and broke that one's frames up.
#[tokio::test]
async fn only_the_share_watched_or_asked_for_reaches_the_decoder() {
    const CHANNEL: u32 = 3;
    let (sharer, next, other): (u32, u32, u32) = (7, 9, 8);
    let key = MediaKey::new(CHANNEL, 1, sharer, [5; 32]);
    let part = |sender: u32, frame_id: u32, index: u8, count: u8| {
        let aad = voipc_crypto::build_aad(CHANNEL, 0x14, sender);
        let stream = 11 + sender;
        let sealed =
            voipc_crypto::media_encrypt(&key, stream, frame_id, index.into(), &aad, b"a keyframe")
                .unwrap();
        let packet = VideoPacket::encrypted_fragment(
            true, sender, frame_id, index, count, 0, 1, stream, sealed,
        );
        packet.to_bytes()
    };
    let mut ring = MediaKeyRing::default();
    assert!(ring.install(key.clone(), CHANNEL));
    let screen = crate::app_state::ShareHandles::new();
    screen.watching_user_id.store(sharer, Ordering::SeqCst);
    let pipes = edge_view::Pipes::new(screen.watching_user_id.clone());
    let (core, core_rx) = mpsc::channel(32);
    let (decode_tx, mut decode_rx) = mpsc::channel(32);
    let (tx, _control) = mpsc::unbounded_channel();
    tokio::spawn(video_stream_receiver_task(
        VideoIn::Tunnel(core_rx),
        pipes.video_in,
        Arc::default(),
        decode_tx,
        Arc::new(std::sync::Mutex::new(ring)),
        Arc::new(AtomicU32::new(CHANNEL)),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        ControlTx::new(tx.clone(), PROTOCOL_VERSION),
        super::share::WatchedIds::of(&screen),
        Arc::default(),
        Arc::default(),
        no_cameras(tx),
        super::key_health::KeyHealth::quiet(),
    ));
    let mut shown = async || {
        tokio::time::timeout(std::time::Duration::from_secs(5), decode_rx.recv())
            .await
            .expect("a frame within 5 s")
            .unwrap()
            .sharer
    };
    // The other's whole frame, and one between the halves of the watched one's
    for packet in [
        part(other, 1, 0, 1),
        part(sharer, 1, 0, 2),
        part(other, 2, 0, 1),
        part(sharer, 1, 1, 2),
    ] {
        core.send(packet).await.unwrap();
    }
    assert_eq!(shown().await, sharer, "whole, and first");
    // Asked for: its first keyframe may come before the relay's word
    screen.watch_asked.store(next, Ordering::SeqCst);
    core.send(part(next, 1, 0, 1)).await.unwrap();
    assert_eq!(shown().await, next);
    // Refused: no more of it
    super::share::ask_over(&screen, next);
    core.send(part(next, 2, 0, 1)).await.unwrap();
    core.send(part(sharer, 2, 0, 1)).await.unwrap();
    assert_eq!(shown().await, sharer);
}

/// R10: a keyframe that comes after a lost frame counts the loss but asks for no other key: it
/// needs nothing before it. Asking anyway made each key that came after a loss ask for the next
/// one (2.3: every key after the start answers a request), on a link where a key takes longer
/// than the second between two asks.
#[tokio::test]
async fn a_keyframe_after_a_gap_counts_the_loss_and_asks_for_no_other_key() {
    const CHANNEL: u32 = 3;
    const SHARER: u32 = 7;
    let key = MediaKey::new(CHANNEL, 1, SHARER, [5; 32]);
    let packet = |frame_id: u32, is_key: bool| {
        let kind = if is_key { 0x14 } else { 0x13 };
        let aad = voipc_crypto::build_aad(CHANNEL, kind, SHARER);
        let sealed =
            voipc_crypto::media_encrypt(&key, 11, frame_id, 0, &aad, b"a keyframe").unwrap();
        VideoPacket::encrypted_fragment(is_key, SHARER, frame_id, 0, 1, 0, 1, 11, sealed).to_bytes()
    };
    let frame = |frame_id: u32| packet(frame_id, true);
    let mut ring = MediaKeyRing::default();
    assert!(ring.install(key.clone(), CHANNEL));
    let watching = Arc::new(AtomicU32::new(SHARER));
    let edge_view::Pipes {
        out, gen, video_in, ..
    } = edge_view::Pipes::new(watching.clone());
    let dropped = Arc::new(AtomicU32::new(0));
    let ended = Arc::new(AtomicU32::new(0));
    let (_core, core_rx) = mpsc::channel(8);
    let (decode_tx, mut decode_rx) = mpsc::channel(8);
    let (tx, mut control) = mpsc::unbounded_channel();
    tokio::spawn(video_stream_receiver_task(
        VideoIn::Tunnel(core_rx),
        video_in,
        Arc::default(),
        decode_tx,
        Arc::new(std::sync::Mutex::new(ring)),
        Arc::new(AtomicU32::new(CHANNEL)),
        Arc::default(),
        dropped.clone(),
        Arc::default(),
        ControlTx::new(tx.clone(), PROTOCOL_VERSION),
        super::share::WatchedIds::only(watching),
        ended.clone(),
        Arc::default(),
        no_cameras(tx),
        super::key_health::KeyHealth::quiet(),
    ));
    gen.store(1, Ordering::Release);
    let is_ask = |frame: Vec<u8>| {
        matches!(
            voipc_protocol::codec::decode_client_msg(&frame[4..]).unwrap(),
            ClientMessage::RequestKeyframe { .. }
        )
    };

    out.video.send((1, vec![frame(1)])).await.unwrap();
    let first = decode_rx.recv().await.unwrap();
    assert!(first.key && !first.gap);
    assert_eq!(first.sharer, SHARER, "the decoder is told whose it is");
    // Past the second between two asks: an ask the gap made would go out at once
    tokio::time::sleep(Duration::from_millis(1100)).await;
    while let Ok(frame) = control.try_recv() {
        assert!(is_ask(frame), "only the watch's own ask so far");
    }

    out.video.send((1, vec![frame(3)])).await.unwrap(); // frame 2 lost on the way
    let third = decode_rx.recv().await.unwrap();
    assert!(third.key && third.gap, "handed on as a key after a gap");
    assert_eq!(dropped.load(Ordering::Relaxed), 1, "the lost frame counts");
    let asked = tokio::time::timeout(Duration::from_millis(300), async {
        while let Some(frame) = control.recv().await {
            if is_ask(frame) {
                return;
            }
        }
    })
    .await;
    assert!(asked.is_err(), "no other key asked for after a key");

    // The watch ends. A late frame of it opens no decoder again, and the next watch of the same
    // share starts on its keyframe: what went by between the two was not lost
    ended.fetch_add(1, Ordering::SeqCst);
    let late = packet(4, false);
    out.video.send((1, vec![late])).await.unwrap();
    out.video.send((1, vec![frame(9)])).await.unwrap();
    let next = decode_rx.recv().await.unwrap();
    assert!(next.key && !next.gap, "{next:?}");
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        1,
        "nothing more counts as lost"
    );
}

/// 2.3: a viewer that waits for a keyframe asks at once and again each second, also when no
/// packet comes to ask on (a still share, whose periodic key is 30 s away): a request the
/// relay's budget refused, or a key lost on the way, is not left to that key.
#[tokio::test]
async fn a_viewer_waiting_for_a_keyframe_asks_again_each_second_without_packets() {
    const SHARER: u32 = 7;
    let watching = Arc::new(AtomicU32::new(SHARER));
    let pipes = edge_view::Pipes::new(watching.clone());
    let (_core, core_rx) = mpsc::channel(8);
    let (decode_tx, _decode_rx) = mpsc::channel(8);
    let (tx, mut control) = mpsc::unbounded_channel();
    tokio::spawn(video_stream_receiver_task(
        VideoIn::Tunnel(core_rx),
        pipes.video_in,
        Arc::default(),
        decode_tx,
        Arc::new(std::sync::Mutex::new(MediaKeyRing::default())),
        Arc::new(AtomicU32::new(3)),
        Arc::default(),
        Arc::default(),
        Arc::default(),
        ControlTx::new(tx.clone(), PROTOCOL_VERSION),
        super::share::WatchedIds::only(watching),
        Arc::default(),
        Arc::default(),
        no_cameras(tx),
        super::key_health::KeyHealth::quiet(),
    ));
    let started = std::time::Instant::now();
    let mut asked = Vec::new();
    while asked.len() < 2 {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(3), control.recv())
            .await
            .expect("an ask within 3 s, with no packet coming")
            .expect("the control channel");
        if let ClientMessage::RequestKeyframe { sharer_user_id } =
            voipc_protocol::codec::decode_client_msg(&frame[4..]).unwrap()
        {
            assert_eq!(sharer_user_id, SHARER);
            asked.push(started.elapsed());
        }
    }
    assert!(
        asked[0] < std::time::Duration::from_millis(500),
        "at once: {asked:?}"
    );
    let gap = asked[1] - asked[0];
    assert!(
        gap >= std::time::Duration::from_millis(990)
            && gap < std::time::Duration::from_millis(1500),
        "a second later, not sooner: {asked:?}"
    );
}

// ── Voice under the group key (plan part 5) ──

/// The room of the group-key tests.
pub(crate) const ROOM: u32 = 9;

/// An epoch of the room as `GroupKeying` holds it: `(e, D_e, CK_e)`.
pub(crate) type Epoch = (u32, [u8; 32], [u8; 32]);

/// The seat of member `sid`, by the roster: member 1 is signed in, so its account names
/// it; the others are named by their connection.
fn seat(sid: u32) -> (u32, voipc_crypto::group_key::MemberId, [u8; 8]) {
    use voipc_crypto::group_key::MemberId;
    let m = match sid {
        1 => MemberId::Account([1; 16]),
        u => MemberId::Conn(u),
    };
    (sid, m, [sid as u8; 8])
}

/// The room's keys as `GroupKeying` hands them to member `own` (`GkOut::voice`, which
/// `gk_net` installs): the epochs it holds, its own seat and the roster's.
pub(crate) fn voice_keys(
    own: u32,
    epochs: &[Epoch],
    roster: &[u32],
) -> voipc_crypto::group_state::VoiceKeys {
    use voipc_crypto::group_key::GroupKind;
    let (_, m, tag) = seat(own);
    voipc_crypto::group_state::VoiceKeys {
        channel_id: ROOM,
        group: voipc_crypto::group_state::group_id(GroupKind::Voice, "", &[7; 16], ROOM),
        gen: [3; 16],
        epochs: epochs
            .iter()
            .map(|(e, d_e, ck)| (*e, *d_e, voipc_crypto::account::Zeroizing::new(*ck)))
            .collect(),
        own: (m, tag),
        seats: roster.iter().map(|u| seat(*u)).collect(),
        switch_at: 0,
        new_generation: false,
    }
}

/// One member's voice path: the ring its receive and send sites share.
struct App {
    sid: u32,
    ring: Arc<std::sync::Mutex<MediaKeyRing>>,
    sequence: AtomicU32,
}

impl App {
    fn new(sid: u32) -> App {
        App {
            sid,
            ring: Arc::default(),
            sequence: AtomicU32::new(1),
        }
    }

    /// What `GroupKeying` hands it: a welcome, a roster, an opening.
    fn take(&self, epochs: &[Epoch], roster: &[u32]) {
        let keys = voice_keys(self.sid, epochs, roster);
        assert!(self.ring.lock().unwrap().install_gk(&keys, ROOM));
    }

    /// A voice frame, sealed as the capture thread seals one.
    fn speak(&self) -> Vec<u8> {
        let ring = self.ring.lock().unwrap();
        let (key, stream) = (ring.current().unwrap(), ring.stream_id());
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let aad = voipc_crypto::build_aad(ROOM, 0x05, self.sid);
        let sealed = voipc_crypto::media_encrypt(key, stream, sequence, 0, &aad, b"opus").unwrap();
        VoicePacket::encrypted_voice(self.sid, sequence, key.key_id, stream, sealed).to_bytes()
    }

    /// A position beacon, from the beacon task's own send.
    fn beacon(&self) -> Vec<u8> {
        let (tx, mut rx) = mpsc::channel(1);
        let room = AtomicU32::new(ROOM);
        send_position_parts(
            &tx,
            &self.ring,
            self.sid,
            &room,
            &self.sequence,
            [1., 2., 3.],
        );
        rx.try_recv().unwrap()
    }

    /// Whether a voice frame or a beacon opens here, read as the datagram receiver
    /// reads one.
    fn hears(&self, buf: &[u8]) -> bool {
        let at = |i: usize| u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
        let key_id = u16::from_be_bytes([buf[9], buf[10]]);
        let header = voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
        let mut ring = self.ring.lock().unwrap();
        let opened = open_media(
            &mut ring,
            ROOM,
            buf[0],
            at(1),
            at(11),
            key_id,
            (at(5), 0),
            &buf[header..],
        );
        opened.is_some_and(|o| o.is_ok())
    }
}

/// Plan part 5 (the V3 row's three-member room): three apps on the paths the native app
/// sends and receives on. Each derives its own key from its seat and every other one the
/// same key from the roster, after a join as before it. After a leave the others go to the
/// next epoch, which the leaver cannot open, and the leaver's own frames open nowhere.
#[test]
fn under_the_group_key_members_hear_each_other_after_a_join_and_a_leaver_no_next_epoch() {
    let e1: Epoch = (1, rand::random(), rand::random());
    let e2: Epoch = (2, rand::random(), rand::random());
    let (a, b, c) = (App::new(1), App::new(2), App::new(3));
    a.take(&[e1], &[1, 2]);
    b.take(&[e1], &[1, 2]);
    assert!(b.hears(&a.speak()) && a.hears(&b.speak()) && a.hears(&b.beacon()));

    // C joins: its welcome brings it the epoch, the roster brings its seat to the others
    c.take(&[e1], &[1, 2, 3]);
    a.take(&[e1], &[1, 2, 3]);
    b.take(&[e1], &[1, 2, 3]);
    for (from, to) in [(&a, &b), (&a, &c), (&b, &a), (&b, &c), (&c, &a), (&c, &b)] {
        assert!(to.hears(&from.speak()), "{} hears {}", to.sid, from.sid);
        assert!(to.hears(&from.beacon()), "{} places {}", to.sid, from.sid);
    }
    let (own, stream) = {
        let ring = c.ring.lock().unwrap();
        (ring.current().unwrap().key_bytes, ring.stream_id())
    };
    for other in [&a, &b] {
        let mut ring = other.ring.lock().unwrap();
        let derived = ring.get_for(ROOM, c.sid, stream, 1).unwrap();
        assert_eq!(derived.key_bytes, own, "the joiner's key, derived alike");
    }
    let in_flight = a.speak();

    // C leaves: the opening commit's epoch reaches A and B only
    a.take(&[e1, e2], &[1, 2]);
    b.take(&[e1, e2], &[1, 2]);
    let (from_a, from_b) = (a.speak(), b.speak());
    assert_eq!(
        u16::from_be_bytes([from_a[9], from_a[10]]),
        2,
        "the next epoch"
    );
    assert!(b.hears(&from_a) && a.hears(&from_b) && b.hears(&a.beacon()));
    assert!(
        b.hears(&in_flight),
        "a frame in flight under the epoch before"
    );
    assert!(
        !c.hears(&from_a) && !c.hears(&from_b) && !c.hears(&b.beacon()),
        "the leaver opens no frame of the next epoch"
    );
    assert!(
        !a.hears(&c.speak()) && !b.hears(&c.speak()),
        "and the roster seats it no more"
    );
}

/// With no group key (a relay below 26, or `GroupKeys {on: false}`) every receive site
/// opens what it did before: under the room's key of the generation the packet names,
/// whoever sent it.
#[test]
fn without_the_group_key_every_receive_site_opens_under_the_rooms_key() {
    let (a, b) = (App::new(1), App::new(2));
    for app in [&a, &b] {
        let key = MediaKey::new(ROOM, 4, 1, [9; 32]);
        assert!(app.ring.lock().unwrap().install(key, ROOM));
    }
    assert!(b.hears(&a.speak()) && a.hears(&b.speak()) && a.hears(&b.beacon()));
    let stranger = App::new(3);
    let other = MediaKey::new(ROOM, 5, 1, [8; 32]);
    assert!(stranger.ring.lock().unwrap().install(other, ROOM));
    assert!(!a.hears(&stranger.speak()), "a generation not held");
}

/// Plan part 5: under the group key no sender key and no media key goes to a member of
/// the room we stand in (a join, a bundle answered, a key to reciprocate all hand them on
/// here). On the old path, with no `GroupKeys` or `on: false`, the same member gets both.
#[tokio::test(flavor = "multi_thread")]
async fn under_the_group_key_no_sender_or_media_key_goes_to_a_member() {
    let (own, peer) = (1u32, 2u32);
    let own_ik = voipc_crypto::generate_identity_key_pair();
    let peer_ik = voipc_crypto::generate_identity_key_pair();
    let mut peer_stores = voipc_crypto::SignalStores::new(&peer_ik, 1002);
    voipc_crypto::prekey::generate_prekeys(&mut peer_stores, &peer_ik).unwrap();
    let bundle = voipc_crypto::prekey::bundle(&peer_stores).unwrap();
    let first_frames = [
        ServerMessage::ChannelList { channels: vec![] },
        ServerMessage::GroupKeys {
            on: false,
            run: [7; 16],
            clock: 0,
        },
        ServerMessage::GroupKeys {
            on: true,
            run: [7; 16],
            clock: 0,
        },
    ];
    for first in first_frames {
        let mut stores = voipc_crypto::SignalStores::new(&own_ik, 1001);
        stores.own_user_id = own;
        voipc_crypto::session::establish_session(&mut stores, peer, &bundle)
            .await
            .unwrap();
        let mut sig = SignalState {
            stores: Some(stores),
            ..Default::default()
        };
        sig.channels.set_members(ROOM, [own, peer]);
        sig.gk.first_frame(&first);
        let group_key = sig.gk.on();
        let signal = Arc::new(std::sync::Mutex::new(sig));
        let ring = Arc::new(std::sync::Mutex::new(MediaKeyRing::default()));
        let key = MediaKey::new(ROOM, 0, own, [4; 32]);
        assert!(ring.lock().unwrap().install(key, ROOM));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tcp_tx = ControlTx::new(tx, PROTOCOL_VERSION);
        distribute_sender_key_to_user(ROOM, peer, own, &signal, &ring, &tcp_tx).await;
        let sent: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|f| voipc_protocol::codec::decode_client_msg(&f[4..]).unwrap())
            .collect();
        let handed = sent.iter().any(|m| {
            matches!(m, ClientMessage::DistributeSenderKey { target_user_id, .. } if *target_user_id == peer)
        }) && sent.iter().any(|m| {
            matches!(m, ClientMessage::DistributeMediaKey { target_user_id, .. } if *target_user_id == peer)
        });
        if group_key {
            assert!(sent.is_empty(), "under the group key: {sent:?}");
        } else {
            assert!(handed, "the old path, after {first:?}: {sent:?}");
        }
    }
}

/// Plan part 5: a share is watched under its sharer's own key, its fragments sealed as
/// the share's send site seals them (`current()`, the ring's stream), through the real
/// video receiver. A sharer the viewer's roster does not seat shows nothing.
#[tokio::test]
async fn under_the_group_key_a_share_is_watched_under_its_sharers_own_key() {
    let e1: Epoch = (1, rand::random(), rand::random());
    let (sharer, viewer, outsider) = (App::new(1), App::new(2), App::new(3));
    sharer.take(&[e1], &[1, 2]);
    viewer.take(&[e1], &[1, 2]);
    outsider.take(&[e1], &[1, 2, 3]);
    let keyframe = |app: &App, frame_id: u32| {
        let ring = app.ring.lock().unwrap();
        let (key, stream) = (ring.current().unwrap(), ring.stream_id());
        let aad = voipc_crypto::media_keys::build_aad(ROOM, 0x14, app.sid);
        let sealed =
            voipc_crypto::media_encrypt(key, stream, frame_id, 0, &aad, b"a keyframe").unwrap();
        VideoPacket::encrypted_fragment(
            true, app.sid, frame_id, 0, 1, 0, key.key_id, stream, sealed,
        )
        .to_bytes()
    };
    let screen = crate::app_state::ShareHandles::new();
    screen.watching_user_id.store(sharer.sid, Ordering::Relaxed);
    let pipes = edge_view::Pipes::new(screen.watching_user_id.clone());
    let received = Arc::new(AtomicU32::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    let (core, core_rx) = mpsc::channel(8);
    let (decode_tx, _decode_rx) = mpsc::channel(8);
    let (tx, _control) = mpsc::unbounded_channel();
    tokio::spawn(video_stream_receiver_task(
        VideoIn::Tunnel(core_rx),
        pipes.video_in,
        Arc::default(),
        decode_tx,
        viewer.ring.clone(),
        Arc::new(AtomicU32::new(ROOM)),
        received.clone(),
        Arc::default(),
        bytes.clone(),
        ControlTx::new(tx.clone(), PROTOCOL_VERSION),
        super::share::WatchedIds::of(&screen),
        Arc::default(),
        Arc::default(),
        no_cameras(tx),
        super::key_health::KeyHealth::quiet(),
    ));

    core.send(keyframe(&sharer, 1)).await.unwrap();
    until("the sharer's frame", || {
        received.load(Ordering::Relaxed) == 1
    })
    .await;
    // Asked for, so its frames are looked at: it is the key that is not there
    screen.watch_asked.store(outsider.sid, Ordering::Relaxed);
    let before = bytes.load(Ordering::Relaxed);
    core.send(keyframe(&outsider, 2)).await.unwrap();
    until("the outsider's frame read", || {
        bytes.load(Ordering::Relaxed) > before
    })
    .await;
    core.send(keyframe(&sharer, 3)).await.unwrap();
    until("the sharer's next frame", || {
        received.load(Ordering::Relaxed) > 1
    })
    .await;
    assert_eq!(
        received.load(Ordering::Relaxed),
        2,
        "the outsider's frame never came together"
    );
}

// ── Transmit, mute and the push-to-talk microphone (network/capture.rs) ──

use super::capture::*;

/// set_mute sets, never toggles: twice muted stays muted, and a user's
/// own tap that lands before it cannot leave it unmuted (one atomic
/// step: a tap is wholly before or after it). The phone-call hook's old
/// read-then-toggle did unmute in that interleaving (the control).
#[test]
fn set_mute_sets_and_a_racing_toggle_cannot_unmute_it() {
    use std::sync::atomic::AtomicBool;
    let f = AtomicBool::new(false);
    assert!(set_flag(&f, true));
    assert!(!set_flag(&f, true), "the second call changes nothing");
    assert!(f.load(Ordering::Relaxed));

    // The interleaving the hook lost: read unmuted, the user mutes, then
    // the hook acts. A set leaves it muted, a toggle unmuted.
    let f = AtomicBool::new(false);
    let read = f.load(Ordering::Relaxed);
    f.fetch_xor(true, Ordering::Relaxed); // the user's tap
    assert!(!read);
    set_flag(&f, true);
    assert!(f.load(Ordering::Relaxed), "set_mute(true) after a tap");
    let g = AtomicBool::new(false);
    let read = g.load(Ordering::Relaxed);
    g.fetch_xor(true, Ordering::Relaxed);
    if !read {
        g.fetch_xor(true, Ordering::Relaxed); // the old hook's toggle
    }
    assert!(!g.load(Ordering::Relaxed), "control: the old hook unmuted");
}

/// Mic privacy (1.15, warm push-to-talk): muted closes the microphone
/// whatever the key does, so nothing runs while muted (the capture task
/// that holds the device ends, and with it the stream's callbacks);
/// unmuted opens it again, which is the cold start an unmute pays.
/// Deafen and the mic test close it between presses; voice activation
/// and always-on keep 1.14's rules, and so does a host without capture
/// timestamps (Android).
#[test]
fn muted_means_the_microphone_is_off() {
    use crate::app_state::VoiceMode::{AlwaysOn, Ptt, Vad};
    for held in [false, true] {
        assert_eq!(
            ptt_mic_plan(true, Ptt, true, false, false, held),
            MicPlan::Close
        );
        assert_eq!(
            ptt_mic_plan(true, Ptt, true, true, true, held),
            MicPlan::Close
        );
    }
    assert_eq!(
        ptt_mic_plan(true, Ptt, false, false, false, false),
        MicPlan::Open
    );
    assert_eq!(
        ptt_mic_plan(true, Ptt, false, false, false, true),
        MicPlan::Open
    );
    // deafened, or lent to the mic test: closed between presses, a held
    // press keeps it until its release
    for (deaf, test) in [(true, false), (false, true)] {
        assert_eq!(
            ptt_mic_plan(true, Ptt, false, deaf, test, false),
            MicPlan::Close
        );
        assert_eq!(
            ptt_mic_plan(true, Ptt, false, deaf, test, true),
            MicPlan::Leave
        );
    }
    for mode in [Vad, AlwaysOn] {
        for muted in [false, true] {
            assert_eq!(
                ptt_mic_plan(true, mode, muted, false, false, false),
                MicPlan::Leave
            );
        }
    }
    assert_eq!(
        ptt_mic_plan(false, Ptt, false, false, false, false),
        MicPlan::Leave
    );
    assert_eq!(
        ptt_mic_plan(false, Ptt, true, false, false, false),
        MicPlan::Leave
    );
}

/// Mic privacy (w3-warm review F1): a press whose microphone did not
/// open leaves no key down, since the UI sends no release for it; a
/// game's hold stays the game's to release.
#[test]
fn a_press_that_failed_to_open_holds_nothing() {
    use std::sync::atomic::AtomicBool;
    let keys = l4f_audio::voice_send::KeyLog::new();
    let (user, game) = (AtomicBool::new(true), AtomicBool::new(false));
    keys.set(true);
    forget_failed_press(&user, &game, &keys);
    assert!(!keys.held() && !user.load(Ordering::Relaxed));

    let (user, game) = (AtomicBool::new(true), AtomicBool::new(true));
    keys.set(true);
    forget_failed_press(&user, &game, &keys);
    assert!(keys.held() && !user.load(Ordering::Relaxed));
}

/// F1's wiring (w3-warm review), as the source says it: the microphone
/// opened for the call is opened as the call's (its gate starts closed),
/// a failed press is forgotten, and the presses open as presses.
#[test]
fn the_calls_microphone_and_a_failed_press_are_wired() {
    // The microphone's wiring lives in network/capture.rs (it has no tests of its own in it)
    let code = include_str!("capture.rs");
    let body = |from: &str| -> &str {
        let at = code.find(from).expect(from);
        let body = &code[at..];
        &body[..body.find("\n}\n").expect("the end of the fn")]
    };
    let settle = body("pub(crate) async fn settle_ptt_mic(");
    assert!(settle.contains("MicOpener::Call") && !settle.contains("MicOpener::Press"));
    let press = body("pub(crate) async fn do_start_transmit(");
    assert!(press.contains("MicOpener::Press") && press.contains("forget_failed_press("));
    let game = body("pub(crate) async fn sdk_set_transmit(");
    assert!(game.contains("MicOpener::Press") && !game.contains("MicOpener::Call"));
}

/// Row 5.3: a share's sound (its key flagged) gets a stereo lane, which plays its sides
/// apart; a voice keeps its mono lane.
#[test]
fn a_shares_sound_gets_a_stereo_lane_and_a_voice_a_mono_one() {
    use crate::network::mixer::{mix_source, MixSources, SCREEN_AUDIO_FLAG};
    let clock = l4f_audio::mix_thread::ArrivalClock::new();
    let mut sources = MixSources::new();
    let mut log = None;
    let share = mix_source(&mut sources, 7 | SCREEN_AUDIO_FLAG, &clock, &mut log).unwrap();
    assert_eq!(share.lane.channels(), 2);
    let voice = mix_source(&mut sources, 7, &clock, &mut log).unwrap();
    assert_eq!(voice.lane.channels(), 1);
}

/// Row 5.7: a share's sound plays at the share sound's own volume, not at its sharer's voice
/// volume; a voice plays at the volume set for that person, as before.
#[test]
fn a_shares_sound_has_its_own_volume_and_a_voice_its_persons() {
    use crate::network::mixer::lane_volume;
    let mut volumes = HashMap::new();
    volumes.insert(7u32, 0.3f32);
    assert_eq!(
        lane_volume(false, 7, &volumes, 1.5),
        0.3,
        "the sharer's voice"
    );
    assert_eq!(
        lane_volume(true, 7, &volumes, 1.5),
        1.5,
        "the sharer's share"
    );
    assert_eq!(
        lane_volume(false, 8, &volumes, 1.5),
        1.0,
        "a person never set"
    );
}

/// W5 review R2: the desktop's JPEG path tells the page, with each picture shown, when the first
/// frame since the last one came and whether frames went missing since. The relay sends nothing
/// while it drops a viewer's frames, and the keyframe that ends the drop is shown at once: without
/// the gap the page counted no freeze for a picture that stood 18 s.
#[test]
fn a_shown_picture_tells_when_its_first_frame_came_and_whether_frames_went_missing() {
    let mut unshown = Unshown::default();
    // Frames in order: the first's time, no gap
    unshown.came(1_000);
    unshown.took(false);
    unshown.came(1_033);
    unshown.took(false);
    assert_eq!(unshown.shown(1_040), (1_000, false));
    // Nothing unshown after it: a picture with no frame before it says its own time
    assert_eq!(unshown.shown(1_050), (1_050, false));
    // The relay's drop: nothing for 18 s, then the keyframe after the gap, shown at once
    unshown.came(19_050);
    unshown.took(true);
    assert_eq!(unshown.shown(19_065), (19_050, true));
    // A gap on a frame decoded while the picture waited, then frames in order: still told
    unshown.came(20_000);
    unshown.took(true);
    unshown.took(false);
    unshown.came(20_100);
    unshown.took(false);
    assert_eq!(unshown.shown(20_400), (20_000, true));
    assert_eq!(unshown.shown(20_433), (20_433, false), "told once");
}

/// Row 5.6: the mixer tells where a share's sound stands: a frame played from a packet sent at
/// 1 000 ms, mixed with 60 ms queued ahead of it at wall clock E, leaves the mix at E + 60, so
/// the share's sound stands at E + 60 - 1 000. A concealed frame (the same sender time again)
/// says nothing; another sharer is not this one; a second without sound and it is gone.
#[test]
fn the_mixer_says_where_a_shares_sound_stands_as_it_leaves_the_mix() {
    use crate::network::mixer::{SharePlayed, ShareSoundClock};
    let clock = ShareSoundClock::default();
    let mut played = SharePlayed::default();
    let t0 = std::time::Instant::now();
    let e = 1_700_000_000_000.0f64;
    played.begin();
    played.note(7, Some(1_000));
    played.note(9, None);
    played.left(2_880, e, &clock, t0);
    assert_eq!(clock.offset(7, t0), Some(e + 60.0 - 1_000.0));
    assert_eq!(clock.offset(9, t0), None, "no sender time: nothing");
    // Concealed: the lane still says 1 000; nothing new is told, the old place stands
    played.begin();
    played.note(7, Some(1_000));
    played.left(0, e + 20.0, &clock, t0);
    assert_eq!(clock.offset(7, t0), Some(e + 60.0 - 1_000.0));
    // The next packet's frame
    played.begin();
    played.note(7, Some(1_020));
    played.left(2_880, e + 40.0, &clock, t0);
    assert_eq!(clock.offset(7, t0), Some(e + 40.0 + 60.0 - 1_020.0));
    // A mix that never reached the device tells nothing
    played.begin();
    played.note(7, Some(1_040));
    played.begin();
    played.left(0, e + 200.0, &clock, t0);
    assert_eq!(clock.offset(7, t0), Some(e + 40.0 + 60.0 - 1_020.0));
    // Stale after a second
    let later = t0 + std::time::Duration::from_millis(1_001);
    assert_eq!(clock.offset(7, later), None);
}

/// A connection's cameras with none watched, for the video receiver's tests.
fn no_cameras(tx: mpsc::UnboundedSender<Vec<u8>>) -> Arc<super::camera_view::CameraView> {
    super::camera_view::CameraView::new(
        1,
        ControlTx::new(tx, PROTOCOL_VERSION),
        Arc::new(AtomicBool::new(true)),
        Arc::new(|_, _| {}),
        Arc::new(|_, _| {}),
    )
}

/// A camera's fragments (0x16/0x17) go to the tile of their sender, opened under the camera's own
/// type, and never count as the share's; a camera no tile shows is dropped unopened, and the
/// share's assembler never sees a camera's frame (it would start over on another kind).
#[tokio::test]
async fn a_cameras_fragments_go_to_its_tile_and_never_count_as_the_shares() {
    use voipc_protocol::video::VideoPacketType;
    const CHANNEL: u32 = 3;
    const SHARER: u32 = 7;
    const CAMERA: u32 = 9;
    const UNWATCHED: u32 = 11;
    let key = MediaKey::new(CHANNEL, 1, CAMERA, [5; 32]);
    let camera_key = |sender: u32, frame_id: u32| {
        let aad = voipc_crypto::build_aad(CHANNEL, 0x17, sender);
        let sealed =
            voipc_crypto::media_encrypt(&key, 11, frame_id, 0, &aad, b"a camera key").unwrap();
        let mut p = VideoPacket::encrypted_fragment(true, sender, frame_id, 0, 1, 0, 1, 11, sealed);
        p.packet_type = VideoPacketType::EncryptedCameraKeyframeFragment;
        p.to_bytes()
    };
    let mut ring = MediaKeyRing::default();
    assert!(ring.install(key.clone(), CHANNEL));
    let watching = Arc::new(AtomicU32::new(SHARER));
    let edge_view::Pipes { video_in, .. } = edge_view::Pipes::new(watching.clone());
    let stamp = Arc::new(AtomicU64::new(0));
    let received = Arc::new(AtomicU32::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    let (core, core_rx) = mpsc::channel(8);
    let (decode_tx, mut decode_rx) = mpsc::channel(8);
    let (tx, _control) = mpsc::unbounded_channel();
    let cameras = super::camera_view::CameraView::new(
        1,
        ControlTx::new(tx.clone(), PROTOCOL_VERSION),
        Arc::new(AtomicBool::new(true)),
        Arc::new(|_, _| {}),
        Arc::new(|_, _| {}),
    );
    cameras.started(CAMERA, VideoCodec::H264, 640, 360);
    cameras.started(UNWATCHED, VideoCodec::H264, 640, 360);
    cameras.watch(vec![CAMERA]);
    cameras.tick(std::time::Instant::now() + super::camera_view::WATCH_SETTLE);
    assert!(cameras.watches(CAMERA) && !cameras.watches(UNWATCHED));
    tokio::spawn(video_stream_receiver_task(
        VideoIn::Tunnel(core_rx),
        video_in,
        stamp.clone(),
        decode_tx,
        Arc::new(std::sync::Mutex::new(ring)),
        Arc::new(AtomicU32::new(CHANNEL)),
        received.clone(),
        Arc::default(),
        bytes.clone(),
        ControlTx::new(tx, PROTOCOL_VERSION),
        super::share::WatchedIds::only(watching),
        Arc::default(),
        Arc::default(),
        cameras.clone(),
        super::key_health::KeyHealth::quiet(),
    ));

    let one = camera_key(CAMERA, 1);
    let wire = one.len() as u64;
    core.send(one).await.unwrap();
    core.send(camera_key(UNWATCHED, 1)).await.unwrap();
    let tile_got = || {
        cameras
            .stats()
            .first()
            .is_some_and(|t| t.frames_recv == 1 && t.bytes_recv == wire)
    };
    until("the camera's frame at its tile", tile_got).await;
    // The share saw none of it
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(received.load(Ordering::Relaxed), 0);
    assert_eq!(bytes.load(Ordering::Relaxed), 0);
    assert_eq!(stamp.load(Ordering::Relaxed), 0);
    assert!(decode_rx.try_recv().is_err());
    assert_eq!(cameras.stats().len(), 1, "no tile for a camera not watched");
}

/// K2: a message sent again goes under the id it had, so who got it after all has it once.
#[test]
fn a_message_sent_again_keeps_its_id() {
    use super::messaging::id_to_send;
    let fresh = id_to_send(None).unwrap();
    assert_eq!(fresh.len(), 32);
    assert_ne!(fresh, id_to_send(None).unwrap());
    assert_eq!(id_to_send(Some(fresh.clone())), Ok(fresh));
    assert!(id_to_send(Some("no id".into())).is_err());
}

/// Every way a person takes into a voice channel counts as their own move, or a game's next
/// `hello` puts them back (S-030): joining, making a room, taking an invite. Only the game asks
/// for a seat without one.
#[test]
fn every_way_into_a_voice_channel_is_the_persons_own_move() {
    let moved = AtomicU64::new(0);
    let asks = VoiceAsks::default();
    person_moves(&moved, &asks);
    assert_eq!(moved.load(Ordering::Relaxed), 1);
    assert!(take_voice_ask(&asks), "and the seat is asked for");
    for (file, code, ways) in [
        ("commands.rs", include_str!("../commands.rs"), 2),
        ("roster.rs", include_str!("roster.rs"), 1),
    ] {
        assert_eq!(code.matches("person_moves(").count(), ways, "{file}");
        assert_eq!(code.matches("ask_voice(").count(), 0, "{file}");
    }
}
