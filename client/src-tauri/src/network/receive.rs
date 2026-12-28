//! Media in: voice and screen-audio datagrams to the mixer, video fragments to frames (a
//! camera's to its tile, `camera_view.rs`), and the decode and render of the share we watch.

use super::share::WatchedIds;
use super::*;
use voipc_protocol::video::AssembledFrame;

#[cfg(test)]
mod tests;

/// Server → client datagrams: voice (0x05), end-of-transmission (0x02) and
/// screen-share audio (0x15), decrypted and fed to the mixer's per-source
/// jitter buffers; also drives the speaking indicator, and turns the pong to
/// our keepalive ping (0x04) into the latency display. Video arrives on its
/// own (`video_stream_receiver_task`). `tunnel`: the link is the TCP fallback,
/// which the latency display says. `edge`: the watched share's screen audio when it
/// comes from a media edge, which goes the same way as the relay's.
#[allow(clippy::too_many_arguments)]
pub(super) async fn datagram_receiver_task(
    mut input: DatagramIn,
    mut edge: edge_view::EdgeIn<bytes::Bytes>,
    tunnel: bool,
    app_handle: tauri::AppHandle,
    mix_in: l4f_audio::mix_thread::HandoverTx,
    mut eot_taken: mpsc::UnboundedReceiver<u32>,
    screen_audio_recv_count: Arc<AtomicU32>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    server: Arc<str>,
    is_voice: Arc<AtomicBool>,
    probes: Option<Arc<super::camera::probe::TunnelProbes>>,
    key_health: Arc<super::key_health::KeyHealth>,
    watched: WatchedIds,
) {
    use l4f_audio::mix_thread::Inbound;
    // A game hears who talks only in the call it is placing people in
    let in_voice = || is_voice.load(Ordering::Relaxed);
    let mut recv_count: u64 = 0;
    let (mut key_log, mut decrypt_log, mut source_log) = (None, None, None);
    // Track last voice packet time per user for speaking timeout
    let mut last_voice_time: HashMap<u32, std::time::Instant> = HashMap::new();
    let mut speaking_timeout = tokio::time::interval(std::time::Duration::from_millis(300));
    speaking_timeout.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    const SPEAKING_TIMEOUT_MS: u128 = 500;

    loop {
        tokio::select! {
            // Cancel-safe, so the speaking sweep may win the race (edge_view::merged)
            received = edge_view::merged(input.recv(), &mut edge) => {
                let Some(datagram) = received else {
                    break;
                };
                let buf: &[u8] = &datagram;
                let n = buf.len();
                if n == 0 {
                    continue;
                }
                recv_count += 1;
                let packet_type = buf[0];

                if recv_count == 1 {
                    info!("media path established: first datagram type=0x{:02x} len={}", packet_type, n);
                }

                match packet_type {
                    // Encrypted voice only. Plaintext types (0x01, 0x10-0x12)
                    // are never produced by a keyed client and are dropped on
                    // receive so nothing unauthenticated can reach the mixer.
                    0x05 => {
                        let header_size = voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
                        if n < header_size {
                            continue;
                        }
                        let session_id =
                            u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
                        let sequence =
                            u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]);

                        // The key generation and the sender's own nonce prefix,
                        // both from the packet: a rotation leaves packets in
                        // flight under the old key_id, and every sender has its
                        // own stream_id under the one channel key.
                        let key_id = u16::from_be_bytes([buf[9], buf[10]]);
                        let stream_id =
                            u32::from_be_bytes([buf[11], buf[12], buf[13], buf[14]]);

                        let opened = open_media(
                            &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                            channel_id.load(Ordering::Relaxed),
                            0x05,
                            session_id,
                            stream_id,
                            key_id,
                            (sequence, 0),
                            &buf[header_size..n],
                        );
                        let opus_data: Vec<u8> = match opened {
                            Some(Ok(decrypted)) => {
                                key_health.opened(session_id);
                                decrypted
                            }
                            Some(Err(e)) => {
                                key_health.failed(session_id, "voice: the key does not fit");
                                if log_due(&mut decrypt_log) {
                                    warn!(
                                        "Voice decryption failed from session {}: {}",
                                        session_id, e
                                    );
                                }
                                continue;
                            }
                            None => {
                                key_health.failed(session_id, "voice: no key");
                                if log_due(&mut key_log) {
                                    warn!("Received encrypted voice but no media key available");
                                }
                                continue;
                            }
                        };

                        // Hand it to the mixer's thread, which pushes it into
                        // the per-user jitter buffer (in arrival order, at
                        // its arrival time) before its next 20ms frame: no
                        // wait on the mixer, whatever it is decoding
                        if !mix_in.send(Inbound::Voice {
                            key: session_id,
                            sequence,
                            opus: opus_data,
                        }) {
                            if log_due(&mut source_log) {
                                warn!("the voice mixer is not taking packets, dropping audio");
                            }
                            continue;
                        }
                        // As many talkers as the mixer holds sources: a relay
                        // rewriting session ids lights no more than that
                        if !last_voice_time.contains_key(&session_id)
                            && last_voice_time.len() >= MAX_MIX_SOURCES
                        {
                            continue;
                        }

                        // Edge-triggered speaking indicator: emit only on the
                        // first packet of a burst (the 300ms sweep and an end
                        // of transmission the lane took emit speaking:false
                        // and clear the entry)
                        if last_voice_time
                            .insert(session_id, std::time::Instant::now())
                            .is_none()
                        {
                            emit_server(
                                &app_handle,
                                &server,
                                "user-speaking",
                                serde_json::json!({"user_id": session_id, "speaking": true}),
                            );
                            if in_voice() {
                                app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                                    user_id: session_id,
                                    speaking: true,
                                });
                            }
                        }
                    }
                    // Position beacon from a member who syncs their position
                    0x06 => {
                        let header_size = voipc_protocol::voice::ENCRYPTED_VOICE_HEADER_SIZE;
                        if n != voipc_protocol::voice::POSITION_PACKET_SIZE {
                            continue;
                        }
                        // Before the decrypt, not after: while our own layout
                        // is authoritative we are going to throw this away,
                        // and a member beaconing at us costs an AES-GCM open
                        // per packet if we find that out too late.
                        {
                            let sp = match spatial.lock() {
                                Ok(s) => s,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            if !sp.sync || sp.sdk_active {
                                continue;
                            }
                        }
                        let session_id = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
                        let sequence = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]);

                        let key_id = u16::from_be_bytes([buf[9], buf[10]]);
                        let stream_id =
                            u32::from_be_bytes([buf[11], buf[12], buf[13], buf[14]]);

                        let opened = open_media(
                            &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                            channel_id.load(Ordering::Relaxed),
                            VoicePacketType::Position as u8,
                            session_id,
                            stream_id,
                            key_id,
                            (sequence, 0),
                            &buf[header_size..n],
                        );
                        let plaintext = match opened {
                            Some(Ok(decrypted)) => decrypted,
                            Some(Err(e)) => {
                                if log_due(&mut decrypt_log) {
                                    warn!("position decryption failed from session {session_id}: {e}");
                                }
                                continue;
                            }
                            None => continue,
                        };
                        let Ok(payload) = PositionPayload::from_bytes(&plaintext) else {
                            continue;
                        };

                        // While we are not syncing, our own layout of the room
                        // is authoritative and peers' positions are ignored.
                        let accepted = {
                            let mut sp = match spatial.lock() {
                                Ok(s) => s,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            if sp.sync && !sp.sdk_active {
                                let src = sp
                                    .sources
                                    .entry(session_id)
                                    .or_insert_with(l4f_audio::spatial::Source::default);
                                src.pos = [payload.x, payload.y, payload.z];
                                true
                            } else {
                                false
                            }
                        };
                        if accepted {
                            emit_server(
                                &app_handle,
                                &server,
                                "user-position",
                                serde_json::json!({
                                    "user_id": session_id,
                                    "x": payload.x,
                                    "y": payload.y,
                                    "z": payload.z,
                                }),
                            );
                        }
                    }
                    // Voice: EndOfTransmission
                    0x02 => {
                        if n < voipc_protocol::voice::VOICE_HEADER_SIZE {
                            continue;
                        }
                        let session_id =
                            u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
                        // Where the talker's next phrase starts (0 from a 1.14
                        // desktop sender: not said)
                        let next_sequence =
                            u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]);
                        // To the mixer, in order with the voice. The lane
                        // resets the jitter buffer after draining the buffered
                        // tail (an immediate reset would clip the end of the
                        // last word); the decoder stays alive for continuity
                        // across bursts. A repeated or stale copy is not news:
                        // the lane ignores it, and so does the speaking
                        // indicator, which only one the lane took turns off
                        // (`eot_taken`, below)
                        if !mix_in.send(Inbound::Eot {
                            key: session_id,
                            next: next_sequence,
                        }) && log_due(&mut source_log)
                        {
                            warn!("the voice mixer is not taking packets, dropping an end of transmission");
                        }
                    }
                    // Screen share audio (encrypted only)
                    0x15 => {
                        if n < SCREEN_AUDIO_HEADER_SIZE {
                            continue;
                        }
                        let packet = match ScreenShareAudioPacket::from_bytes(buf) {
                            Ok(p) => p,
                            Err(_) => continue,
                        };

                        // Decrypt encrypted screen audio, of the share we watch and no other
                        if !packet.encrypted || !watched.takes(packet.session_id) {
                            continue;
                        }
                        let opened = open_media(
                            &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                            channel_id.load(Ordering::Relaxed),
                            0x15,
                            packet.session_id,
                            packet.stream_id,
                            packet.key_id,
                            (packet.sequence, 0),
                            &packet.opus_data,
                        );
                        let opus_data = match opened {
                            Some(Ok(decrypted)) => {
                                key_health.opened(packet.session_id);
                                decrypted
                            }
                            Some(Err(e)) => {
                                key_health.failed(packet.session_id, "share sound: the key does not fit");
                                if log_due(&mut decrypt_log) {
                                    warn!("Screen audio decryption failed: {}", e);
                                }
                                continue;
                            }
                            None => {
                                key_health.failed(packet.session_id, "share sound: no key");
                                if log_due(&mut key_log) {
                                    warn!("Received encrypted screen audio but no media key");
                                }
                                continue;
                            }
                        };

                        // Feed the mixer like a voice stream (flagged key) —
                        // screen audio gains jitter/reorder protection and is
                        // mixed correctly with simultaneous voice.
                        if !mix_in.send(Inbound::Screen {
                            key: packet.session_id | SCREEN_AUDIO_FLAG,
                            sequence: packet.sequence,
                            opus: opus_data,
                            // The sharer's share-clock stamp: where a viewer holds the picture
                            // to the sound (row 5.6; an unauthenticated hint)
                            sent_ms: packet.timestamp,
                        }) {
                            if log_due(&mut source_log) {
                                warn!("the voice mixer is not taking packets, dropping screen audio");
                            }
                            continue;
                        }
                        screen_audio_recv_count.fetch_add(1, Ordering::Relaxed);
                    }
                    // The pong to our keepalive ping (latency_task), or to a probe of the
                    // camera's on the TCP fallback, which times our queue and is no latency
                    0x04 => {
                        if let Ok(pong) = VoicePacket::from_bytes(buf) {
                            if probes.as_ref().is_some_and(|p| {
                                p.answered(pong.sequence, std::time::Instant::now())
                            }) {
                                continue;
                            }
                            let rtt = (screenshare::epoch_ms() as u32).wrapping_sub(pong.sequence);
                            // A wrapped or stale sequence would read as minutes
                            if rtt < 60_000 {
                                emit_server(
                                    &app_handle,
                                    &server,
                                    "latency-update",
                                    serde_json::json!({"ms": rtt, "tcp": tunnel}),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            // An end of transmission the talker's lane took (handed to the
            // mixer above, decided there in order with the voice)
            Some(session_id) = eot_taken.recv() => {
                last_voice_time.remove(&session_id);
                emit_server(
                    &app_handle,
                    &server,
                    "user-speaking",
                    serde_json::json!({"user_id": session_id, "speaking": false}),
                );
                if in_voice() {
                    app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                        user_id: session_id,
                        speaking: false,
                    });
                }
            }
            // Periodically check for users who stopped sending voice (VAD mode timeout)
            _ = speaking_timeout.tick() => {
                key_health.sweep();
                let now = std::time::Instant::now();
                let expired: Vec<u32> = last_voice_time.iter()
                    .filter(|(_, t)| now.duration_since(**t).as_millis() > SPEAKING_TIMEOUT_MS)
                    .map(|(id, _)| *id)
                    .collect();
                for user_id in expired {
                    last_voice_time.remove(&user_id);
                    emit_server(
                        &app_handle,
                        &server,
                        "user-speaking",
                        serde_json::json!({"user_id": user_id, "speaking": false}),
                    );
                    if in_voice() {
                        app_handle
                            .state::<AppState>()
                            .sdk_event(SdkEvent::Talk { user_id, speaking: false });
                    }
                }
            }
        }
    }
}

/// Viewer loss reports to the sharer cover this window.
pub(super) const LOSS_REPORT_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);
/// How often a viewer that waits for a keyframe asks again (the browser's
/// `KEYFRAME_REQUEST_INTERVAL_MS`).
const KEYFRAME_REASK: std::time::Duration = std::time::Duration::from_secs(1);

/// Server → client video: the packets of every frame in arrival order
/// (`VideoIn`: QUIC's per-frame streams or the tunnel's messages), fed to the
/// assembler as they arrive, which gives frames back in frame id order (a frame
/// that overtook a missing one waits for it, up to the reorder wait; the task
/// wakes at the assembler's deadline when no fragment comes first).
/// Decrypts, reassembles, hands complete frames to the decode task, requests a
/// keyframe on loss and keeps asking while there is nothing clean to show, and
/// reports the loss to the sharer every 2 s so it can lower its bitrate/fps.
///
/// A camera's fragments (0x16/0x17) go to its tile in `cameras`, opened the same way, on the
/// same clock; one no tile watches is dropped unopened.
///
/// `edge`: the watched share's records when they come from a media edge, put through
/// the same assembler. Each whole frame of the watched share stamps
/// `last_good_frame_ms`, the edge task's watchdog: every fragment of it decrypted, so
/// an edge that forwards garbage or partial frames never stamps it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn video_stream_receiver_task(
    mut input: VideoIn,
    mut edge: edge_view::EdgeIn<Vec<Vec<u8>>>,
    last_good_frame_ms: Arc<AtomicU64>,
    video_decode_tx: mpsc::Sender<ToDecode>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    screen_video_frames_received: Arc<AtomicU32>,
    screen_video_frames_dropped: Arc<AtomicU32>,
    screen_video_bytes_received: Arc<AtomicU64>,
    tcp_tx: ControlTx,
    watched: WatchedIds,
    watches_ended: Arc<AtomicU32>,
    needs_keyframe: Arc<AtomicBool>,
    cameras: Arc<super::camera_view::CameraView>,
    key_health: Arc<super::key_health::KeyHealth>,
) {
    let watching_user_id: &AtomicU32 = &watched.watching;
    let mut video_assembler = Assembly::default();
    let (mut key_log, mut decrypt_log) = (None, None);
    let mut watch = Watched {
        last_good_frame_ms: &last_good_frame_ms,
        video_decode_tx: &video_decode_tx,
        frames_received: &screen_video_frames_received,
        frames_dropped: &screen_video_frames_dropped,
        tcp_tx: &tcp_tx,
        watching_user_id,
        watches_ended: &watches_ended,
        ended_seen: 0,
        key_health: &key_health,
        last_keyframe_request: std::time::Instant::now() - std::time::Duration::from_secs(10),
        gap: false,
        to_webview: false,
        window_started: std::time::Instant::now(),
        window_dropped: 0,
        window_received: 0,
        budget: FrameBudget::new(std::time::Instant::now()),
        budget_log: None,
        first_fragment: None,
    };
    // The assembler's clock
    let started = tokio::time::Instant::now();
    let now_ms = || started.elapsed().as_millis() as u64;
    // Nothing clean to show: no keyframe yet, or the decoder (or a WebView that decodes the
    // share, which says so in its pulls; the decode task's flag is not its) waits for one
    let waiting = |assembler: &Assembly| {
        let wants = if crate::view_queue::active() {
            crate::view_queue::wants_key()
        } else {
            needs_keyframe.load(Ordering::Acquire)
        };
        wants || !assembler.has_keyframe()
    };

    loop {
        let next = edge_view::merged(input.next(), &mut edge);
        // Wakes at the assembler's deadline, and to ask for a keyframe again while one is
        // awaited: a still share sends nothing to ask on, and the server rate-limits
        // keyframe relays, so the one a join or a loss triggered may never have come
        let reorder = video_assembler
            .deadline()
            .into_iter()
            .chain(cameras.deadline())
            .min()
            .map(|at| started + std::time::Duration::from_millis(at));
        let reask = (watching_user_id.load(Ordering::Relaxed) != 0 && waiting(&video_assembler))
            .then(|| tokio::time::Instant::from_std(watch.wake_at(std::time::Instant::now())));
        let records = match reorder.into_iter().chain(reask).min() {
            None => next.await,
            Some(at) => match tokio::time::timeout_at(at, next).await {
                Ok(records) => records,
                Err(_) => {
                    if watch.ended() {
                        video_assembler = Assembly::default();
                    }
                    // A missing frame waited out its time: what came after it goes on
                    let sender = video_assembler.sender();
                    for frame in video_assembler.poll(now_ms()) {
                        watch.frame(frame, sender);
                    }
                    cameras.poll(now_ms());
                    if waiting(&video_assembler) {
                        watch.request_keyframe();
                    }
                    continue;
                }
            },
        };
        let Some(records) = records else { break };
        if watch.ended() {
            video_assembler = Assembly::default();
        }
        for packet_bytes in records {
            let n = packet_bytes.len();
            if n < VIDEO_HEADER_SIZE {
                continue;
            }
            let packet_type = packet_bytes[0];
            let camera = matches!(packet_type, 0x16 | 0x17);
            if !camera && packet_type != 0x13 && packet_type != 0x14 {
                continue;
            }
            let mut packet = match VideoPacket::from_bytes(&packet_bytes) {
                Ok(p) => p,
                Err(_) => continue,
            };
            // A camera no tile shows costs no decryption
            if camera && !cameras.watches(packet.session_id) {
                continue;
            }
            // Nor a share that is neither watched nor asked for: its frames broke up the
            // watched one's, or showed in its place
            if !camera && !watched.takes(packet.session_id) {
                continue;
            }

            if !camera {
                screen_video_bytes_received.fetch_add(n as u64, Ordering::Relaxed);
            }

            // Decrypt (plaintext video is never relayed)
            let opened = open_media(
                &mut media_key.lock().unwrap_or_else(PoisonError::into_inner),
                channel_id.load(Ordering::Relaxed),
                packet_type,
                packet.session_id,
                packet.stream_id,
                packet.key_id,
                (packet.frame_id, packet.fragment_index as u32),
                &packet.payload,
            );
            match opened {
                Some(Ok(decrypted)) => {
                    key_health.opened(packet.session_id);
                    packet.payload = decrypted;
                }
                Some(Err(e)) => {
                    key_health.failed(packet.session_id, "video: the key does not fit");
                    if log_due(&mut decrypt_log) {
                        warn!("Video decryption failed: {}", e);
                    }
                    continue;
                }
                None => {
                    key_health.failed(packet.session_id, "video: no key");
                    if log_due(&mut key_log) {
                        warn!("Received encrypted video but no media key");
                    }
                    continue;
                }
            }

            if camera {
                cameras.packet(&packet, n, now_ms());
                continue;
            }
            if watch
                .first_fragment
                .is_none_or(|(id, _)| id != packet.frame_id)
            {
                watch.first_fragment = Some((packet.frame_id, std::time::Instant::now()));
            }
            for frame in video_assembler.add(&packet, now_ms()) {
                watch.frame(frame, Some(packet.session_id));
            }

            // Keep asking while there is nothing clean to show (and on the timer above)
            if waiting(&video_assembler) {
                watch.request_keyframe();
            }
        }
        watch.report_loss();
    }
}

/// A whole frame on its way to the decode task.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ToDecode {
    /// Whose share it is of. The frame says so itself: a watch's first keyframe can come before
    /// the relay's confirmation, which is when `watching_user_id` changes.
    pub(super) sharer: u32,
    data: Vec<u8>,
    pub(super) key: bool,
    /// Something was lost before it.
    pub(super) gap: bool,
    /// How many of our watches had ended when it came (`ShareHandles::watches_ended`).
    watch: u32,
}

impl ToDecode {
    /// Whether the watch it came in is over: nobody sees it any more, and a queue of large frames
    /// kept a processor core busy for seconds after the viewer closed the share.
    fn is_over(&self, watches_ended: &AtomicU32) -> bool {
        self.watch != watches_ended.load(Ordering::SeqCst)
    }
}

/// What the video receiver keeps between frames, and the handles it reports through.
struct Watched<'a> {
    last_good_frame_ms: &'a AtomicU64,
    video_decode_tx: &'a mpsc::Sender<ToDecode>,
    frames_received: &'a AtomicU32,
    frames_dropped: &'a AtomicU32,
    tcp_tx: &'a ControlTx,
    watching_user_id: &'a AtomicU32,
    /// Our watches that ended (`ShareHandles::watches_ended`), and how many of them were seen
    watches_ended: &'a AtomicU32,
    ended_seen: u32,
    /// The sharer's frames do not open here (`key_health.rs`): no keyframe is asked meanwhile
    key_health: &'a super::key_health::KeyHealth,
    last_keyframe_request: std::time::Instant,
    /// A frame went missing since the last one handed to the decode task
    gap: bool,
    /// The last frame went to the WebView (`view_queue`): the decode task never saw it
    to_webview: bool,
    window_started: std::time::Instant,
    window_dropped: u32,
    window_received: u32,
    budget: FrameBudget,
    budget_log: Option<std::time::Instant>,
    /// The frame being put together and when its first fragment came (`share view:`)
    first_fragment: Option<(u32, std::time::Instant)>,
}

impl Watched<'_> {
    /// Whether a watch ended since the last look: what comes now is of the next one, which
    /// starts on a keyframe. A late frame of the one that ended opened a decoder again, and the
    /// frames between two watches of one share counted as lost and were reported to its sharer.
    fn ended(&mut self) -> bool {
        let ended = self.watches_ended.load(Ordering::SeqCst);
        if std::mem::replace(&mut self.ended_seen, ended) == ended {
            return false;
        }
        self.gap = false;
        self.window_dropped = 0;
        self.window_received = 0;
        self.first_fragment = None;
        true
    }

    /// At most once a second, which is also all the server relays: a request
    /// that went unanswered (rate-limited, or its keyframe lost) is made again.
    fn request_keyframe(&mut self) {
        let sharer_id = self.watching_user_id.load(Ordering::Relaxed);
        if sharer_id == 0 || std::time::Instant::now() < self.next_request_at() {
            return;
        }
        // Their frames do not open here: a keyframe would not either, and asking one a
        // second made the sharer's stream worse for everyone who can see it
        if self.key_health.is_told(sharer_id) {
            return;
        }
        let msg = ClientMessage::RequestKeyframe {
            sharer_user_id: sharer_id,
        };
        if self.tcp_tx.send(&msg).is_ok() {
            info!("requested a keyframe from sharer {}", sharer_id);
        }
        self.last_keyframe_request = std::time::Instant::now();
    }

    /// When a keyframe may be asked for again (`request_keyframe`).
    fn next_request_at(&self) -> std::time::Instant {
        self.last_keyframe_request + KEYFRAME_REASK
    }

    /// When the loop wakes to ask again. Nothing is asked of a share that does not open here
    /// (`request_keyframe`), so the time to ask stays in the past: it is looked at once a second
    /// instead, or the loop went round without a pause for as long as the key was missing.
    fn wake_at(&self, now: std::time::Instant) -> std::time::Instant {
        let sharer_id = self.watching_user_id.load(Ordering::Relaxed);
        if self.key_health.is_told(sharer_id) {
            self.next_request_at().max(now + KEYFRAME_REASK)
        } else {
            self.next_request_at()
        }
    }

    /// Something was lost before the next frame handed on, which carries the gap.
    fn lost(&mut self) {
        self.gap = true;
        self.frames_dropped.fetch_add(1, Ordering::Relaxed);
        self.window_dropped += 1;
    }

    /// One whole frame of `sender`, in frame id order, to the WebView or the decode task.
    fn frame(&mut self, frame: AssembledFrame, sender: Option<u32>) {
        // A frame was lost: this one carries the gap, and the decode task
        // suppresses rendering from here. A keyframe needs nothing before it: the
        // loss counts, but it asks for no other key (share-rules.ts gapHoldsForKey)
        if frame.gap_before {
            self.lost();
            if !frame.is_keyframe {
                self.request_keyframe();
            }
        }
        if sender == Some(self.watching_user_id.load(Ordering::Relaxed)) {
            self.last_good_frame_ms
                .store(edge_view::now_ms(), Ordering::Relaxed);
        }
        self.frames_received.fetch_add(1, Ordering::Relaxed);
        self.window_received += 1;
        if let Some((_, at)) = self.first_fragment.take() {
            crate::view_timing::assembled(at.elapsed());
        }
        // Past what any share sends: lost like on the wire (S-045)
        if !self.budget.take(std::time::Instant::now()) {
            self.lost();
            if log_due(&mut self.budget_log) {
                warn!("screen share sends more frames than any share does — dropping some");
            }
            self.request_keyframe();
            return;
        }
        let is_keyframe = frame.is_keyframe;
        // To the WebView when it decodes this share, else to the decode task
        let pushed = crate::view_queue::push(crate::view_queue::Whole {
            data: frame.data,
            key: is_keyframe,
            gap: self.gap,
            captured_ms: frame.timestamp,
            // The share's own frames are all drawn
            hide: false,
        });
        self.handed(pushed, is_keyframe, sender.unwrap_or_default());
    }

    /// Where `view_queue::push` put a whole frame: the WebView took it, dropped it as too large,
    /// or handed it back for the decode task.
    fn handed(&mut self, pushed: crate::view_queue::Pushed, is_keyframe: bool, sharer: u32) {
        match pushed {
            crate::view_queue::Pushed::Queued => {
                self.gap = false;
                self.to_webview = true;
            }
            crate::view_queue::Pushed::TooLarge => {
                self.gap = true;
                self.frames_dropped.fetch_add(1, Ordering::Relaxed);
                if log_due(&mut self.budget_log) {
                    warn!("a share frame names a larger picture than any viewer shows — dropped");
                }
            }
            // Send to decode task — drop if full to avoid stalling voice.
            // Lost here is lost like on the wire.
            crate::view_queue::Pushed::Native(frame_data) => {
                // Back from the WebView (it gave the share up, `view_fallback`, or the watch is
                // in a codec it does not decode): the decoder never saw the frames before this
                // one, and may still hold an earlier watch of this sharer's, so a delta here
                // breaks its chain as after a loss (none counted) until a keyframe, as a camera
                // tile's `back_to_native`; a keyframe starts the chain itself
                if std::mem::take(&mut self.to_webview) && !is_keyframe {
                    self.gap = true;
                    self.request_keyframe();
                }
                let frame = ToDecode {
                    sharer,
                    data: frame_data,
                    key: is_keyframe,
                    gap: self.gap,
                    watch: self.ended_seen,
                };
                match self.video_decode_tx.try_send(frame) {
                    Ok(()) => self.gap = false,
                    Err(_) => {
                        self.lost();
                        warn!("video decode channel full — dropping assembled frame");
                        self.request_keyframe();
                    }
                }
            }
        }
    }

    /// Loss report: tell the sharer what this window lost so it can adapt.
    fn report_loss(&mut self) {
        if self.window_started.elapsed() < LOSS_REPORT_WINDOW {
            return;
        }
        let sharer_id = self.watching_user_id.load(Ordering::Relaxed);
        if self.window_dropped > 0 && sharer_id != 0 {
            let msg = ClientMessage::VideoLossReport {
                sharer_user_id: sharer_id,
                frames_dropped: self.window_dropped,
                frames_received: self.window_received,
            };
            let _ = self.tcp_tx.send(&msg);
            info!(
                dropped = self.window_dropped,
                received = self.window_received,
                "reported frame loss to the sharer"
            );
        }
        self.window_started = std::time::Instant::now();
        self.window_dropped = 0;
        self.window_received = 0;
    }
}

/// Video decode + render task: runs on a blocking thread to avoid stalling
/// the media receivers. Decodes ALL frames to maintain codec state, but only
/// JPEG-encodes and emits the most recent frame (frame skipping).
///
/// **Render suppression:** When loss breaks the decoder's reference chain, all
/// subsequent delta frames decode to gray/corrupted pixels. Instead of displaying
/// these, we suppress rendering until a keyframe decodes and resets the decoder
/// state. Judged frame by frame in arrival order (`chain_intact`), so a keyframe
/// queued before a loss does not vouch for the frames after it. While suppressed,
/// `needs_keyframe` is set and the stream receiver keeps asking for a keyframe.
/// The viewer sees the last good frame (frozen) instead of gray corruption.
pub(super) fn video_decode_render_task(
    mut decode_rx: mpsc::Receiver<ToDecode>,
    app_handle: tauri::AppHandle,
    watching_codec: Arc<AtomicU8>,
    screen_video_resolution: Arc<AtomicU32>,
    needs_keyframe: Arc<AtomicBool>,
    watches_ended: Arc<AtomicU32>,
    server: Arc<str>,
) {
    let mut view = Decode::default();
    let mut buffers = match screenshare::FrameDecodeBuffers::new() {
        Ok(b) => b,
        Err(e) => {
            error!("Failed to init frame decode buffers: {e}");
            return;
        }
    };
    let mut reported_missing_decoder: Option<voipc_protocol::types::VideoCodec> = None;
    let mut unshown = Unshown::default();

    // The first frame of another sharer's share, taken from the queue with the last batch
    let mut other: Option<ToDecode> = None;
    while let Some(first) = other.take().or_else(|| decode_rx.blocking_recv()) {
        if first.is_over(&watches_ended) {
            continue;
        }
        unshown.came(screenshare::epoch_ms());
        let want_codec =
            voipc_protocol::types::VideoCodec::from_u8(watching_codec.load(Ordering::Relaxed));
        let sharer = first.sharer;
        if let Err(e) = view.open(sharer, want_codec) {
            warn!("{want_codec:?} decoder creation failed: {e} — skipping frame");
            needs_keyframe.store(true, Ordering::Release);
            // Tell the user once per codec instead of logging per frame
            if reported_missing_decoder != Some(want_codec) {
                reported_missing_decoder = Some(want_codec);
                emit_server(
                    &app_handle,
                    &server,
                    "screenshare-error",
                    serde_json::json!({
                        "reason": format!(
                            "This device cannot decode the {want_codec:?} video this share uses"
                        )
                    }),
                );
            }
            continue;
        }
        reported_missing_decoder = None;

        // ALWAYS decode — maintains codec reference state even when render is suppressed.
        // Skipping decode would cause even more corruption when rendering resumes.
        // Everything queued is decoded in order, but only the latest result is
        // kept for rendering.
        let mut latest_decoded = Vec::new();
        let mut next = Some(first);
        let mut batch = 0;
        while let Some(frame) = next {
            batch += 1;
            let started = std::time::Instant::now();
            let decoded = view.decode(&frame.data);
            #[cfg(target_os = "android")]
            let copy = Some(view.take_copy_time());
            #[cfg(not(target_os = "android"))]
            let copy = None;
            crate::view_timing::decoded(started.elapsed(), copy);
            if let Err(e) = &decoded {
                warn!("{want_codec:?} decode error: {}", e);
            }
            view.judge(frame.gap, frame.key, decoded.is_ok());
            unshown.took(frame.gap);
            if let Ok(d) = decoded {
                latest_decoded = d;
            }
            // Show a picture every few frames even when the stream outruns
            // the decoder: draining "everything queued" never ends then, and
            // the viewer stays on "Waiting for video stream" for good
            next = if batch < MAX_DECODE_BATCH {
                decode_rx.try_recv().ok()
            } else {
                None
            };
            // Another share's frame needs its own decoder (`Decode::open`), and one of a watch
            // that ended meanwhile is looked at up there
            if next
                .as_ref()
                .is_some_and(|n| n.sharer != sharer || n.is_over(&watches_ended))
            {
                other = next.take();
            }
        }
        needs_keyframe.store(view.suppressed(), Ordering::Release);

        // JPEG-encode and emit only if not suppressed
        if !view.suppressed() {
            for df in &mut latest_decoded {
                let packed = (df.width << 16) | df.height;
                screen_video_resolution.store(packed, Ordering::Relaxed);
                let (came_ms, gap) = unshown.shown(screenshare::epoch_ms());
                screenshare::render_frame(df, &app_handle, &mut buffers, came_ms, gap);
            }
        }
    }
    info!("video decode+render task ended");
}

/// What the page is told with the next picture shown, for the share's stats
/// (`share-view-stats.ts`): the frames decoded while the picture waited for a keyframe never
/// reach it. When the first frame since the last picture shown reached the decode task (the page
/// counts a freeze from it), and whether frames went missing since: then the picture stood from
/// its own draw, since the relay sends nothing while it drops a viewer's frames and the keyframe
/// that ends the drop is shown at once (W5 review R2).
#[derive(Default)]
pub(super) struct Unshown {
    /// Wall-clock ms the first frame since the last picture shown came; None while none did.
    since: Option<u64>,
    /// A frame since then carried a gap (`gap_before`).
    gap: bool,
}

impl Unshown {
    /// A frame reached the decode task at `now_ms`.
    pub(super) fn came(&mut self, now_ms: u64) {
        self.since.get_or_insert(now_ms);
    }

    /// A frame was decoded; `gap_before`: frames went missing before it.
    pub(super) fn took(&mut self, gap_before: bool) {
        self.gap |= gap_before;
    }

    /// A picture is shown at `now_ms`: when the first frame since the last one came, and whether
    /// frames went missing since; nothing is unshown after it.
    pub(super) fn shown(&mut self, now_ms: u64) -> (u64, bool) {
        (
            self.since.take().unwrap_or(now_ms),
            std::mem::take(&mut self.gap),
        )
    }
}
