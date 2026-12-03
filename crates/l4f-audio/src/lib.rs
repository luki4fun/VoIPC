#[cfg(not(target_os = "android"))]
pub mod capture;
pub mod clock;
pub mod decoder;
pub mod denoise;
#[cfg(not(target_os = "android"))]
pub mod device;
#[cfg(not(target_os = "android"))]
pub mod echo;
pub mod encoder;
pub mod format;
#[cfg(any(test, fuzzing))]
pub mod fuzz;
pub mod jitter;
pub mod libopus;
pub mod mix_thread;
pub mod mixer;
#[cfg(not(target_os = "android"))]
pub mod playback;
pub mod resample;
pub mod spatial;
pub mod vad;
pub mod voice_mix;
pub mod voice_send;

// ── Playback stats ───────────────────────────────────────────────────────
//
// Reported by whichever backend is compiled in (cpal or Oboe) and read by the
// mixer, which has to know two things about the device it cannot ask for:
// whether it is starving, and how much it swallows at once.

use std::sync::atomic::{AtomicU32, Ordering};

static UNDERRUNS: AtomicU32 = AtomicU32::new(0);
static REQUEST_MAX: AtomicU32 = AtomicU32::new(0);

/// A callback found the ring only partly filled: that is an audible gap. A
/// fully dry ring is silence, not a gap, and is not counted.
pub(crate) fn note_underrun() {
    UNDERRUNS.fetch_add(1, Ordering::Relaxed);
}

/// A callback asked for `samples` interleaved-stereo samples' worth of audio.
pub(crate) fn note_request(samples: usize) {
    REQUEST_MAX.fetch_max(samples as u32, Ordering::Relaxed);
}

/// Playback underruns since the last call.
pub fn take_underruns() -> u32 {
    UNDERRUNS.swap(0, Ordering::Relaxed)
}

/// The largest callback since the last call, in interleaved-stereo samples.
///
/// Read periodically rather than kept forever, so one outsized callback sizes
/// the cushion for a couple of seconds, not for the rest of the session. The
/// biggest of all, a stream's first (the device's whole buffer: 100 ms on ALSA
/// here, against 42.7 ms in steady state), is never noted: the prime covers it.
pub fn take_request_max() -> u32 {
    REQUEST_MAX.swap(0, Ordering::Relaxed)
}

/// The largest callback since the last [`take_request_max`], without
/// resetting it: the cushion reads the device's appetite as it happens
/// instead of only at the next statistics roll (B1-F3).
pub(crate) fn peek_request_max() -> u32 {
    REQUEST_MAX.load(Ordering::Relaxed)
}

/// Forget both, e.g. when a new stream is opened on a different device.
pub fn reset_playback_stats() {
    UNDERRUNS.store(0, Ordering::Relaxed);
    REQUEST_MAX.store(0, Ordering::Relaxed);
}

/// The playback stats are process-wide, so every test that renders through
/// them or reads them holds this: a render beside a read skews it.
#[cfg(test)]
pub(crate) static PLAYBACK_STATS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// Android audio via Oboe (AAudio/OpenSL ES)
/// The capture chain counts every sample as 48 kHz: a microphone that
/// delivers another rate would go out at the wrong pitch and tempo. Android
/// asks Oboe to convert (op P13, T4.4); this refuses whatever still is not
/// 48 kHz, so the open fails loudly instead.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn check_capture_rate(rate: u32) -> anyhow::Result<()> {
    if rate == 48_000 {
        Ok(())
    } else {
        anyhow::bail!("the microphone opened at {rate} Hz, not 48000 Hz")
    }
}

#[cfg(test)]
mod capture_rate_tests {
    #[test]
    fn a_capture_at_another_rate_is_refused() {
        assert!(super::check_capture_rate(48_000).is_ok());
        for r in [16_000, 44_100, 8_000, 96_000] {
            assert!(super::check_capture_rate(r).is_err(), "{r}");
        }
    }
}

#[cfg(target_os = "android")]
pub mod capture {
    use anyhow::Result;
    use oboe::{
        AudioInputCallback, AudioInputStreamSafe, AudioStream, AudioStreamBase, AudioStreamBuilder,
        DataCallbackResult, InputPreset, Mono, PerformanceMode, SampleRateConversionQuality,
        SharingMode,
    };
    use ringbuf::traits::{Producer, Split};
    use ringbuf::HeapRb;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Arc;

    const TARGET_SAMPLE_RATE: u32 = 48_000;
    const CAPTURE_BUFFER_SIZE: usize = 48_000 / 5; // ~200ms

    struct OboeCapture {
        producer: ringbuf::HeapProd<f32>,
        active: Arc<AtomicBool>,
        /// The input gain (f32 bits, 1.0 = unity), read per callback as the
        /// desktop capture does.
        gain: Arc<AtomicU32>,
        /// Gained samples, kept so the callback does not allocate.
        scratch: Vec<f32>,
        /// Raised when the stream dies; the capture task then reopens it.
        error: Arc<AtomicBool>,
    }

    impl AudioInputCallback for OboeCapture {
        type FrameType = (f32, Mono);

        fn on_audio_ready(
            &mut self,
            _stream: &mut dyn AudioInputStreamSafe,
            audio_data: &[f32],
        ) -> DataCallbackResult {
            if !self.active.load(Ordering::Relaxed) {
                return DataCallbackResult::Continue;
            }
            // Push samples into ring buffer (lock-free; when it is full the
            // newest samples are the ones dropped)
            let g = f32::from_bits(self.gain.load(Ordering::Relaxed));
            if g == 1.0 {
                let _ = self.producer.push_slice(audio_data);
            } else {
                self.scratch.clear();
                self.scratch.extend(audio_data.iter().map(|s| s * g));
                let _ = self.producer.push_slice(&self.scratch);
            }
            DataCallbackResult::Continue
        }

        fn on_error_after_close(
            &mut self,
            _stream: &mut dyn AudioInputStreamSafe,
            error: oboe::Error,
        ) {
            tracing::error!("Oboe input stream error: {:?}", error);
            // A route change (the call mode, a headset) disconnects the stream
            // for good; the capture task rebuilds it on this flag, as on desktop
            self.error.store(true, Ordering::Relaxed);
        }
    }

    pub struct CaptureStream {
        _stream: oboe::AudioStreamAsync<oboe::Input, OboeCapture>,
        sample_rate: u32,
        active: Arc<AtomicBool>,
    }

    // SAFETY: The Oboe stream is managed internally and the callback uses
    // lock-free ring buffers. CaptureStream is only used from the main thread.
    unsafe impl Send for CaptureStream {}

    pub fn start_capture(
        _device_name: Option<&str>,
        error_flag: Arc<AtomicBool>,
        gain: Arc<AtomicU32>,
    ) -> Result<(CaptureStream, ringbuf::HeapCons<f32>)> {
        let rb = HeapRb::<f32>::new(CAPTURE_BUFFER_SIZE);
        let (producer, consumer) = rb.split();
        let active = Arc::new(AtomicBool::new(true));

        let callback = OboeCapture {
            producer,
            active: active.clone(),
            gain,
            scratch: Vec::with_capacity(4096),
            error: error_flag,
        };

        // VoiceCommunication, not Unprocessed: it is the preset that turns on
        // the platform's echo canceller. On the loudspeaker, which is how a
        // phone call here starts, Unprocessed sent everybody their own voice
        // back (H3-01). RNNoise still runs on top, as the user's switch says.
        let mut stream = AudioStreamBuilder::default()
            .set_input()
            .set_sample_rate(TARGET_SAMPLE_RATE as i32)
            .set_mono()
            .set_f32()
            .set_performance_mode(PerformanceMode::LowLatency)
            .set_sharing_mode(SharingMode::Shared)
            .set_input_preset(InputPreset::VoiceCommunication)
            // A route that opens at another rate (Bluetooth SCO at 16 kHz,
            // some devices at 44.1 kHz) is converted to 48 kHz by Oboe; the
            // chain counts every sample as 48 kHz (op P13, T4.4)
            .set_sample_rate_conversion_quality(SampleRateConversionQuality::Medium)
            .set_callback(callback)
            .open_stream()
            .map_err(|e| anyhow::anyhow!("Failed to open Oboe input stream: {:?}", e))?;

        let actual_rate = stream.get_sample_rate() as u32;
        tracing::info!("Oboe capture: opened at {}Hz", actual_rate);
        // Never a call at the wrong pitch: a stream that still delivers
        // another rate fails the open loudly instead
        super::check_capture_rate(actual_rate)?;

        stream
            .start()
            .map_err(|e| anyhow::anyhow!("Failed to start Oboe input: {:?}", e))?;

        Ok((
            CaptureStream {
                _stream: stream,
                sample_rate: actual_rate,
                active,
            },
            consumer,
        ))
    }

    impl CaptureStream {
        pub fn sample_rate(&self) -> u32 {
            self.sample_rate
        }
        pub fn pause(&self) -> Result<()> {
            // Oboe input streams don't support pause — stop writing to buffer instead
            self.active.store(false, Ordering::Relaxed);
            Ok(())
        }
        pub fn play(&self) -> Result<()> {
            self.active.store(true, Ordering::Relaxed);
            Ok(())
        }
    }
}

#[cfg(target_os = "android")]
pub mod playback {
    use anyhow::Result;
    use oboe::{
        AudioOutputCallback, AudioOutputStreamSafe, AudioStream, AudioStreamBase,
        AudioStreamBuilder, ContentType, DataCallbackResult, Mono, PerformanceMode, SharingMode,
        Usage,
    };
    use ringbuf::traits::{Consumer, Producer, Split};
    use ringbuf::HeapRb;
    use std::sync::Arc;

    use crate::mix_thread::MixWake;

    const TARGET_SAMPLE_RATE: u32 = 48_000;
    // ~200ms of interleaved stereo samples
    const PLAYBACK_BUFFER_SIZE: usize = 48_000 / 5 * 2;

    struct OboePlayback {
        consumer: ringbuf::HeapCons<f32>,
        /// Interleaved stereo pulled from the ring before the downmix.
        scratch: Vec<f32>,
        /// Told after every callback so the mixer runs on the device clock;
        /// `None` for a stream that is not the voice mixer's, which also
        /// leaves the playback stats alone.
        wake: Option<Arc<MixWake>>,
        /// No callback yet: its outsized ask is covered by the prime.
        first: bool,
        /// Raised when the stream dies; the mixer then reopens it.
        error: Arc<std::sync::atomic::AtomicBool>,
        /// The output's fades across holes (the desktop's, voice_mix.rs).
        fade: crate::voice_mix::OutputFade,
    }

    impl AudioOutputCallback for OboePlayback {
        type FrameType = (f32, Mono);

        // bernd: the mixer produces stereo, Android plays the mono downmix
        // — distance attenuation works, panning does not. Real stereo needs
        // set_stereo() + FrameType (f32, Stereo) here and a look at the
        // MODE_IN_COMMUNICATION routing in MainActivity.kt, which mono-ifies
        // the stream on many devices.
        fn on_audio_ready(
            &mut self,
            _stream: &mut dyn AudioOutputStreamSafe,
            audio_data: &mut [f32],
        ) -> DataCallbackResult {
            let frames = audio_data.len();
            let report = self.wake.is_some();
            if report && !std::mem::take(&mut self.first) {
                crate::note_request(frames * 2);
            }
            self.scratch.clear();
            self.scratch.resize(frames * 2, 0.0);
            let read = self.consumer.pop_slice(&mut self.scratch) / 2;
            // A short read fades out, a dry ring decays, the sound after a
            // hole fades in; each hole counted once
            if self.fade.apply(&mut self.scratch, read) && report {
                crate::note_underrun();
            }
            for (out, pair) in audio_data.iter_mut().zip(self.scratch.as_chunks::<2>().0) {
                *out = 0.5 * (pair[0] + pair[1]);
            }
            if let Some(wake) = &self.wake {
                wake.notify();
            }
            DataCallbackResult::Continue
        }

        fn on_error_after_close(
            &mut self,
            _stream: &mut dyn AudioOutputStreamSafe,
            error: oboe::Error,
        ) {
            tracing::error!("Oboe output stream error: {:?}", error);
            self.error.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub struct PlaybackStream {
        _stream: oboe::AudioStreamAsync<oboe::Output, OboePlayback>,
        sample_rate: u32,
    }

    // SAFETY: The Oboe stream is managed internally and the callback uses
    // lock-free ring buffers. PlaybackStream is only used from the main thread.
    unsafe impl Send for PlaybackStream {}
    unsafe impl Sync for PlaybackStream {}

    pub fn start_playback(
        _device_name: Option<&str>,
        error_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
        wake: Option<Arc<MixWake>>,
    ) -> Result<(PlaybackStream, ringbuf::HeapProd<f32>)> {
        if wake.is_some() {
            crate::reset_playback_stats();
        }
        let rb = HeapRb::<f32>::new(PLAYBACK_BUFFER_SIZE);
        let (mut producer, consumer) = rb.split();

        // Silence in front of the first callback, for the same reason the cpal
        // path does it: nothing can size a cushion before the device has asked
        // for anything once.
        let prime = vec![0.0f32; TARGET_SAMPLE_RATE as usize / 10 * 2];
        let _ = producer.push_slice(&prime);

        let callback = OboePlayback {
            consumer,
            scratch: Vec::new(),
            wake,
            first: true,
            error: error_flag,
            fade: Default::default(),
        };

        let mut stream = AudioStreamBuilder::default()
            .set_output()
            .set_sample_rate(TARGET_SAMPLE_RATE as i32)
            .set_mono()
            .set_f32()
            .set_performance_mode(PerformanceMode::LowLatency)
            .set_sharing_mode(SharingMode::Shared)
            .set_usage(Usage::VoiceCommunication)
            .set_content_type(ContentType::Speech)
            .set_callback(callback)
            .open_stream()
            .map_err(|e| anyhow::anyhow!("Failed to open Oboe output stream: {:?}", e))?;

        let actual_rate = stream.get_sample_rate() as u32;
        tracing::info!("Oboe playback: opened at {}Hz", actual_rate);

        stream
            .start()
            .map_err(|e| anyhow::anyhow!("Failed to start Oboe output: {:?}", e))?;

        Ok((
            PlaybackStream {
                _stream: stream,
                sample_rate: actual_rate,
            },
            producer,
        ))
    }

    impl PlaybackStream {
        pub fn sample_rate(&self) -> u32 {
            self.sample_rate
        }
    }
}

#[cfg(target_os = "android")]
pub mod device {
    use anyhow::Result;

    #[derive(Debug, Clone)]
    pub struct AudioDeviceInfo {
        pub name: String,
        pub is_default: bool,
    }

    // Android handles audio routing automatically — expose default devices only
    pub fn list_input_devices() -> Result<Vec<AudioDeviceInfo>> {
        Ok(vec![AudioDeviceInfo {
            name: "Default Microphone".into(),
            is_default: true,
        }])
    }

    pub fn list_output_devices() -> Result<Vec<AudioDeviceInfo>> {
        Ok(vec![AudioDeviceInfo {
            name: "Default Speaker".into(),
            is_default: true,
        }])
    }
}
