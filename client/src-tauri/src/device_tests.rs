//! The settings panel's device tests: the microphone test (its level, and hearing yourself) and
//! the output test tone, each on the real devices outside any call.

use crate::app_state::AppState;
#[cfg(not(target_os = "android"))]
use crate::network;
use crate::network::capture::settle_ptt_mic;
#[cfg(not(target_os = "android"))]
use crate::network::capture::{mic_error_text, mic_plan, stop_capture, MicPlan};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use tauri::State;

#[cfg(test)]
mod tests;

/// Whether one of the device tests runs, and which start of it: an odd number is a running one,
/// and each start and each end counts on. So a test that was stopped knows it, however soon the
/// next one starts.
#[derive(Clone, Default)]
pub struct TestRun(Arc<AtomicU32>);

impl TestRun {
    pub fn on(&self) -> bool {
        self.0.load(Ordering::Relaxed) % 2 == 1
    }

    /// The new run, or None while one is going.
    #[cfg(not(target_os = "android"))]
    fn start(&self) -> Option<Run> {
        let last = self.0.load(Ordering::Relaxed);
        let number = last.wrapping_add(1);
        let started = last.is_multiple_of(2) && self.step(last);
        started.then(|| Run {
            of: self.clone(),
            number,
        })
    }

    fn stop(&self) {
        let now = self.0.load(Ordering::Relaxed);
        if now % 2 == 1 {
            self.step(now);
        }
    }

    /// Counts on from `from`, unless somebody else did. Whether it was us.
    fn step(&self, from: u32) -> bool {
        self.0
            .compare_exchange(
                from,
                from.wrapping_add(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    }
}

/// One start of a device test, as its thread holds it.
#[cfg(not(target_os = "android"))]
struct Run {
    of: TestRun,
    number: u32,
}

#[cfg(not(target_os = "android"))]
impl Run {
    fn on(&self) -> bool {
        self.of.0.load(Ordering::Relaxed) == self.number
    }

    /// It ends by itself. A test started since is not touched.
    fn end(&self) {
        self.of.step(self.number);
    }
}

/// What the microphone test's chain reads: the call's own settings.
#[cfg(not(target_os = "android"))]
struct TestMic<'a> {
    noise_suppression: &'a std::sync::atomic::AtomicBool,
    vad_threshold_db: &'a std::sync::atomic::AtomicI32,
    sender_lane: &'a std::sync::atomic::AtomicU32,
    input_gain: &'a std::sync::atomic::AtomicU32,
    level: f32,
}

#[cfg(not(target_os = "android"))]
impl l4f_audio::voice_send::MicControls for TestMic<'_> {
    fn noise_suppression(&self) -> bool {
        self.noise_suppression.load(Ordering::Relaxed)
    }
    fn vad_threshold_db(&self) -> f32 {
        self.vad_threshold_db.load(Ordering::Relaxed) as f32
    }
    fn sender_lane(&self) -> u32 {
        self.sender_lane.load(Ordering::Relaxed)
    }
    fn input_gain(&self) -> f32 {
        f32::from_bits(self.input_gain.load(Ordering::Relaxed))
    }
    fn level(&mut self, db: f32) {
        self.level = db;
    }
}

/// Start the settings-panel mic test: captures from the current input device
/// and emits `mic-test-level` events ({"db": dBFS}, ~20 Hz) until stopped.
/// Refused while transmitting — the capture device is in use.
#[tauri::command]
pub async fn start_mic_test(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    monitor: Option<bool>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (state, app, monitor);
        return Err("Mic test not available on Android".into());
    }
    #[cfg(not(target_os = "android"))]
    {
        let open = state
            .connections
            .read()
            .await
            .values()
            .any(|c| c.transmitting.load(Ordering::Relaxed));
        if open {
            // A push-to-talk microphone open between presses lends the
            // device to the test (stop_mic_test opens it again); one that is
            // sending does not
            if mic_plan(&state) == MicPlan::Open && !network::PTT_KEYS.held() {
                stop_capture(&state).await?;
            } else {
                // Muting does not free it: only push-to-talk closes a muted microphone
                return Err(
                    "Your microphone is in use by the call. Leave the voice channel to test it."
                        .into(),
                );
            }
        }
        let Some(run) = state.mic_test.start() else {
            return Ok(()); // already running
        };
        let gain = state.input_gain.clone();
        let sender_lane = state.sender_lane.clone();
        let noise_suppression = state.noise_suppression.clone();
        let vad_threshold_db = state.vad_threshold_db.clone();
        let (device, output_device) = {
            let config = state.config();
            (config.input_device.clone(), config.output_device.clone())
        };
        let monitor = monitor.unwrap_or(false);
        tokio::task::spawn_blocking(move || {
            use ringbuf::traits::Producer as _;
            use tauri::Emitter as _;
            let error_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // At unity: the input gain is the chain's, as in a call (T2.6)
            let unity = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits()));
            let (_stream, mut consumer) = match l4f_audio::capture::start_capture(
                device.as_deref(),
                error_flag.clone(),
                unity,
            ) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("microphone test: {e}");
                    run.end();
                    let _ = app.emit(
                        "mic-test-error",
                        serde_json::json!({"error": mic_error_text(&e.to_string())}),
                    );
                    return;
                }
            };

            // Self-monitoring: the only way to hear your own voice effect
            // before anyone else does. Its own playback stream, because the
            // test runs while disconnected and there is no mixer then.
            // bernd: 48 kHz only — a resampler for an audition is not worth
            // lifting out of the mixer.
            let mut monitoring = None;
            if monitor {
                let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                match l4f_audio::playback::start_playback(output_device.as_deref(), flag, None) {
                    Ok((stream, producer)) if stream.sample_rate() == 48_000 => {
                        monitoring = Some((stream, producer));
                    }
                    Ok(_) => {
                        let _ = app.emit(
                            "mic-test-error",
                            serde_json::json!({
                                "error": "Self-monitoring needs a 48 kHz output device"
                            }),
                        );
                    }
                    Err(e) => {
                        let _ = app.emit(
                            "mic-test-error",
                            serde_json::json!({"error": format!("Self-monitoring failed: {e}")}),
                        );
                    }
                }
            }
            // The call's own chain up to the gate (1.15 T2.8): the input gain,
            // RNNoise, the automatic gain, the voice detector, then our own
            // lane. The meter shows the level the gate judges and whether
            // the gate is open, not the raw microphone, which read 20+ dB
            // off in a noisy room (FA-2 F15). No echo canceller: the test
            // plays nothing but the monitor. Nothing is encoded or sent.
            let mut chain = l4f_audio::voice_send::CaptureChain::new(
                l4f_audio::voice_send::NoEncoder,
                vad_threshold_db.load(Ordering::Relaxed) as f32,
            );
            let mut controls = TestMic {
                noise_suppression: &noise_suppression,
                vad_threshold_db: &vad_threshold_db,
                sender_lane: &sender_lane,
                input_gain: &gain,
                level: -100.0,
            };
            let mut pending: Vec<f32> = Vec::new();
            let mut frame = vec![0.0f32; l4f_audio::format::OPUS_FRAME_SIZE];
            let mut scratch: Vec<f32> = Vec::new();
            let mut fx = l4f_audio::spatial::Effect::None;

            // The whole capture ring, so each pass drains everything captured
            // since the last one: a fixed 50 ms read per 50-ms-and-a-bit pass
            // lets the backlog creep up while the monitor's playback starves.
            let mut buf = vec![0.0f32; ringbuf::traits::Observer::capacity(&consumer).get()];
            while run.on() {
                // Unplugged: the meter would just stand still
                if error_flag.load(Ordering::Relaxed) {
                    run.end();
                    let _ = app.emit(
                        "mic-test-error",
                        serde_json::json!({
                            "error": "The microphone stopped. Is it still plugged in?"
                        }),
                    );
                    break;
                }
                let read = ringbuf::traits::Consumer::pop_slice(&mut consumer, &mut buf);
                if read > 0 {
                    // Clipping happens at the microphone: its raw peak
                    let peak = buf[..read].iter().fold(0.0f32, |m, s| m.max(s.abs()));
                    pending.extend_from_slice(&buf[..read]);
                    let (mut db, mut open, mut frames) = (-100.0f32, false, 0);
                    let n = frame.len();
                    let mut used = 0;
                    while pending.len() - used >= n {
                        frame.copy_from_slice(&pending[used..used + n]);
                        used += n;
                        let mic = chain.process(&mut frame, &mut controls);
                        fx = mic.fx;
                        db = db.max(controls.level);
                        open |= mic.voice;
                        frames += 1;
                        if let Some((_, producer)) = monitoring.as_mut() {
                            scratch.clear();
                            scratch.extend(frame.iter().flat_map(|&s| [s, s]));
                            l4f_audio::mixer::clamp(&mut scratch);
                            producer.push_slice(&scratch);
                        }
                    }
                    pending.drain(..used);
                    if frames > 0 {
                        let _ = app.emit(
                            "mic-test-level",
                            serde_json::json!({
                                "db": db,
                                "voice": open,
                                "clip": peak >= 0.999,
                            }),
                        );
                    }
                } else if monitoring.is_some() {
                    // Nothing captured: close the transmission so a radio
                    // squelches shut and opens again on the next word, exactly
                    // as the capture task does when the gate closes.
                    chain.hold(fx);
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        Ok(())
    }
}

/// Stop the mic test (no-op if not running).
#[tauri::command]
pub async fn stop_mic_test(state: State<'_, AppState>, app: tauri::AppHandle) -> Result<(), ()> {
    state.mic_test.stop();
    // Push-to-talk in a call: the microphone the test borrowed opens again
    settle_ptt_mic(&state, app).await;
    Ok(())
}

/// How long the output test spends in each ear before swapping.
const OUTPUT_TEST_SIDE: std::time::Duration = std::time::Duration::from_millis(1_200);

/// Play the synthetic voice hard left, then hard right, until stopped.
///
/// The one question the spatial test cannot answer: *is my left ear my left
/// ear?* That one orbits for eight seconds through the live mixer and needs a
/// connection (`start_spatial_test`); this one answers "are both sides working,
/// and are they the right way round" in two seconds, before the user has
/// joined anything. It emits `output-test-side {"side":"left"|"right"}` on
/// every swap, so the screen can name the side that should be sounding — the
/// answer is worthless if the user has to guess which one they are hearing.
#[tauri::command]
pub async fn start_output_test(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (state, app);
        return Err("Output test not available on Android".into());
    }
    #[cfg(not(target_os = "android"))]
    {
        let Some(run) = state.output_test.start() else {
            return Ok(()); // already running
        };
        let device = state.config().output_device.clone();
        tokio::task::spawn_blocking(move || {
            use ringbuf::traits::{Observer as _, Producer as _};
            use tauri::Emitter as _;
            let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // bernd: 48 kHz only, exactly like the mic test's monitor path —
            // a resampler for a two-second audition is not worth lifting out
            // of the mixer.
            let (stream, mut producer) =
                match l4f_audio::playback::start_playback(device.as_deref(), flag, None) {
                    Ok((s, p)) if s.sample_rate() == 48_000 => (s, p),
                    Ok(_) => {
                        run.end();
                        let _ = app.emit(
                            "output-test-error",
                            serde_json::json!({"error": "The output test needs a 48 kHz device"}),
                        );
                        return;
                    }
                    Err(e) => {
                        run.end();
                        let _ = app.emit(
                            "output-test-error",
                            serde_json::json!({"error": e.to_string()}),
                        );
                        return;
                    }
                };
            let _stream = stream;

            let frame = l4f_audio::format::OPUS_FRAME_SIZE;
            let mut mono = vec![0.0f32; frame];
            let mut stereo = vec![0.0f32; frame * 2];
            let mut sample: u64 = 0;
            let mut left = true;
            let mut side_started = std::time::Instant::now();
            let _ = app.emit("output-test-side", serde_json::json!({"side": "left"}));
            while run.on() {
                // Topped up by the ring's level, not fed a frame per timer
                // tick: a sleep overshoots, so one frame per 20 ms sleep runs
                // short of the device and crackles. Five frames in hand is
                // latency, but nobody is waiting on a test tone.
                while producer.occupied_len() < 5 * stereo.len() {
                    if side_started.elapsed() >= OUTPUT_TEST_SIDE {
                        left = !left;
                        side_started = std::time::Instant::now();
                        let _ = app.emit(
                            "output-test-side",
                            serde_json::json!({"side": if left { "left" } else { "right" }}),
                        );
                    }
                    l4f_audio::spatial::test_voice_frame(sample, &mut mono);
                    sample += frame as u64;
                    for (i, &s) in mono.iter().enumerate() {
                        stereo[2 * i] = if left { s } else { 0.0 };
                        stereo[2 * i + 1] = if left { 0.0 } else { s };
                    }
                    producer.push_slice(&stereo);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        Ok(())
    }
}

/// Stop the output test (no-op if not running).
#[tauri::command]
pub fn stop_output_test(state: State<'_, AppState>) {
    state.output_test.stop();
}
