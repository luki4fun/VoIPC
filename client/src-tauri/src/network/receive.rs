//! Media in: voice and screen-audio datagrams to the mixer, video fragments to frames, and the
//! decode and render of the share we watch.

use super::*;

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
                            Some(Ok(decrypted)) => decrypted,
                            Some(Err(e)) => {
                                if log_due(&mut decrypt_log) {
                                    warn!(
                                        "Voice decryption failed from session {}: {}",
                                        session_id, e
                                    );
                                }
                                continue;
                            }
                            None => {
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

                        // Decrypt encrypted screen audio
                        if !packet.encrypted {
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
                            Some(Ok(decrypted)) => decrypted,
                            Some(Err(e)) => {
                                if log_due(&mut decrypt_log) {
                                    warn!("Screen audio decryption failed: {}", e);
                                }
                                continue;
                            }
                            None => {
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
                        }) {
                            if log_due(&mut source_log) {
                                warn!("the voice mixer is not taking packets, dropping screen audio");
                            }
                            continue;
                        }
                        screen_audio_recv_count.fetch_add(1, Ordering::Relaxed);
                    }
                    // The pong to our keepalive ping (latency_task)
                    0x04 => {
                        if let Ok(pong) = VoicePacket::from_bytes(buf) {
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

/// Server → client video: the packets of every frame in arrival order
/// (`VideoIn`: QUIC's per-frame streams or the tunnel's messages), fed to the
/// assembler as they arrive.
/// Decrypts, reassembles, hands complete frames to the decode task, requests a
/// keyframe on loss and keeps asking while there is nothing clean to show, and
/// reports the loss to the sharer every 2 s so it can lower its bitrate/fps.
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
    video_decode_tx: mpsc::Sender<(Vec<u8>, bool, bool)>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    screen_video_frames_received: Arc<AtomicU32>,
    screen_video_frames_dropped: Arc<AtomicU32>,
    screen_video_bytes_received: Arc<AtomicU64>,
    tcp_tx: ControlTx,
    watching_user_id: Arc<AtomicU32>,
    needs_keyframe: Arc<AtomicBool>,
) {
    let mut video_assembler = FrameAssembler::new();
    let mut current_video_session: Option<u32> = None;
    let (mut key_log, mut decrypt_log, mut budget_log) = (None, None, None);
    let mut last_keyframe_request = std::time::Instant::now() - std::time::Duration::from_secs(10);
    // A frame went missing since the last one handed to the decode task
    let mut gap = false;
    let mut window_started = std::time::Instant::now();
    let mut window_dropped: u32 = 0;
    let mut window_received: u32 = 0;
    let mut budget = FrameBudget::new(std::time::Instant::now());
    // The frame being put together and when its first fragment came (`share view:`)
    let mut first_fragment: Option<(u32, std::time::Instant)> = None;
    // At most once a second, which is also all the server relays: a request
    // that went unanswered (rate-limited, or its keyframe lost) is made again.
    let request_keyframe = |last: &mut std::time::Instant| {
        let sharer_id = watching_user_id.load(Ordering::Relaxed);
        if sharer_id == 0 || last.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        let msg = ClientMessage::RequestKeyframe {
            sharer_user_id: sharer_id,
        };
        if tcp_tx.send(&msg).is_ok() {
            info!("requested a keyframe from sharer {}", sharer_id);
        }
        *last = std::time::Instant::now();
    };

    while let Some(records) = edge_view::merged(input.next(), &mut edge).await {
        for packet_bytes in records {
            let n = packet_bytes.len();
            if n < VIDEO_HEADER_SIZE {
                continue;
            }
            let packet_type = packet_bytes[0];
            if packet_type != 0x13 && packet_type != 0x14 {
                continue;
            }
            let mut packet = match VideoPacket::from_bytes(&packet_bytes) {
                Ok(p) => p,
                Err(_) => continue,
            };

            screen_video_bytes_received.fetch_add(n as u64, Ordering::Relaxed);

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
                Some(Ok(decrypted)) => packet.payload = decrypted,
                Some(Err(e)) => {
                    if log_due(&mut decrypt_log) {
                        warn!("Video decryption failed: {}", e);
                    }
                    continue;
                }
                None => {
                    if log_due(&mut key_log) {
                        warn!("Received encrypted video but no media key");
                    }
                    continue;
                }
            }

            // Detect sharer change — reset assembler (the old
            // sharer's audio source just goes idle and is pruned)
            if current_video_session != Some(packet.session_id) {
                video_assembler.reset();
                current_video_session = Some(packet.session_id);
            }

            if first_fragment.is_none_or(|(id, _)| id != packet.frame_id) {
                first_fragment = Some((packet.frame_id, std::time::Instant::now()));
            }
            let result = video_assembler.add_fragment(&packet);

            // A frame was lost: the next one handed on carries the gap, and
            // the decode task suppresses rendering from there
            if result.frame_dropped {
                screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                window_dropped += 1;
                gap = true;
                request_keyframe(&mut last_keyframe_request);
            }

            if let Some((frame_data, is_keyframe)) = result.frame {
                if packet.session_id == watching_user_id.load(Ordering::Relaxed) {
                    last_good_frame_ms.store(edge_view::now_ms(), Ordering::Relaxed);
                }
                screen_video_frames_received.fetch_add(1, Ordering::Relaxed);
                window_received += 1;
                if let Some((_, at)) = first_fragment.take() {
                    crate::view_timing::assembled(at.elapsed());
                }
                // Past what any share sends: lost like on the wire (S-045)
                if !budget.take(std::time::Instant::now()) {
                    gap = true;
                    screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                    window_dropped += 1;
                    if log_due(&mut budget_log) {
                        warn!("screen share sends more frames than any share does — dropping some");
                    }
                    request_keyframe(&mut last_keyframe_request);
                    continue;
                }
                // To the WebView when it decodes this share, else to the decode task
                match crate::view_queue::push(frame_data, is_keyframe, gap) {
                    crate::view_queue::Pushed::Queued => gap = false,
                    crate::view_queue::Pushed::TooLarge => {
                        gap = true;
                        screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                        if log_due(&mut budget_log) {
                            warn!("a share keyframe is larger than any viewer shows — dropped");
                        }
                    }
                    // Send to decode task — drop if full to avoid stalling voice.
                    // Lost here is lost like on the wire.
                    crate::view_queue::Pushed::Native(frame_data) => {
                        match video_decode_tx.try_send((frame_data, is_keyframe, gap)) {
                            Ok(()) => gap = false,
                            Err(_) => {
                                gap = true;
                                screen_video_frames_dropped.fetch_add(1, Ordering::Relaxed);
                                window_dropped += 1;
                                warn!("video decode channel full — dropping assembled frame");
                                request_keyframe(&mut last_keyframe_request);
                            }
                        }
                    }
                }
            }

            // Keep asking while there is nothing clean to show: the server
            // rate-limits keyframe relays, so the one a join or a loss
            // triggered may never have come.
            // (A WebView that decodes the share says so in its pulls; the decode task's flag
            // is not its.)
            let wants = if crate::view_queue::active() {
                crate::view_queue::wants_key()
            } else {
                needs_keyframe.load(Ordering::Acquire)
            };
            if wants || !video_assembler.has_keyframe() {
                request_keyframe(&mut last_keyframe_request);
            }
        }

        // Loss report: tell the sharer what this window lost so it can adapt
        if window_started.elapsed() >= LOSS_REPORT_WINDOW {
            let sharer_id = watching_user_id.load(Ordering::Relaxed);
            if window_dropped > 0 && sharer_id != 0 {
                let msg = ClientMessage::VideoLossReport {
                    sharer_user_id: sharer_id,
                    frames_dropped: window_dropped,
                    frames_received: window_received,
                };
                let _ = tcp_tx.send(&msg);
                info!(
                    dropped = window_dropped,
                    received = window_received,
                    "reported frame loss to the sharer"
                );
            }
            window_started = std::time::Instant::now();
            window_dropped = 0;
            window_received = 0;
        }
    }
}

/// The most frames decoded between two renders (about 130 ms at 60 fps).
pub(super) const MAX_DECODE_BATCH: usize = 8;

/// The most frames a viewer hands its decoder in a second, on average and in
/// one burst: past any share's 60 fps. A sharer that sends more (tiny frames,
/// thousands a second) makes the viewer drop the rest and ask for a
/// keyframe, never decode without end (S-045).
pub(super) const MAX_VIEW_FPS: f64 = 90.0;

/// A token bucket of `MAX_VIEW_FPS` over the frames handed to the decoder.
pub(super) struct FrameBudget {
    tokens: f64,
    at: std::time::Instant,
}

impl FrameBudget {
    pub(super) fn new(now: std::time::Instant) -> Self {
        FrameBudget {
            tokens: MAX_VIEW_FPS,
            at: now,
        }
    }

    /// Whether one more frame may be decoded at `now`.
    pub(super) fn take(&mut self, now: std::time::Instant) -> bool {
        let since = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + since * MAX_VIEW_FPS).min(MAX_VIEW_FPS);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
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
    mut decode_rx: mpsc::Receiver<(Vec<u8>, bool, bool)>,
    app_handle: tauri::AppHandle,
    watching_user_id: Arc<AtomicU32>,
    watching_codec: Arc<AtomicU8>,
    screen_video_resolution: Arc<AtomicU32>,
    needs_keyframe: Arc<AtomicBool>,
    server: Arc<str>,
) {
    let mut decoder: Option<l4f_video::decoder::Decoder> = None;
    let mut buffers = match screenshare::FrameDecodeBuffers::new() {
        Ok(b) => b,
        Err(e) => {
            error!("Failed to init frame decode buffers: {e}");
            return;
        }
    };
    let mut suppress_render = false;
    // The share the current decoder belongs to (sharer, codec); a change in
    // either invalidates its reference frames.
    let mut decoder_for: Option<(u32, voipc_protocol::types::VideoCodec)> = None;
    let mut reported_missing_decoder: Option<voipc_protocol::types::VideoCodec> = None;

    while let Some(first) = decode_rx.blocking_recv() {
        // A different codec cannot be read by this decoder at all, and a
        // different sharer's deltas would decode against the previous share's
        // reference frames. Either way: start over and wait for a keyframe.
        let want_codec =
            voipc_protocol::types::VideoCodec::from_u8(watching_codec.load(Ordering::Relaxed));
        let want_sharer = watching_user_id.load(Ordering::Relaxed);
        if decoder_for.is_some_and(|had| had != (want_sharer, want_codec)) {
            info!("screen share changed (sharer {want_sharer}, {want_codec:?}) — rebuilding the decoder");
            decoder = None;
            suppress_render = true;
        }

        let dec = match decoder.as_mut() {
            Some(d) => d,
            None => {
                match l4f_video::decoder::Decoder::new(crate::screenshare::codec_of(want_codec)) {
                    Ok(d) => {
                        decoder_for = Some((want_sharer, want_codec));
                        reported_missing_decoder = None;
                        decoder.insert(d)
                    }
                    Err(e) => {
                        warn!("{want_codec:?} decoder creation failed: {e} — skipping frame");
                        suppress_render = true;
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
                }
            }
        };

        // ALWAYS decode — maintains codec reference state even when render is suppressed.
        // Skipping decode would cause even more corruption when rendering resumes.
        // Everything queued is decoded in order, but only the latest result is
        // kept for rendering.
        let mut latest_decoded = Vec::new();
        let mut next = Some(first);
        let mut batch = 0;
        while let Some((frame_data, is_keyframe, gap_before)) = next {
            batch += 1;
            let started = std::time::Instant::now();
            let decoded = dec.decode(&frame_data);
            #[cfg(target_os = "android")]
            let copy = Some(dec.take_copy_time());
            #[cfg(not(target_os = "android"))]
            let copy = None;
            crate::view_timing::decoded(started.elapsed(), copy);
            if let Err(e) = &decoded {
                warn!("{want_codec:?} decode error: {}", e);
            }
            let intact = chain_intact(!suppress_render, gap_before, is_keyframe, decoded.is_ok());
            if intact && suppress_render {
                info!("render resumed after keyframe");
            }
            suppress_render = !intact;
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
        }
        needs_keyframe.store(suppress_render, Ordering::Release);

        // JPEG-encode and emit only if not suppressed
        if !suppress_render {
            for df in &mut latest_decoded {
                let packed = (df.width << 16) | df.height;
                screen_video_resolution.store(packed, Ordering::Relaxed);
                screenshare::render_frame(df, &app_handle, &mut buffers);
            }
        }
    }
    info!("video decode+render task ended");
}

/// Whether the decoder's reference chain is intact after one more frame: a
/// keyframe that decoded mends it; a gap in front of a frame, or a frame that
/// failed to decode, breaks it.
pub(super) fn chain_intact(
    intact: bool,
    gap_before: bool,
    is_keyframe: bool,
    decoded: bool,
) -> bool {
    decoded && (is_keyframe || (intact && !gap_before))
}
