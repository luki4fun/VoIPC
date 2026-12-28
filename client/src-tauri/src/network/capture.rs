//! The microphone: opening it (for the call, or for a press), encoding its frames to Opus and
//! sending them, the end of a transmission, and why it would not open; and the page's commands
//! for transmitting, muting, deafening, the voice mode and the input level.

use super::*;
use crate::app_state::{voice, voice_mut, AppState};
use crate::network;
use std::sync::atomic::Ordering;
use tauri::State;
use voipc_protocol::messages::ClientMessage;

#[cfg(test)]
mod tests;

/// What a failed microphone start says (D1-05): the system's words, except
/// where the system refuses access, which says where to allow it. Windows
/// words E_ACCESSDENIED in the user's language, so its code is what counts.
pub(crate) fn mic_error_text(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let denied = raw.contains("0x80070005")
        || lower.contains("access is denied")
        || lower.contains("permission denied");
    if !denied {
        raw.to_string()
    } else if cfg!(windows) {
        "Windows is blocking the microphone: Settings → Privacy & security → Microphone, \
         and let desktop apps use it"
            .into()
    } else if cfg!(target_os = "android") {
        "Android is blocking the microphone: allow VoIPC to use it in its app permissions".into()
    } else {
        format!("The system is blocking the microphone: {raw}")
    }
}

/// Whether a capture said `media-key-missing` and no frame has had a key since. Process-wide,
/// as the warning is (one toast): a push-to-talk press that said it can end before the key
/// comes, and the next press with a key takes it back. The keys' arrival says it too: the
/// handover's on the old path, `gk_net::install_voice` under the group key; a second one is a
/// no-op.
pub(super) static KEY_WAIT_SAID: AtomicBool = AtomicBool::new(false);

/// Whether this frame has news for the UI about the room's key: without one, that frames have
/// waited 2 s for it (`media-key-missing`, once a wait); with one, that the wait is over
/// (`media-key-installed`), once a capture said it, this one or an earlier one (`said`).
pub(super) fn key_news(
    have_key: bool,
    since: &mut Option<std::time::Instant>,
    emitted: &mut bool,
    said: &AtomicBool,
    now: std::time::Instant,
) -> bool {
    if have_key {
        *since = None;
        *emitted = false;
        return said.load(Ordering::Relaxed) && said.swap(false, Ordering::Relaxed);
    }
    let since = *since.get_or_insert(now);
    if *emitted || now.duration_since(since) <= std::time::Duration::from_secs(2) {
        return false;
    }
    *emitted = true;
    said.store(true, Ordering::Relaxed);
    true
}

/// What the capture chain reads from the app per frame, each at the point the
/// loop always read it (the user may change them live).
pub(super) struct MicSettings<'a> {
    noise_suppression: &'a AtomicBool,
    vad_threshold_db: &'a AtomicI32,
    sender_lane: &'a AtomicU32,
    current_audio_level: &'a AtomicI32,
    input_gain: &'a AtomicU32,
}

impl l4f_audio::voice_send::MicControls for MicSettings<'_> {
    fn noise_suppression(&self) -> bool {
        self.noise_suppression.load(Ordering::Relaxed)
    }

    fn vad_threshold_db(&self) -> f32 {
        self.vad_threshold_db.load(Ordering::Relaxed) as f32
    }

    fn sender_lane(&self) -> u32 {
        self.sender_lane.load(Ordering::Relaxed)
    }

    /// The input gain is the chain's, behind the echo canceller and ramped
    /// (1.15 T2.6); the capture callback runs at unity
    fn input_gain(&self) -> f32 {
        f32::from_bits(self.input_gain.load(Ordering::Relaxed))
    }

    /// The meter, for the UI (×100 for fixed-point precision)
    fn level(&mut self, db: f32) {
        self.current_audio_level
            .store((db * 100.0) as i32, Ordering::Relaxed);
    }
}

/// The meter with nothing to hear (dB x 100)
const SILENCE: i32 = -9600;

/// An open microphone that brought no whole frame for this long brings nothing
const STARVED: std::time::Duration = std::time::Duration::from_millis(500);

/// No whole frame since `last_frame`: after a moment the meter reads silence. A microphone can go
/// away without an error (Linux, the only one unplugged while "System default" is chosen), and its
/// last loud value kept our own speaking light on.
fn quiet_when_starved(level: &AtomicI32, last_frame: std::time::Instant, now: std::time::Instant) {
    if now.duration_since(last_frame) >= STARVED {
        level.store(SILENCE, Ordering::Relaxed);
    }
}

/// Copies of every end of transmission, and the gap between them. One copy
/// is a single point of loss (B3-F4): a lost end costs every listener 60 ms
/// of concealment and a re-buffer. Spaced, because a loss burst or a shared
/// UDP datagram would take back-to-back copies together.
pub(super) const EOT_COPIES: u32 = 3;

pub(super) const EOT_REPEAT_GAP: std::time::Duration = std::time::Duration::from_millis(20);

/// The end of a phrase as every receiver reads it: an EndOfTransmission that
/// carries the sequence the next phrase starts at (`voice_sequence` now), so
/// a receiver can tell a late copy from a current one (1.14 receivers read
/// no sequence; a copy only sets the flag the first one set).
///
/// Returns the first copy for the caller to send its own way, behind the
/// last voice frame. The other copies follow `EOT_REPEAT_GAP` apart from a
/// runtime task, each skipped once the counter moved: a new phrase started
/// and its voice must not be followed by an old end. Nothing in it comes
/// from the audio: the sequence is the counter every voice header carries,
/// and the size is the fixed 9-byte header.
pub(crate) fn end_of_transmission(
    session_id: u32,
    voice_sequence: &Arc<AtomicU32>,
    voice_tx: &mpsc::Sender<Vec<u8>>,
) -> Vec<u8> {
    let next = voice_sequence.load(Ordering::Relaxed);
    let packet = VoicePacket::end_of_transmission(session_id, next).to_bytes();
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let (sequence, tx, copy) = (voice_sequence.clone(), voice_tx.clone(), packet.clone());
        runtime.spawn(async move {
            for _ in 1..EOT_COPIES {
                tokio::time::sleep(EOT_REPEAT_GAP).await;
                if sequence.load(Ordering::Relaxed) != next || tx.send(copy.clone()).await.is_err()
                {
                    break;
                }
            }
        });
    }
    packet
}

/// The push-to-talk key, as every capture task reads it (one microphone at a
/// time, on the voice connection). The user's key and a game's hold both
/// count: commands.rs sets it once either holds and clears it once neither
/// does.
pub(crate) static PTT_KEYS: l4f_audio::voice_send::KeyLog = l4f_audio::voice_send::KeyLog::new();

/// Bumped when the user picks another microphone: a running capture task
/// moves to it (desktop; the call goes on, only the stream is rebuilt).
pub(crate) static INPUT_DEVICE_CHANGES: AtomicU32 = AtomicU32::new(0);

/// Push-to-talk keeps the microphone open between presses and sends by
/// capture time (desktop, which has the device's capture timestamps).
/// Android keeps 1.14's rule: the capture runs only while the key is down.
pub(crate) const WARM_PTT: bool = cfg!(not(target_os = "android"));

/// What opened a capture task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MicOpener {
    /// A press: the user's key, a game's hold, voice activation's hold.
    Press,
    /// Push-to-talk's microphone for the call (commands.rs
    /// `settle_ptt_mic`): the seat, unmute, undeafen, the mode, the mic
    /// test's end. No key went down for it.
    Call,
}

/// Whether a capture task's push-to-talk gate starts pressed, so that it
/// sends from the stream's first sample: only when a press opened it and the
/// key is still down. A microphone opened for the call may find the key
/// "down" for a press nothing will release (one whose own start failed: the
/// UI showed no "Talking" for it, so it sends no release), and would then go
/// on air with no key down (w3-warm review F1); there a key already down
/// needs a new press.
pub(super) fn gate_starts_held(opener: MicOpener, key_down: bool) -> bool {
    opener == MicOpener::Press && key_down
}

/// A capture stream as the task holds it: the device, its ring and, on
/// desktop, when each of its samples was captured.
pub(super) type MicStream = (
    l4f_audio::capture::CaptureStream,
    ringbuf::HeapCons<f32>,
    Option<l4f_audio::voice_send::StampReader>,
);

pub(super) fn open_mic(
    device_name: Option<&str>,
    error: &Arc<AtomicBool>,
    gain: &Arc<AtomicU32>,
) -> anyhow::Result<MicStream> {
    #[cfg(not(target_os = "android"))]
    {
        let (stream, ring, stamps) =
            l4f_audio::capture::start_capture_timed(device_name, error.clone(), gain.clone())?;
        Ok((stream, ring, Some(stamps)))
    }
    #[cfg(target_os = "android")]
    {
        let (stream, ring) =
            l4f_audio::capture::start_capture(device_name, error.clone(), gain.clone())?;
        Ok((stream, ring, None))
    }
}

/// A dead capture stream is rebuilt at once the first time, and then no more
/// than once a second (op F4: a stream Android disconnected right after it
/// started, which every call-mode change does, waited out the rest of that
/// second before).
pub(super) fn rebuild_due(last: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    last.is_none_or(|t| now.duration_since(t) >= std::time::Duration::from_secs(1))
}

/// Capture+encode task: reads from mic, encodes to Opus, encrypts with
/// AES-256-GCM if a media key is available, then sends as datagrams.
/// Runs on a blocking thread since it polls the ring buffer. `opened` hears
/// whether the microphone opened: a start that failed is the caller's error,
/// so nothing claims "Talking" over a closed microphone (D1-05).
///
/// Push-to-talk on desktop: the task lives for the call (commands.rs opens
/// it when voice is joined and closes it on mute, deafen and leave), and its
/// [`l4f_audio::voice_send::PttGate`] lets out only what was captured
/// while the key was down; after a release it sends the audio captured
/// before it, then the end of the transmission, by itself.
#[allow(clippy::too_many_arguments)]
pub fn spawn_capture_encode_task(
    device_name: Option<String>,
    session_id: u32,
    transmitting: Arc<AtomicBool>,
    voice_tx: mpsc::Sender<Vec<u8>>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    voice_mode: Arc<AtomicU8>,
    vad_threshold_db: Arc<AtomicI32>,
    current_audio_level: Arc<AtomicI32>,
    noise_suppression: Arc<AtomicBool>,
    is_muted: Arc<AtomicBool>,
    voice_sequence: Arc<AtomicU32>,
    sender_lane: Arc<AtomicU32>,
    input_gain: Arc<AtomicU32>,
    app_handle: tauri::AppHandle,
    server: Arc<str>,
    opener: MicOpener,
    opened: tokio::sync::oneshot::Sender<Result<(), String>>,
) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        let mut device_name = device_name;
        // Whether voice was going out on the previous frame (talk edges)
        let mut was_on_air = false;
        let capture_error = Arc::new(AtomicBool::new(false));
        // The microphone this task opened (a change moves it, below)
        let mut device_change = INPUT_DEVICE_CHANGES.load(Ordering::Relaxed);
        // Whether the key is down as the stream opens: what it captures is
        // then all after the press. Only a press's own start trusts that
        // (`gate_starts_held`)
        // The key log's ticket: a newer capture task ends this one at its next
        // frame (it outlived its stop), so the two never split the key's edges
        let (held, key_ticket) = PTT_KEYS.begin_reader();
        let mut gate = l4f_audio::voice_send::PttGate::new(gate_starts_held(opener, held));
        let mut edges = Vec::new();
        // The capture callback runs at unity: the input gain is the chain's,
        // behind the echo canceller (1.15 T2.6)
        let unity_gain = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let started = open_mic(device_name.as_deref(), &capture_error, &unity_gain)
            .map_err(|e| {
                error!("Failed to start audio capture: {}", e);
                mic_error_text(&e.to_string())
            })
            .and_then(|capture| {
                let encoder = l4f_audio::encoder::Encoder::new().map_err(|e| {
                    error!("Failed to create Opus encoder: {}", e);
                    format!("could not start the voice encoder: {e}")
                })?;
                Ok((capture, encoder))
            });
        let ((capture_stream, mut consumer, mut stamps), encoder) = match started {
            Ok(started) => {
                let _ = opened.send(Ok(()));
                started
            }
            // Not retried here: push-to-talk asks again at the next press, the
            // page every 5 s in the other modes (VoiceKeys.svelte), unless
            // the system refused. Said as an error with nothing on its way.
            Err(why) => {
                transmitting.store(false, Ordering::Relaxed);
                let _ = app_handle.emit(
                    "audio-device-error",
                    serde_json::json!({ "device": "mic", "error": why, "retrying": false }),
                );
                let _ = opened.send(Err(why));
                return;
            }
        };

        // The burst-protection step this connection's policy picks (1.15.0): read
        // by the encoder each frame
        let encoder = match app_handle
            .state::<AppState>()
            .connections
            .blocking_read()
            .get(&*server)
        {
            Some(c) => encoder.following(c.voice_quality.protection.clone()),
            None => encoder,
        };
        // Whole 20 ms frames out of the capture ring (960 samples)
        let mut frame = l4f_audio::voice_send::FrameAssembler::new(encoder.frame_size());
        let mut pre_roll = l4f_audio::voice_send::PreRoll::new(encoder.frame_size());
        // The echo canceller's reference: what the mixer plays from now on
        #[cfg(not(target_os = "android"))]
        let echo_reference = {
            let reference = app_handle.state::<AppState>().echo_reference.clone();
            reference.clear();
            reference
        };
        let mut stream_dead = false;
        // Held to keep it open; let go of as soon as it is dead: cpal's thread
        // goes round and round on a sound server that went away, and a device
        // held by a dead stream can refuse the next one
        let mut capture_stream = Some(capture_stream);
        // The last rebuild attempt: none yet, so the first is at once
        let mut last_rebuild: Option<std::time::Instant> = None;
        // The next frame's first sample, counted from the stream's start
        let mut frame_index: u64 = 0;
        // When the microphone last brought a whole frame
        let mut last_frame = std::time::Instant::now();
        // Whether the UI was told the microphone is gone
        let mut capture_error_said = false;
        // "Waiting for media key" UI warning, emitted once per gap
        let mut key_missing_since: Option<std::time::Instant> = None;
        let mut key_missing_emitted = false;

        // The per-frame chain (l4f-audio, shared with the voice bench): the
        // echo canceller (desktop), RNNoise, the voice detector, our own
        // lane, the limiter and the encoder. The send gate stays here.
        let chain = l4f_audio::voice_send::CaptureChain::new(
            encoder,
            vad_threshold_db.load(Ordering::Relaxed) as f32,
        );
        #[cfg(not(target_os = "android"))]
        let chain = chain.with_echo(echo_reference);
        let mut chain = chain;
        // What the chain reads from the app per frame
        let mut controls = MicSettings {
            noise_suppression: &noise_suppression,
            vad_threshold_db: &vad_threshold_db,
            sender_lane: &sender_lane,
            current_audio_level: &current_audio_level,
            input_gain: &input_gain,
        };

        info!("capture+encode task started");

        'capture: while transmitting.load(Ordering::Relaxed) {
            // The user picked another microphone: the call stays, the stream
            // moves to it (op F10; it used to wait for the next rejoin)
            let changes = INPUT_DEVICE_CHANGES.load(Ordering::Relaxed);
            if changes != device_change {
                device_change = changes;
                // The page forgot the last trouble with this pick (`pickInput`)
                capture_error_said = false;
                let chosen = app_handle.state::<AppState>().config().input_device.clone();
                if chosen != device_name {
                    info!("microphone changed — moving the capture to it");
                    device_name = chosen;
                    if !stream_dead {
                        capture_error.store(true, Ordering::Relaxed);
                    }
                    last_rebuild = None;
                }
            }
            // Rebuild the capture stream if the device died (unplug etc.)
            // Said only when the reopen fails, as for playback: Android
            // disconnects the stream on every route change, the call's own
            // mode switch included, and a reopen a moment later is no news.
            if capture_error.swap(false, Ordering::Relaxed) && !stream_dead {
                stream_dead = true;
                capture_stream = None;
                // Nobody hears us: the last loud value kept our own speaking light on
                current_audio_level.store(SILENCE, Ordering::Relaxed);
                warn!("capture device error — attempting recovery");
                // The reopen keeps to the chosen device, so this can last until
                // it is plugged back in (dive 6 F8): the phrase ends now, for
                // the room and for a mod, as a release ends it
                if std::mem::take(&mut was_on_air) {
                    let eot = end_of_transmission(session_id, &voice_sequence, &voice_tx);
                    let _ = voice_tx.blocking_send(eot);
                    app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                        user_id: session_id,
                        speaking: false,
                    });
                }
            }
            if stream_dead {
                let now = std::time::Instant::now();
                if rebuild_due(last_rebuild, now) {
                    last_rebuild = Some(now);
                    match open_mic(device_name.as_deref(), &capture_error, &unity_gain) {
                        Ok((stream, cons, times)) => {
                            capture_stream = Some(stream);
                            consumer = cons;
                            stamps = times;
                            stream_dead = false;
                            frame.clear();
                            // Its samples count from 0; a key held across the
                            // rebuild opens at its first one
                            frame_index = 0;
                            gate.restart();
                            // The reference kept coming while the microphone
                            // was gone: up to half a second the canceller
                            // would read after its echo (FA-2 F4)
                            chain.restart_echo();
                            info!("capture stream restored");
                            if std::mem::take(&mut capture_error_said) {
                                let _ = app_handle.emit(
                                    "audio-device-restored",
                                    serde_json::json!({ "device": "mic" }),
                                );
                            }
                        }
                        Err(e) => {
                            warn!("capture restart failed (retrying): {}", e);
                            if !std::mem::replace(&mut capture_error_said, true) {
                                let _ = app_handle.emit(
                                    "audio-device-error",
                                    serde_json::json!({
                                        "device": "mic",
                                        "error": mic_error_text(&e.to_string()),
                                        "retrying": true,
                                    }),
                                );
                            }
                        }
                    }
                }
                if stream_dead {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    continue;
                }
            }

            // Read into the remaining portion of the frame
            if !frame.fill(&mut consumer) {
                quiet_when_starved(&current_audio_level, last_frame, std::time::Instant::now());
                // Not enough samples yet — wait ~5ms for more audio data
                std::thread::sleep(l4f_audio::voice_send::CAPTURE_POLL);
                continue;
            }
            last_frame = std::time::Instant::now();
            let pcm_buf = frame.frame_mut();
            let frame_start = frame_index;
            frame_index += pcm_buf.len() as u64;

            // The key's edges, read after the frame's samples: an edge not
            // here yet came in after all of them were captured
            edges.clear();
            if !PTT_KEYS.take_for(key_ticket, &mut edges) {
                // A newer capture task started while this one was still alive
                // (stuck opening the device or sending past its stop's 2 s
                // wait): that one has the key now, and this one sends nothing
                // more (1.15.0 warm push-to-talk review F2)
                warn!("an older capture task outlived its stop — ending it");
                break;
            }
            for &e in &edges {
                gate.edge(e);
            }
            let mode =
                match crate::app_state::VoiceMode::from_u8(voice_mode.load(Ordering::Relaxed)) {
                    crate::app_state::VoiceMode::Ptt => SendMode::PushToTalk,
                    crate::app_state::VoiceMode::Vad => SendMode::VoiceActivation,
                    crate::app_state::VoiceMode::AlwaysOn => SendMode::AlwaysOn,
                };

            // The echo out, noise suppression, the voice detector and the
            // meter, then our own lane (on every frame, on air or not).
            // Push-to-talk on desktop gates it by capture time on the way
            let timed = stamps.is_some();
            let mic = match stamps.as_mut() {
                Some(stamps) if mode == SendMode::PushToTalk => {
                    chain.process_gated(pcm_buf, &mut controls, &mut gate, stamps, frame_start)
                }
                other => {
                    // Kept current for a switch to push-to-talk: the stamps
                    // drained, the gate holding no press from another mode
                    if let Some(stamps) = other {
                        stamps.update();
                    }
                    gate = l4f_audio::voice_send::PttGate::new(false);
                    let mut mic = chain.process(pcm_buf, &mut controls);
                    // Without capture times (Android) this task runs only
                    // while the key is down: its existence is the gate
                    mic.pressed = !timed;
                    mic
                }
            };
            let fx = mic.fx;

            // Voice actually on the wire, which is what a mod means by
            // "speaking": `transmitting` is always true in VAD and always-on
            // mode, so only this gate knows. Published on the edges.
            let muted = is_muted.load(Ordering::Relaxed);
            let on_air = l4f_audio::voice_send::on_air(mode, &mic, muted);
            // The voice gate's pre-roll (voice-activated mode only; a muted
            // frame, any other mode or a squelch effect forgets it): the
            // frames from just before the gate opened go out first, in order
            // (1.15 T2.3)
            let kept = pre_roll.step(mode, muted, on_air, fx, pcm_buf).len();
            if on_air != was_on_air {
                was_on_air = on_air;
                if !on_air {
                    // Say the phrase ended, exactly as releasing push-to-talk
                    // does. A voice-activated sender otherwise just stops, and
                    // a pause is then indistinguishable from a network stall:
                    // every receiver conceals its way into the silence before
                    // its jitter buffer re-arms, and a radio's squelch waits
                    // out the full idle timeout instead of closing on the end.
                    let eot = end_of_transmission(session_id, &voice_sequence, &voice_tx);
                    let _ = voice_tx.blocking_send(eot);
                }
                // Not gated on voice like the receive side: a capture only
                // ever starts on the voice connection, and its closing edge
                // has to reach the mod even when voice has just moved on.
                app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                    user_id: session_id,
                    speaking: on_air,
                });
            }

            if !on_air {
                // Close the transmission so the next one opens its squelch
                // again (nothing is encoded, nothing is sent)
                chain.hold(fx);
                frame.clear();
                continue;
            }

            // The pre-roll's frames first (none but at a voice gate's
            // opening), then this one
            for k in 0..=kept {
                let pcm: &mut [f32] = if k < kept {
                    &mut pre_roll.burst(kept)[k]
                } else {
                    &mut *pcm_buf
                };
                // We have a full frame — encode and send.
                // The sequence counter lives on the connection so it never
                // restarts within a session: a restart would reuse AES-GCM
                // nonces under the channel key and desync receivers' jitter
                // buffers when the EndOfTransmission packet is lost.
                // The input gain is not clamped any more (it would square the
                // peaks before RNNoise, H3-09): the limit is here, last
                chain.limit(pcm);
                let sequence = voice_sequence.fetch_add(1, Ordering::Relaxed);
                match chain.encode(pcm) {
                    Ok(opus_data) => {
                        let packet = {
                            let key_guard =
                                media_key.lock().unwrap_or_else(PoisonError::into_inner);
                            let stream_id = key_guard.stream_id();
                            let news = key_news(
                                key_guard.current().is_some(),
                                &mut key_missing_since,
                                &mut key_missing_emitted,
                                &KEY_WAIT_SAID,
                                std::time::Instant::now(),
                            );
                            if let Some(key) = key_guard.current() {
                                let ch_id = channel_id.load(Ordering::Relaxed);
                                if news {
                                    emit_server(
                                        &app_handle,
                                        &server,
                                        "media-key-installed",
                                        serde_json::json!({"channel_id": ch_id, "key_id": key.key_id}),
                                    );
                                }
                                let aad = voipc_crypto::build_aad(ch_id, 0x05, session_id);
                                match voipc_crypto::media_encrypt(
                                    key, stream_id, sequence, 0, &aad, &opus_data,
                                ) {
                                    Ok(encrypted) => VoicePacket::encrypted_voice(
                                        session_id, sequence, key.key_id, stream_id, encrypted,
                                    ),
                                    Err(e) => {
                                        warn!("Voice encryption failed (seq {}): {}", sequence, e);
                                        // Do NOT fall back to plaintext — skip this
                                        // frame (the sequence was already consumed,
                                        // receivers treat the gap as loss).
                                        continue;
                                    }
                                }
                            } else {
                                // Never fall back to plaintext. We are waiting for
                                // the channel's media key (channel switch, or the
                                // member holding it is still establishing our
                                // Signal session); warn the UI once if it drags on.
                                if news {
                                    warn!("no media key for 2s — voice frames are being dropped");
                                    emit_server(&app_handle, &server, "media-key-missing", ());
                                }
                                continue;
                            }
                        };

                        if voice_tx.blocking_send(packet.to_bytes()).is_err() {
                            break 'capture;
                        }
                    }
                    Err(e) => {
                        warn!("Opus encode error: {}", e);
                    }
                }
            }
            frame.clear();
        }

        // PTT released (or the stream died) mid-word: a mod must not be left
        // drawing a talking icon forever.
        if was_on_air {
            app_handle.state::<AppState>().sdk_event(SdkEvent::Talk {
                user_id: session_id,
                speaking: false,
            });
        }
        drop(capture_stream);
        info!("capture+encode task stopped");
    })
}

/// The user pressed push-to-talk (or switched to voice activation, which holds
/// it down for them). Callable from the Tauri command and the global shortcut.
pub(crate) async fn do_start_transmit(
    state: &AppState,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    state.ptt_user.store(true, Ordering::Relaxed);
    // Stamped before anything opens: a microphone opened for this press, or
    // already open between presses, sends from here on (network.rs PttGate)
    network::PTT_KEYS.set(true);
    let started = start_capture(state, app_handle, network::MicOpener::Press).await;
    if started.is_err() {
        forget_failed_press(&state.ptt_user, &state.ptt_sdk, &network::PTT_KEYS);
    }
    started
}

/// A press whose microphone did not open holds nothing (w3-warm review F1).
/// The UI shows no "Talking" for it and so never sends its release
/// (voice.ts), and a key left down would be one nothing lets go of. A game's
/// hold is the game's to release (its own release, its deadline, its
/// disconnect).
pub(super) fn forget_failed_press(
    ptt_user: &std::sync::atomic::AtomicBool,
    ptt_sdk: &std::sync::atomic::AtomicBool,
    keys: &l4f_audio::voice_send::KeyLog,
) {
    ptt_user.store(false, Ordering::Relaxed);
    if !ptt_sdk.load(Ordering::Relaxed) {
        keys.set(false);
    }
}

/// The user let go. The microphone only actually closes if a game is not also
/// holding it — and a game's release never closes it while the user is holding
/// it either. Two holders, one microphone, and neither can cut the other off.
pub(crate) async fn do_stop_transmit(state: &AppState) -> Result<(), String> {
    state.ptt_user.store(false, Ordering::Relaxed);
    if state.ptt_sdk.load(Ordering::Relaxed) {
        return Ok(());
    }
    network::PTT_KEYS.set(false);
    release_capture(state).await
}

/// What push-to-talk does with the microphone in a voice channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MicPlan {
    /// Open between presses (desktop, 1.15).
    Open,
    /// Closed now: muted, deafened, or lent to the mic test.
    Close,
    /// Left as it is: another mode's, a press still held on a deafened
    /// call (it closes at the release), or a host that opens per press.
    Leave,
}

/// The push-to-talk microphone's rule (owner decision 1 for 1.15: "muted"
/// means "microphone off", and the OS indicator says so). In push-to-talk on
/// desktop the microphone stays open between presses, unless muted, deafened
/// or lent to the mic test. Mute closes it even under a held key; deafen and
/// the mic test wait for the release.
pub(super) fn ptt_mic_plan(
    warm: bool,
    mode: crate::app_state::VoiceMode,
    muted: bool,
    deafened: bool,
    mic_test: bool,
    held: bool,
) -> MicPlan {
    if !warm || mode != crate::app_state::VoiceMode::Ptt {
        MicPlan::Leave
    } else if muted {
        MicPlan::Close
    } else if deafened || mic_test {
        if held {
            MicPlan::Leave
        } else {
            MicPlan::Close
        }
    } else {
        MicPlan::Open
    }
}

pub(crate) fn mic_plan(state: &AppState) -> MicPlan {
    ptt_mic_plan(
        network::WARM_PTT,
        crate::app_state::VoiceMode::from_u8(state.voice_mode.load(Ordering::Relaxed)),
        state.is_muted.load(Ordering::Relaxed),
        state.is_deafened.load(Ordering::Relaxed),
        state.mic_test.on(),
        network::PTT_KEYS.held(),
    )
}

/// Whether push-to-talk keeps the microphone open between presses now.
fn keep_mic_open(state: &AppState) -> bool {
    mic_plan(state) == MicPlan::Open
}

/// The key came up (the user's, or the last game's hold). A microphone kept
/// open for the call stays open: its capture task sends what was captured
/// before the release, then the end of the transmission, by itself. Any
/// other closes now, as it always did.
async fn release_capture(state: &AppState) -> Result<(), String> {
    if keep_mic_open(state) {
        return Ok(());
    }
    stop_capture(state).await
}

/// Push-to-talk on desktop keeps the microphone open in a voice channel, and
/// closed while muted, deafened or lent to the mic test. This brings it there
/// after any of those changed: the seat confirmed, mute, deafen, the mode,
/// the mic test. A deafen while the key is down closes it at the release.
pub(crate) async fn settle_ptt_mic(state: &AppState, app_handle: tauri::AppHandle) {
    match mic_plan(state) {
        // Refused, and rightly, outside a voice channel. Opened for the
        // call, not for a press: it sends from the next press it sees
        MicPlan::Open => {
            let _ = start_capture(state, app_handle, network::MicOpener::Call).await;
        }
        MicPlan::Close => {
            let _ = stop_capture(state).await;
        }
        MicPlan::Leave => {}
    }
}

/// The player moved on from the channel a game drove: its hold on their push-to-talk ends here
/// and not only once its socket's task comes to it (`SdkEvent::Detached`). The player's own key
/// stays as it is.
pub(crate) fn end_sdk_hold(app_handle: &tauri::AppHandle) {
    if !take_sdk_hold(&app_handle.state::<AppState>()) {
        return;
    }
    let _ = app_handle.emit("sdk-transmit", serde_json::json!({ "held": false }));
    let app = app_handle.clone();
    tokio::spawn(async move {
        let state = app.state::<AppState>();
        // Neither key went down meanwhile
        if !state.ptt_user.load(Ordering::Relaxed) && !state.ptt_sdk.load(Ordering::Relaxed) {
            let _ = release_capture(&state).await;
        }
    });
}

/// Takes a game's hold back, and the key with it unless the player holds it too. Whether there
/// was one.
pub(super) fn take_sdk_hold(state: &AppState) -> bool {
    let held = state.ptt_sdk.swap(false, Ordering::Relaxed);
    if held && !state.ptt_user.load(Ordering::Relaxed) {
        network::PTT_KEYS.set(false);
    }
    held
}

/// A game pressing (or releasing) push-to-talk for the user, because they
/// pressed their in-game radio key.
///
/// Off by default and refused unless the user has turned it on — see
/// `sdk_transmit_allowed`. Everything else about it is deliberately the same
/// path the key takes, so mute still wins, the indicator still lights, and
/// there is no second way to open a microphone in this codebase.
pub(crate) async fn sdk_set_transmit(
    state: &AppState,
    app_handle: tauri::AppHandle,
    on: bool,
) -> Result<(), String> {
    state.ptt_sdk.store(on, Ordering::Relaxed);
    // Deliberately *not* `ptt-global-pressed`/`-released`: those two are the
    // user's own key, and the UI stops its capture only while it believes it is
    // transmitting. A game's release firing them made the UI forget a key the
    // user was still holding, so their own release stopped nothing — a hot mic
    // out of a mod merely connecting. `sdk-transmit` is the game's indicator.
    let _ = app_handle.emit("sdk-transmit", serde_json::json!({ "held": on }));
    if on {
        network::PTT_KEYS.set(true);
        start_capture(state, app_handle, network::MicOpener::Press).await
    } else if state.ptt_user.load(Ordering::Relaxed) {
        Ok(()) // the user is still holding their own key
    } else {
        network::PTT_KEYS.set(false);
        release_capture(state).await
    }
}

async fn start_capture(
    state: &AppState,
    app_handle: tauri::AppHandle,
    opener: network::MicOpener,
) -> Result<(), String> {
    let _gate = state.mic_gate.lock().await;
    let mut conns = state.connections.write().await;
    let connection = voice_mut(state, &mut conns)?;

    if connection.transmitting.load(Ordering::Relaxed) {
        return Ok(()); // Already transmitting
    }

    if connection.current_channel_id.load(Ordering::Relaxed) == 0 {
        return Err("Join a voice channel first".into());
    }

    if connection.is_muted.load(Ordering::Relaxed) {
        return Ok(()); // Don't transmit while muted
    }

    let input_device = state.config().input_device.clone();

    connection.transmitting.store(true, Ordering::Relaxed);

    let (opened_tx, opened) = tokio::sync::oneshot::channel();
    let task = network::spawn_capture_encode_task(
        input_device,
        connection.session_id,
        connection.transmitting.clone(),
        connection.voice_tx.clone(),
        connection.current_media_key.clone(),
        connection.current_channel_id.clone(),
        connection.voice_mode.clone(),
        connection.vad_threshold_db.clone(),
        connection.current_audio_level.clone(),
        connection.noise_suppression.clone(),
        connection.is_muted.clone(),
        connection.voice_sequence.clone(),
        state.sender_lane.clone(),
        state.input_gain.clone(),
        app_handle,
        std::sync::Arc::from(connection.server_address.as_str()),
        opener,
        opened_tx,
    );
    connection.capture_task = Some(task);
    drop(conns);

    // A microphone that did not open is this press's error, so the page does
    // not show "Talking" over it (D1-05). A device slow to open is let be
    if let Ok(Ok(Err(why))) = tokio::time::timeout(std::time::Duration::from_secs(5), opened).await
    {
        return Err(why);
    }
    tracing::info!("microphone open — capture started");
    Ok(())
}

/// Stop the microphone wherever it is open. Never an error: whatever is not
/// transmitting is already stopped, and voice may have moved on since.
pub(crate) async fn stop_capture(state: &AppState) -> Result<(), String> {
    let _gate = state.mic_gate.lock().await;
    let (task, session_id, voice_tx, voice_sequence) = {
        let mut conns = state.connections.write().await;
        let Some(connection) = conns
            .values_mut()
            .find(|c| c.transmitting.load(Ordering::Relaxed))
        else {
            return Ok(()); // Not transmitting
        };
        // Signal the capture task to stop
        connection.transmitting.store(false, Ordering::Relaxed);
        (
            connection.capture_task.take(),
            connection.session_id,
            connection.voice_tx.clone(),
            connection.voice_sequence.clone(),
        )
    };

    // Wait for the capture task to finish, with `connections` free
    if let Some(task) = task {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
    }

    // Send EndOfTransmission so other clients know we stopped talking. After
    // the join, so it lands behind the last voice frame. It says where the
    // next phrase starts, and is repeated (network.rs `end_of_transmission`).
    let eot = crate::network::end_of_transmission(session_id, &voice_sequence, &voice_tx);
    let _ = voice_tx.send(eot).await;

    tracing::info!("microphone closed — capture stopped");
    Ok(())
}

/// Start transmitting voice (PTT pressed).
#[tauri::command]
pub async fn start_transmit(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    do_start_transmit(&state, app).await
}

/// Stop transmitting voice (PTT released).
#[tauri::command]
pub async fn stop_transmit(state: State<'_, AppState>) -> Result<(), String> {
    do_stop_transmit(&state).await
}

/// Toggle self-mute. One flag for every server, and each of them is told:
/// the user is muted, not their seat on one server.
#[tauri::command]
pub async fn toggle_mute(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<bool, String> {
    let new_muted = !state.is_muted.fetch_xor(true, Ordering::Relaxed);
    mute_changed(&state, app, new_muted).await;
    Ok(new_muted)
}

/// Set self-mute (it never toggles, so asking twice is the same as once).
/// Android mutes for a phone call through this: a toggle there could
/// unmute somebody whose own tap raced it (1.15 wave 4).
#[tauri::command]
pub async fn set_mute(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    muted: bool,
) -> Result<bool, String> {
    if set_flag(&state.is_muted, muted) {
        mute_changed(&state, app, muted).await;
    }
    Ok(muted)
}

/// Set a flag; whether it changed. One atomic step, so a toggle racing it
/// lands wholly before or wholly after it, never in between.
pub(super) fn set_flag(flag: &std::sync::atomic::AtomicBool, value: bool) -> bool {
    flag.swap(value, Ordering::Relaxed) != value
}

/// What follows a change of the mute flag: the microphone, the SDK, every
/// server, the config.
async fn mute_changed(state: &AppState, app: tauri::AppHandle, new_muted: bool) {
    // Push-to-talk: muted closes the microphone (the OS indicator goes off),
    // unmuted opens it again for the next press
    settle_ptt_mic(state, app).await;
    {
        let conns = state.connections.read().await;
        // A game showing a muted marker learns about it here; the server's
        // own broadcast never comes back to us
        if let Ok(v) = voice(state, &conns) {
            state.sdk_event(crate::app_state::SdkEvent::Muted {
                user_id: v.user_id,
                muted: new_muted,
            });
        }
        for connection in conns.values() {
            let _ = network::send_tcp_message(
                &connection.tcp_tx,
                &ClientMessage::SetMuted { muted: new_muted },
            )
            .await;
        }
    }
    // Persist
    {
        let mut config = state.config();
        config.muted = new_muted;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
}

/// Toggle self-deafen, on every server alike (see `toggle_mute`).
#[tauri::command]
pub async fn toggle_deafen(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<bool, String> {
    let new_deafened = !state.is_deafened.fetch_xor(true, Ordering::Relaxed);
    // Push-to-talk: deafened closes the microphone between presses
    settle_ptt_mic(&state, app).await;
    {
        let conns = state.connections.read().await;
        if let Ok(v) = voice(&state, &conns) {
            state.sdk_event(crate::app_state::SdkEvent::Deafened {
                user_id: v.user_id,
                deafened: new_deafened,
            });
        }
        for connection in conns.values() {
            let _ = network::send_tcp_message(
                &connection.tcp_tx,
                &ClientMessage::SetDeafened {
                    deafened: new_deafened,
                },
            )
            .await;
        }
    }
    // Persist
    {
        let mut config = state.config();
        config.deafened = new_deafened;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    Ok(new_deafened)
}

/// Set the capture-side mic gain (1.0 = unity). Applies live — the audio
/// callback reads it per buffer.
#[tauri::command]
pub fn set_input_gain(state: State<'_, AppState>, gain: f32) -> Result<(), String> {
    let clamped = gain.clamp(0.0, 4.0);
    state.input_gain.store(clamped.to_bits(), Ordering::Relaxed);
    let mut config = state.config();
    config.input_gain = clamped;
    if let Err(e) = crate::config::save_config(&config) {
        tracing::warn!("Failed to save config: {e}");
    }
    Ok(())
}

/// Set voice mode: "ptt", "vad", or "always_on".
#[tauri::command]
pub async fn set_voice_mode(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    mode: String,
) -> Result<(), String> {
    // Always persist (even when disconnected)
    {
        let mut config = state.config();
        config.voice_mode = mode.clone();
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    // Live: every connection reads the shared flag
    let vm = crate::app_state::VoiceMode::from_str(&mode);
    state.voice_mode.store(vm as u8, Ordering::Relaxed);
    // Into push-to-talk: a microphone already open stays open for the next
    // press, unless muted or deafened
    settle_ptt_mic(&state, app).await;
    Ok(())
}

/// Set the VAD threshold in dB (typically -60 to 0).
#[tauri::command]
pub async fn set_vad_threshold(
    state: State<'_, AppState>,
    threshold_db: f32,
) -> Result<(), String> {
    if !threshold_db.is_finite() {
        return Err("not a number".into());
    }
    let threshold_db = threshold_db.clamp(-100.0, 0.0);
    // Always persist
    {
        let mut config = state.config();
        config.vad_threshold_db = threshold_db;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    // Live: every connection reads the shared value
    state
        .vad_threshold_db
        .store(threshold_db as i32, Ordering::Relaxed);
    Ok(())
}

/// Get the current audio input level in dB.
#[tauri::command]
pub async fn get_audio_level(state: State<'_, AppState>) -> Result<f32, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let raw = connection.current_audio_level.load(Ordering::Relaxed);
    Ok(raw as f32 / 100.0)
}

/// Ask for the microphone. A no-op on desktop, where the OS does not gate it
/// per application; the browser needs it and needs the refusal to be visible.
#[tauri::command]
pub async fn request_microphone() -> Result<(), String> {
    Ok(())
}

#[tauri::command]
pub async fn toggle_noise_suppression(state: State<'_, AppState>) -> Result<bool, String> {
    // From the config, which holds it even when disconnected
    let new_val = !state.config().noise_suppression;

    // A voice-activation threshold still at one setting's default moves to
    // the other's: with noise suppression off the level bar decides alone,
    // and the -50 dBFS that suits it on lets a noisy room's own noise out
    // (W4R-3). The UI reads the threshold back after the switch
    let threshold_db = {
        let mut config = state.config();
        config.noise_suppression = new_val;
        config.vad_threshold_db =
            crate::config::vad_threshold_after_ns_switch(new_val, config.vad_threshold_db);
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
        config.vad_threshold_db
    };

    // Live: every connection reads the shared values
    state
        .vad_threshold_db
        .store(threshold_db as i32, Ordering::Relaxed);
    state.noise_suppression.store(new_val, Ordering::Relaxed);
    Ok(new_val)
}
