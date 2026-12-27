//! Our screen share on the desktop around its frame path (the `voipc-share` crate): capture
//! (PipeWire, WGC), the sharer's preview and share sound, and a watched share's frame on screen.
#[cfg(not(target_os = "android"))]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
// What the page asks of our share (its Tauri commands)
pub(crate) mod control;
// The sharer's own preview
#[cfg(not(target_os = "android"))]
mod preview;
// How a multichannel capture becomes the share's mono sound
#[cfg(not(target_os = "android"))]
pub(crate) mod downmix;
#[cfg(not(target_os = "android"))]
use std::sync::{Arc, PoisonError};
#[cfg(not(target_os = "android"))]
use std::time::Instant;

use base64::Engine;
use tauri::{Emitter, Manager};
#[cfg(not(target_os = "android"))]
use tokio::sync::mpsc;
use tracing::warn;

#[cfg(not(target_os = "android"))]
use voipc_protocol::video::ScreenShareAudioPacket;

#[cfg(not(target_os = "android"))]
pub(crate) use preview::SharePreview;
/// The wall clock in ms that loss signals, the ladder, pings and seat asks are kept on.
pub use voipc_share::ladder::epoch_ms;

/// The connection's video channel as the share's send sink: fragments go out without waiting.
#[cfg(not(target_os = "android"))]
pub(crate) struct VideoTx {
    pub tx: mpsc::Sender<Vec<u8>>,
    /// Our frames the connection took and has not delivered yet (`network::VideoInFlight`).
    pub in_flight: Arc<crate::network::VideoInFlight>,
}

#[cfg(not(target_os = "android"))]
impl voipc_share::sender::VideoSink for VideoTx {
    fn capacity(&self) -> usize {
        self.tx.capacity()
    }

    fn try_send(&self, packet: Vec<u8>) -> Result<(), voipc_share::sender::Refused> {
        use voipc_share::sender::Refused;
        self.tx.try_send(packet).map_err(|e| match e {
            mpsc::error::TrySendError::Full(packet) => Refused::Full(packet),
            mpsc::error::TrySendError::Closed(_) => Refused::Closed,
        })
    }

    /// Fragments the video sender task (network/send.rs, which paces a key over two round
    /// trips) has not taken yet, or a frame it wrote into the connection that is not delivered
    /// a round trip and `WAITS_PAST_RTT` later: QUIC takes what its congestion window holds
    /// back into its own buffer, so the channel alone shows nothing of a congested uplink.
    fn waiting(&self) -> bool {
        self.tx.capacity() < self.tx.max_capacity() || self.in_flight.waits(Instant::now())
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod video_tx_tests {
    use super::*;
    use std::time::Duration;
    use voipc_share::sender::VideoSink;

    /// Row 4.3: the video channel says fragments wait while the sender task has not taken
    /// every one it was handed (what the bottom rung waits for).
    #[test]
    fn the_video_channel_says_when_fragments_wait_to_go_out() {
        let (tx, mut rx) = mpsc::channel(4);
        let sink = VideoTx {
            tx,
            in_flight: Arc::default(),
        };
        assert!(!sink.waiting());
        assert!(sink.try_send(vec![1]).is_ok());
        assert!(sink.waiting());
        assert_eq!(rx.try_recv().ok(), Some(vec![1]));
        assert!(!sink.waiting());
    }

    /// W3f review R2: with the channel empty, a frame the connection took and has not delivered
    /// a round trip and 50 ms after it was written waits for the link (QUIC buffered it behind
    /// its congestion window, or it waits in a queue on the way), and the bottom rung waits too.
    #[test]
    fn a_frame_the_connection_has_not_delivered_a_round_trip_later_waits_for_the_link() {
        let (tx, _rx) = mpsc::channel(4);
        let sink = VideoTx {
            tx,
            in_flight: Arc::default(),
        };
        let ms = Duration::from_millis;
        sink.in_flight.saw_rtt(ms(40));
        // Written just now: on its way, not waiting
        let fresh = sink.in_flight.written(Instant::now());
        assert!(!sink.waiting());
        sink.in_flight.delivered(fresh);
        // Written a least round trip and 50 ms ago (and a bit), not yet delivered: waiting
        let old = sink.in_flight.written(Instant::now() - ms(100));
        assert!(sink.waiting());
        sink.in_flight.delivered(old);
        assert!(!sink.waiting());
    }
}

/// Our capture ended though nobody stopped it: its source is gone, or it failed (`failed`, the
/// error in words). The page ends the share as a Stop would (relay, portal) and says why. Said
/// once, and not at all once a stop, a source switch or a leave cleared `active`.
#[cfg(not(target_os = "android"))]
fn capture_ended(app: &tauri::AppHandle, active: &AtomicBool, failed: Option<&str>) {
    if active.swap(false, Ordering::Relaxed) {
        let _ = app.emit(
            "screenshare-source-ended",
            serde_json::json!({ "reason": failed }),
        );
    }
}

/// The share's sound did not start, or it stopped: the picture goes on without it and the sound
/// counts as off, so the page's switch shows what is so. Said once, and not when it was off.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn share_sound_failed(app: &tauri::AppHandle, audio_enabled: &AtomicBool, why: &str) {
    warn!("the share goes out without its sound: {why}");
    if audio_enabled.swap(false, Ordering::Relaxed) {
        let _ = app.emit("share-sound-failed", serde_json::json!({ "reason": why }));
    }
}

/// Whether the running share's sound is gone for good. Linux opens it anew at each switch.
pub(crate) fn share_sound_gone() -> bool {
    #[cfg(target_os = "windows")]
    return windows::sound_gone();
    #[cfg(not(target_os = "windows"))]
    false
}

/// Whether a share sends this computer's sound unless the sharer said otherwise. Off on Linux:
/// what is captured there is the whole output, the call included, so the people in it would
/// hear themselves. Windows leaves VoIPC's own playback out.
pub(crate) const SHARE_SOUND_DEFAULT: bool = !cfg!(target_os = "linux");

// ── Platform-specific capture backends ───────────────────────────────────

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_sound;
#[cfg(target_os = "linux")]
pub use linux::{
    enumerate_displays, enumerate_windows, share_session, spawn_capture_task, x11_parent,
    CaptureSession,
};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
mod windows_loopback;
#[cfg(target_os = "windows")]
mod windows_preview;
#[cfg(target_os = "windows")]
pub use windows::{
    enumerate_displays, enumerate_windows, request_screencast, spawn_capture_task, CaptureSession,
};
#[cfg(target_os = "windows")]
pub use windows_preview::source_picture;

// ── Android stubs ────────────────────────────────────────────────────────

#[cfg(target_os = "android")]
pub struct CaptureSession;

#[cfg(target_os = "android")]
pub fn enumerate_displays() -> Vec<DisplayInfo> {
    Vec::new()
}

#[cfg(target_os = "android")]
pub fn enumerate_windows() -> Vec<WindowInfo> {
    Vec::new()
}

// ── Source enumeration types (cross-platform) ─────────────────────────────

/// Information about an available display/monitor for screen capture.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

/// Information about an available window for screen capture.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WindowInfo {
    pub id: String,
    pub title: String,
    pub app_name: String,
}

#[cfg(not(target_os = "android"))]
/// Opus parameters for screen share audio (desktop audio, not voice).
pub(crate) const SCREEN_AUDIO_FRAME_SIZE: usize = 960; // 20ms at 48kHz
#[cfg(not(target_os = "android"))]
pub(crate) const SCREEN_AUDIO_BITRATE: i32 = 64_000; // 64 kbps
/// The share's sound in stereo (row 5.3, the owner's default): 128 kbps, constant (320-byte
/// packets), the browser sharer's `SHARE_SOUND_STEREO_BITRATE`.
#[cfg(not(target_os = "android"))]
pub(crate) const SCREEN_AUDIO_STEREO_BITRATE: i32 = 128_000;

/// The protocol whose relays serve only viewers that decode a share's sound in stereo.
#[cfg(not(target_os = "android"))]
const STEREO_SOUND_PROTOCOL: u32 = 28;

/// How many channels our share's sound goes out in towards a relay on `relay_protocol` (row
/// 5.3): stereo on protocol 28 and later, whose relays admit 1.16 apps and browsers only, all
/// of which decode it in stereo; mono to an older relay, whose browser viewers decode a share's
/// sound on a mono decoder and concealed every lost stereo frame 15-16 dB too quiet (skop F4).
/// The browser sharer's rule is `shareSoundStereo` (share-sound-rules.ts).
#[cfg(not(target_os = "android"))]
pub(crate) fn sound_channels(relay_protocol: u32) -> usize {
    if relay_protocol >= STEREO_SOUND_PROTOCOL {
        2
    } else {
        1
    }
}

/// The encoder of a share's sound in `channels` (1 or 2, [`sound_channels`]).
#[cfg(not(target_os = "android"))]
pub(crate) fn sound_encoder(channels: usize) -> anyhow::Result<l4f_audio::encoder::Encoder> {
    if channels == 2 {
        l4f_audio::encoder::Encoder::new_screen_audio_stereo(SCREEN_AUDIO_STEREO_BITRATE)
    } else {
        l4f_audio::encoder::Encoder::new_screen_audio(SCREEN_AUDIO_BITRATE)
    }
}

/// Video frame_id and screen-audio sequence feed the AES-GCM nonce
/// (session_id ‖ counter ‖ type/fragment) under the channel media key, which
/// outlives individual shares — so the counters must never restart while the
/// process runs, or share #2 would reuse share #1's nonces. Process-wide
/// monotonic, same reasoning as `voice_sequence` on the connection.
#[cfg(not(target_os = "android"))]
static SHARE_AUDIO_SEQ: AtomicU32 = AtomicU32::new(0);

// ── Shared audio processing pipeline ─────────────────────────────────────

#[cfg(not(target_os = "android"))]
/// State for screen share audio: accumulate → Opus encode → encrypt → send.
pub(crate) struct AudioProcessor {
    pub encoder: Option<l4f_audio::encoder::Encoder>,
    pub accumulator: Vec<f32>,
    pub sequence: u32,
    pub session_id: u32,
    pub start_time: Instant,
    pub audio_tx: mpsc::Sender<Vec<u8>>,
    pub active: Arc<AtomicBool>,
    pub audio_enabled: Arc<AtomicBool>,
    pub packet_count: Arc<AtomicU32>,
    pub sample_rate: u32,
    pub channels: u32,
    pub media_key: Arc<std::sync::Mutex<voipc_crypto::MediaKeyRing>>,
    pub channel_id: Arc<AtomicU32>,
    /// Device-rate → 48kHz resamplers, one per channel sent, lazily built when `sample_rate`
    /// isn't 48kHz (WASAPI loopback runs at the output device's rate). Keyed by the
    /// rate they were built for so a renegotiation rebuilds them.
    pub resampler: Option<(u32, Vec<l4f_audio::resample::Resampler>)>,
    /// Scratch for each downmixed side (one for mono) before resampling.
    pub side_buf: [Vec<f32>; 2],
    /// Channels the sound is encoded and sent in (`sound_channels`): 2 towards a protocol-28
    /// relay, the accumulator then holds interleaved pairs, left, right
    pub out_channels: usize,
    /// People watching; with none, capture runs for the video preview only
    /// and no screen audio is sent.
    pub viewers: Arc<AtomicU32>,
    /// Silence frames while the capture hands over nothing (`tick`)
    pub silence: SilenceFill,
    /// How much each captured channel counts on the left and the right of the sound
    /// (`downmix::side_weights`; a mono sound takes their mean); another length than
    /// `channels` is an equal average
    pub weights: Vec<[f32; 2]>,
    /// Epoch ms of the last viewer report of loss (`ShareHandles::sound_loss_ms`)
    pub sound_loss_ms: Arc<AtomicU64>,
    /// The packet sent last, repeated after the next while copies are on (`sound_copies`)
    pub last_sent: Option<Vec<u8>>,
    /// When the capture last handed over samples (or a tick owed silence): the frames still in
    /// the accumulator then were captured just before it (`first_sample_at`)
    pub filled_at: Instant,
}

/// When the first sample of a frame was captured (row 5.6): the capture handed over the
/// samples up to `filled_at`, and `waiting` of them, this frame's first included, were not sent
/// yet. The share's sound is stamped with it on the share's clock, which the picture's capture
/// stamps are on, so a viewer can hold one to the other; it used to be stamped when encoded,
/// up to a frame and a capture quantum late, every frame of one hand-over with the same stamp.
#[cfg(not(target_os = "android"))]
pub(crate) fn first_sample_at(filled_at: Instant, waiting: usize) -> Instant {
    let behind = std::time::Duration::from_micros(waiting as u64 * 1_000_000 / 48_000);
    filled_at.checked_sub(behind).unwrap_or(filled_at)
}

/// How long after a viewer's loss report the share's sound goes out twice (row 5.4): long, as
/// a viewer reports only the windows it dropped video frames in (share-sound-rules.ts).
#[cfg(not(target_os = "android"))]
pub(crate) const SOUND_COPIES_MS: u64 = 30_000;

/// Whether each share-sound packet goes out a second time, one frame later (row 5.4, op F5):
/// while a viewer reported loss in the last `SOUND_COPIES_MS`. Music runs in Opus's CELT mode,
/// which has no in-band FEC, so a lost 20 ms frame was concealment; the copy, the same sealed
/// bytes (the same nonce and plaintext: a retransmission, not a second encryption), repairs
/// all but the frames whose copy is lost too. The relay sees each packet twice at a fixed
/// 20 ms, switched by reports it carries, never by the sound.
#[cfg(not(target_os = "android"))]
pub(crate) fn sound_copies(now_ms: u64, loss_ms: u64) -> bool {
    loss_ms != 0 && now_ms.saturating_sub(loss_ms) < SOUND_COPIES_MS
}

/// How long the capture may say nothing before the share's sound goes on as silence
#[cfg(not(target_os = "android"))]
const SILENCE_AFTER: std::time::Duration = std::time::Duration::from_millis(60);
#[cfg(not(target_os = "android"))]
const SOUND_FRAME_TIME: std::time::Duration = std::time::Duration::from_millis(20);
/// At most this many silence frames at once (a stalled ticker skips the rest)
#[cfg(not(target_os = "android"))]
const SILENCE_BURST: u32 = 3;

/// The share's sound keeps its 20 ms clock through a pause (row 5.2): WASAPI's loopback hands
/// over no buffer while nothing plays, so a pause showed the relay as a gap in the packets, the
/// one thing about the shared sound a constant bitrate (l4f-audio v0.1.1: a silence frame as
/// long as any other) leaves visible. Once the capture has said nothing for
/// `SILENCE_AFTER`, a ticker owes one silence frame per 20 ms until it speaks again. What stays
/// visible is the pause's start: the packets stop for `SILENCE_AFTER`, then the owed frames
/// catch up at once. Its length can show too: silence goes out when the capture thread's 20 ms
/// wait times out (plus the scheduler's slack, so in ones and twos), sound on the device's own
/// buffer clock, and a relay that times the packets can tell the two rhythms apart (P4c E5).
/// Hiding the start would hold every frame `SILENCE_AFTER` before it is sent; hiding the length
/// would send sound and silence off one clock, up to a frame later.
#[cfg(not(target_os = "android"))]
pub(crate) struct SilenceFill {
    /// When the capture last handed over sound
    heard: Instant,
    /// How far sound or silence frames have covered
    covered: Instant,
}

#[cfg(not(target_os = "android"))]
impl SilenceFill {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            heard: now,
            covered: now,
        }
    }

    /// The capture handed over sound at `now`.
    pub(crate) fn heard(&mut self, now: Instant) {
        self.heard = now;
        self.covered = now;
    }

    /// Silence frames owed at `now`: none while the capture flows, then one per 20 ms since
    /// the last sound or the last frame owed (at most `SILENCE_BURST` at once).
    pub(crate) fn owed(&mut self, now: Instant) -> u32 {
        if now.saturating_duration_since(self.heard) < SILENCE_AFTER {
            return 0;
        }
        let behind = now.saturating_duration_since(self.covered);
        let due = (behind.as_micros() / SOUND_FRAME_TIME.as_micros()) as u32;
        if due > SILENCE_BURST {
            // A stalled ticker: no burst of old silence, the clock starts again from now
            self.covered = now;
            return 1;
        }
        self.covered += SOUND_FRAME_TIME * due;
        due
    }
}

#[cfg(not(target_os = "android"))]
impl AudioProcessor {
    /// Process raw f32 audio bytes: downmix to stereo or mono, accumulate, Opus-encode, send.
    pub fn process(&mut self, raw_data: &[u8]) {
        if !self.audio_enabled.load(Ordering::Relaxed) || self.viewers.load(Ordering::Relaxed) == 0
        {
            self.accumulator.clear();
            return;
        }
        let now = Instant::now();
        self.silence.heard(now);
        self.filled_at = now;

        if self.encoder.is_none() {
            return;
        }

        let channels = self.channels as usize;
        if channels == 0 {
            return;
        }

        let sample_count = raw_data.len() / 4;
        // Read, not cast: a PipeWire or WASAPI buffer need not be 4-aligned,
        // and a `&[f32]` over one that is not is undefined behaviour (H3-17)
        let sample =
            |i: usize| f32::from_ne_bytes(raw_data[i * 4..i * 4 + 4].try_into().expect("4 bytes"));

        let frame_count = sample_count / channels;
        if self.weights.len() != channels {
            self.weights = vec![[1.0 / channels as f32; 2]; channels];
        }
        let out = self.out_channels.clamp(1, 2);
        // Mono: each channel's weight is the mean of its two sides (`downmix::mono_of`)
        let weights: Vec<[f32; 2]> = if out == 2 {
            self.weights.clone()
        } else {
            downmix::mono_of(&self.weights)
                .into_iter()
                .map(|m| [m, m])
                .collect()
        };
        // A loud surround mix can sum past full scale; Opus would clip it harder
        let side = |i: usize, s: usize| -> f32 {
            let mut sum = 0.0f32;
            for (ch, w) in weights.iter().enumerate() {
                sum += w[s] * sample(i * channels + ch);
            }
            sum.clamp(-1.0, 1.0)
        };
        let rate = self.sample_rate;
        if rate != 0 && rate != 48_000 {
            // Device delivers at its own rate (WASAPI loopback especially);
            // Opus frames must be 48kHz — downmix, then resample each side into the
            // accumulator. Without this the audio plays pitch-shifted.
            for (s, buf) in self.side_buf.iter_mut().enumerate().take(out) {
                buf.clear();
                buf.extend((0..frame_count).map(|i| side(i, s)));
            }
            if self
                .resampler
                .as_ref()
                .is_none_or(|(r, sides)| *r != rate || sides.len() != out)
            {
                let sides = (0..out)
                    .map(|_| l4f_audio::resample::Resampler::new(rate, 48_000))
                    .collect();
                self.resampler = Some((rate, sides));
            }
            let (_, resamplers) = self.resampler.as_mut().expect("just set");
            if out == 1 {
                resamplers[0].process(&self.side_buf[0], &mut self.accumulator);
            } else {
                let (mut left, mut right) = (Vec::new(), Vec::new());
                resamplers[0].process(&self.side_buf[0], &mut left);
                resamplers[1].process(&self.side_buf[1], &mut right);
                // One rate, one input length: both sides give the same count
                for (l, r) in left.into_iter().zip(right) {
                    self.accumulator.extend([l, r]);
                }
            }
        } else {
            for i in 0..frame_count {
                for s in 0..out {
                    self.accumulator.push(side(i, s));
                }
            }
        }

        self.send_ready_frames();
    }

    /// The capture's clock tick (every 20 ms): while it hands over nothing, silence frames go
    /// out in its place (`SilenceFill`).
    pub fn tick(&mut self, now: Instant) {
        if !self.audio_enabled.load(Ordering::Relaxed)
            || self.viewers.load(Ordering::Relaxed) == 0
            || self.encoder.is_none()
        {
            self.silence.heard(now);
            return;
        }
        let owed = self.silence.owed(now) as usize;
        if owed == 0 {
            return;
        }
        let len = self.accumulator.len() + owed * SCREEN_AUDIO_FRAME_SIZE * self.out_channels;
        self.accumulator.resize(len, 0.0);
        self.filled_at = now;
        self.send_ready_frames();
    }

    /// Encode, seal and send every whole 20 ms frame the accumulator holds.
    fn send_ready_frames(&mut self) {
        let Some(encoder) = self.encoder.as_mut() else {
            return;
        };
        let filled_at = self.filled_at;
        let out = self.out_channels.max(1);
        let frame_len = SCREEN_AUDIO_FRAME_SIZE * out;
        while self.accumulator.len() >= frame_len {
            let captured_at = first_sample_at(filled_at, self.accumulator.len() / out);
            let frame: Vec<f32> = self.accumulator.drain(..frame_len).collect();
            // Assigned per frame, never incremented locally (nonce uniqueness
            // across share sessions — see SHARE_AUDIO_SEQ).
            self.sequence = SHARE_AUDIO_SEQ.fetch_add(1, Ordering::Relaxed);

            let opus_data = match encoder.encode(&frame) {
                Ok(data) => data,
                Err(e) => {
                    warn!("Screen audio Opus encode error: {}", e);
                    continue;
                }
            };

            let timestamp = captured_at
                .saturating_duration_since(self.start_time)
                .as_millis() as u32;

            // Clone instead of holding the shared mutex across encrypt+send.
            let (key_opt, stream_id) = {
                let guard = self
                    .media_key
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                (guard.current().cloned(), guard.stream_id())
            };

            let packet = if let Some(key) = key_opt.as_ref() {
                let ch_id = self.channel_id.load(Ordering::Relaxed);
                let aad = voipc_crypto::media_keys::build_aad(ch_id, 0x15, self.session_id);
                match voipc_crypto::media_encrypt(
                    key,
                    stream_id,
                    self.sequence,
                    0,
                    &aad,
                    &opus_data,
                ) {
                    Ok(encrypted) => ScreenShareAudioPacket::new_encrypted(
                        self.session_id,
                        self.sequence,
                        timestamp,
                        key.key_id,
                        stream_id,
                        encrypted,
                    ),
                    Err(e) => {
                        warn!("Screen audio encryption failed: {}", e);
                        continue;
                    }
                }
            } else {
                // Never send plaintext (see the video path above)
                continue;
            };

            let bytes = packet.to_bytes();
            let copies = sound_copies(epoch_ms(), self.sound_loss_ms.load(Ordering::Relaxed));
            match self.audio_tx.try_send(bytes.clone()) {
                Ok(()) => {
                    self.packet_count.fetch_add(1, Ordering::Relaxed);
                }
                Err(mpsc::error::TrySendError::Full(_)) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.active.store(false, Ordering::Relaxed);
                    return;
                }
            }
            // The previous packet again, one frame late, while a viewer reports loss
            if let Some(previous) = self.last_sent.take().filter(|_| copies) {
                let _ = self.audio_tx.try_send(previous);
            }
            self.last_sent = copies.then_some(bytes);
        }
    }
}

// ── Frame decoding (viewer side — cross-platform) ────────────────────────

/// Reusable state for frame decoding + JPEG encoding. Android too: its
/// pure-Rust path (I420 → RGB → `image` JPEG) took 32 ms a 1080p frame on a
/// desktop core, several times that on a phone; TurboJPEG from the YUV takes
/// 2 (H3-07).
pub struct FrameDecodeBuffers {
    pub compressor: turbojpeg::Compressor,
}

impl FrameDecodeBuffers {
    pub fn new() -> anyhow::Result<Self> {
        let mut compressor = turbojpeg::Compressor::new()
            .map_err(|e| anyhow::anyhow!("Failed to create TurboJPEG compressor: {e}"))?;
        // q90: at q70 the viewer's JPEG lost 15 dB more on text than the video
        // codec did (H3-04). It costs about 75 % more IPC; binary frames to a
        // WebGL viewer are the 1.x answer.
        compressor
            .set_quality(90)
            .map_err(|e| anyhow::anyhow!("Failed to set JPEG quality: {e}"))?;
        Ok(Self { compressor })
    }
}

/// Render a decoded frame to the frontend as a base64 JPEG, in JPEG's own
/// YCbCr: only the frame shown pays for that conversion. `came_ms`: when the first frame since
/// the last one shown reached the decoder (wall clock), and `gap`: frames went missing since, for
/// the page's freeze count.
pub fn render_frame(
    frame: &mut l4f_video::decoder::DecodedFrame,
    app_handle: &tauri::AppHandle,
    buffers: &mut FrameDecodeBuffers,
    came_ms: u64,
    gap: bool,
) {
    let started = std::time::Instant::now();
    l4f_video::to_jpeg_ycbcr(
        &mut frame.i420_data,
        frame.width as usize,
        frame.height as usize,
        frame.full_range,
        frame.bt709,
    );
    let yuv_image = turbojpeg::YuvImage {
        pixels: frame.i420_data.as_slice(),
        width: frame.width as usize,
        height: frame.height as usize,
        align: 1,
        subsamp: turbojpeg::Subsamp::Sub2x2,
    };

    let converted = std::time::Instant::now();
    let jpeg_data = match buffers.compressor.compress_yuv_to_vec(yuv_image) {
        Ok(data) => data,
        Err(e) => {
            warn!("TurboJPEG encode error: {}", e);
            return;
        }
    };
    let compressed = std::time::Instant::now();

    let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg_data);
    let url = format!("data:image/jpeg;base64,{}", b64);
    let (seq, at_ms) = crate::view_timing::stamp();
    // Only to the window that draws it: the pop-out while one is open, the
    // main window otherwise. `emit` went to every window, so a popped-out
    // share was serialised and delivered twice a frame — once to a main
    // window that was showing "popped out" instead of the picture.
    let target = if app_handle.get_webview_window(POPOUT_LABEL).is_some() {
        POPOUT_LABEL
    } else {
        "main"
    };
    let _ = app_handle.emit_to(
        target,
        "screenshare-frame",
        &SharedFrame {
            url,
            seq,
            at_ms,
            came_ms,
            gap,
        },
    );
    crate::view_timing::rendered(
        converted - started,
        compressed - converted,
        compressed.elapsed(),
    );
}

/// A shown frame as the WebView gets it: the picture, its number, and the wall-clock ms
/// it went out at, for `report_view_timing`; and when the first frame since the last one shown
/// reached the decoder and whether frames went missing since, for the share's stats
/// (`share-view-stats.ts`: frames decoded while the picture waited for a keyframe never reach
/// the page, and frames the relay dropped never reach the app).
#[derive(serde::Serialize)]
struct SharedFrame {
    url: String,
    seq: u64,
    at_ms: u64,
    came_ms: u64,
    gap: bool,
}

// ── Share picker pictures (Windows; pure, so they test anywhere) ───────────

/// A picker tile's picture: the source's still as a JPEG data URL, and a window's icon as a
/// PNG one, the tile's picture when there is no still (minimised, protected, one colour).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct SourcePicture {
    pub picture: Option<String>,
    pub icon: Option<String>,
}

/// The largest a picker tile's picture is made.
pub(crate) const PREVIEW_MAX: (u32, u32) = (320, 180);

/// The size a source's picture is drawn at: within `PREVIEW_MAX`, its aspect kept, never
/// larger than the source, at least one pixel a side.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn preview_size(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (1, 1);
    }
    let (mw, mh) = PREVIEW_MAX;
    let scale = (mw as f64 / w as f64).min(mh as f64 / h as f64).min(1.0);
    let fit = |v: u32| ((v as f64 * scale).round() as u32).max(1);
    (fit(w), fit(h))
}

/// A BGRA picture made smaller by area averaging: each output pixel is the mean of the source
/// pixels it covers, so text and edges blur instead of flickering in and out.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn downscale_bgra(
    src: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    ow: usize,
    oh: usize,
) -> Vec<u8> {
    let mut out = vec![0u8; ow * oh * 4];
    if w == 0 || h == 0 || ow == 0 || oh == 0 || src.len() < stride * (h - 1) + w * 4 {
        return out;
    }
    for oy in 0..oh {
        let (y0, y1) = (oy * h / oh, ((oy + 1) * h / oh).max(oy * h / oh + 1).min(h));
        for ox in 0..ow {
            let (x0, x1) = (ox * w / ow, ((ox + 1) * w / ow).max(ox * w / ow + 1).min(w));
            let mut sum = [0u32; 4];
            for y in y0..y1 {
                let row = &src[y * stride..];
                for x in x0..x1 {
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += row[x * 4 + c] as u32;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (oy * ow + ox) * 4;
            for c in 0..4 {
                out[o + c] = (sum[c] / n) as u8;
            }
        }
    }
    out
}

/// Whether a picture is (nearly) one colour: black from a minimised, protected or GPU-only
/// window says nothing, and the tile shows the window's icon instead. Samples a 16x16 grid.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn one_colour(bgra: &[u8], w: usize, h: usize) -> bool {
    if w == 0 || h == 0 || bgra.len() < w * h * 4 {
        return true;
    }
    let at = |x: usize, y: usize| {
        let o = (y * w + x) * 4;
        [bgra[o], bgra[o + 1], bgra[o + 2]]
    };
    let first = at(0, 0);
    (0..16).all(|j| {
        (0..16).all(|i| {
            let p = at(i * (w - 1) / 15, j * (h - 1) / 15);
            (0..3).all(|c| p[c].abs_diff(first[c]) <= 6)
        })
    })
}

/// A tile's picture as a JPEG data URL, or None for one that says nothing (`one_colour`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn preview_url(bgra: &[u8], w: usize, h: usize) -> Option<String> {
    if one_colour(bgra, w, h) {
        return None;
    }
    let image = turbojpeg::Image {
        pixels: bgra,
        width: w,
        pitch: w * 4,
        height: h,
        format: turbojpeg::PixelFormat::BGRA,
    };
    let jpeg = turbojpeg::compress(image, 80, turbojpeg::Subsamp::Sub2x2).ok()?;
    Some(format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&*jpeg)
    ))
}

/// The pop-out viewer's window label (commands.rs `open_share_popout`).
pub const POPOUT_LABEL: &str = "screenshare-popout";

#[cfg(test)]
mod picker_tests {
    use super::*;

    #[test]
    fn a_tile_fits_its_box_and_keeps_the_aspect() {
        assert_eq!(preview_size(1920, 1080), (320, 180));
        assert_eq!(preview_size(2560, 1440), (320, 180));
        assert_eq!(preview_size(1080, 1920), (101, 180), "portrait");
        assert_eq!(preview_size(3440, 1440), (320, 134), "ultra-wide");
        assert_eq!(preview_size(200, 100), (200, 100), "never enlarged");
        assert_eq!(preview_size(0, 50), (1, 1));
    }

    #[test]
    fn a_smaller_picture_is_the_mean_of_what_it_covers() {
        // 4x2, a stride with padding: left half black, right half white
        let mut src = vec![9u8; 20 * 2];
        for y in 0..2 {
            for x in 0..4 {
                let v = if x < 2 { 0 } else { 255 };
                src[y * 20 + x * 4..y * 20 + x * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        assert_eq!(
            downscale_bgra(&src, 4, 2, 20, 2, 1),
            vec![0, 0, 0, 255, 255, 255, 255, 255]
        );
        // Everything into one pixel: grey
        assert_eq!(
            downscale_bgra(&src, 4, 2, 20, 1, 1),
            vec![127, 127, 127, 255]
        );
        assert_eq!(
            downscale_bgra(&src[..10], 4, 2, 20, 1, 1),
            vec![0; 4],
            "too short: blank"
        );
    }

    #[test]
    fn a_picture_of_one_colour_says_nothing() {
        let black = vec![0u8; 64 * 36 * 4];
        assert!(one_colour(&black, 64, 36));
        assert_eq!(preview_url(&black, 64, 36), None);
        let mut ramp = black.clone();
        for (i, p) in ramp.chunks_mut(4).enumerate() {
            p[1] = (i % 64 * 4) as u8;
        }
        assert!(!one_colour(&ramp, 64, 36));
        assert!(
            preview_url(&ramp, 64, 36).is_some_and(|u| u.starts_with("data:image/jpeg;base64,"))
        );
        // Noise of a few levels (a nearly black window) is still one colour
        let mut dim = black;
        dim[4 * 70] = 5;
        assert!(one_colour(&dim, 64, 36));
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod sound_tests {
    use super::*;
    use crate::network::tests::{voice_keys, Epoch, ROOM};
    use std::time::Duration;
    use voipc_crypto::MediaKeyRing;

    const MS: Duration = Duration::from_millis(1);

    /// Row 5.2: nothing is owed while the capture flows; once it has said nothing for 60 ms,
    /// one silence frame per 20 ms, and a stalled ticker restarts the clock instead of a burst.
    #[test]
    fn silence_frames_are_owed_on_the_shares_clock_only_while_the_capture_says_nothing() {
        let t0 = Instant::now();
        let mut fill = SilenceFill::new(t0);
        assert_eq!(fill.owed(t0 + 20 * MS), 0);
        assert_eq!(
            fill.owed(t0 + 59 * MS),
            0,
            "a capture 59 ms late is not a pause"
        );
        assert_eq!(fill.owed(t0 + 60 * MS), 3, "the pause's first 60 ms");
        assert_eq!(fill.owed(t0 + 70 * MS), 0);
        assert_eq!(fill.owed(t0 + 80 * MS), 1);
        assert_eq!(fill.owed(t0 + 140 * MS), 3);
        // Sound again: nothing owed until the next pause
        fill.heard(t0 + 150 * MS);
        assert_eq!(fill.owed(t0 + 200 * MS), 0);
        assert_eq!(fill.owed(t0 + 210 * MS), 3);
        // A ticker that stalled a second owes one frame, not fifty
        assert_eq!(fill.owed(t0 + 1_210 * MS), 1);
        assert_eq!(fill.owed(t0 + 1_230 * MS), 1);
    }

    /// Row 5.3 (op F9): a 5.1 capture is downmixed by its speakers' weights, the centre's
    /// dialogue at -3 dB rather than a sixth of itself.
    #[test]
    fn a_surround_capture_is_downmixed_by_its_speakers() {
        let (audio_tx, _audio_rx) = mpsc::channel(8);
        let mut share = AudioProcessor {
            encoder: Some(
                l4f_audio::encoder::Encoder::new_screen_audio(SCREEN_AUDIO_BITRATE).unwrap(),
            ),
            accumulator: Vec::new(),
            sequence: 0,
            session_id: 1,
            start_time: Instant::now(),
            audio_tx,
            active: Arc::new(AtomicBool::new(true)),
            audio_enabled: Arc::new(AtomicBool::new(true)),
            packet_count: Arc::default(),
            sample_rate: 48_000,
            channels: 6,
            media_key: Arc::default(),
            channel_id: Arc::new(AtomicU32::new(ROOM)),
            resampler: None,
            side_buf: Default::default(),
            out_channels: 1,
            viewers: Arc::new(AtomicU32::new(1)),
            silence: SilenceFill::new(Instant::now()),
            weights: downmix::side_weights(&downmix::windows_layout(6)),
            sound_loss_ms: Arc::default(),
            last_sent: None,
            filled_at: Instant::now(),
        };
        // 100 frames (under one Opus frame, so they stay in the accumulator): dialogue at 0.5
        let frames: Vec<u8> = (0..100)
            .flat_map(|_| [0.0f32, 0.0, 0.5, 0.9, 0.0, 0.0])
            .flat_map(f32::to_ne_bytes)
            .collect();
        share.process(&frames);
        assert_eq!(share.accumulator.len(), 100);
        let want = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
        assert!(share.accumulator.iter().all(|s| (s - want).abs() < 1e-6));
    }

    /// Row 5.3: towards a protocol-28 relay the share's sound goes out in stereo, 128 kbps
    /// constant (every packet one length), and a viewer's stereo decoder hears each side where
    /// it was: a 5.1 output's front left on the left, its centre on both at -3 dB. Towards an
    /// older relay, mono as before.
    #[test]
    fn towards_a_protocol_28_relay_the_shares_sound_is_stereo_and_keeps_its_sides() {
        assert_eq!(sound_channels(27), 1);
        assert_eq!(sound_channels(28), 2);
        let e1: Epoch = (1, rand::random(), rand::random());
        let ring: Arc<std::sync::Mutex<MediaKeyRing>> = Arc::default();
        assert!(ring
            .lock()
            .unwrap()
            .install_gk(&voice_keys(1, &[e1], &[1, 2]), ROOM));
        let (audio_tx, mut audio_rx) = mpsc::channel(256);
        let mut share = AudioProcessor {
            encoder: Some(sound_encoder(sound_channels(28)).unwrap()),
            accumulator: Vec::new(),
            sequence: 0,
            session_id: 1,
            start_time: Instant::now(),
            audio_tx,
            active: Arc::new(AtomicBool::new(true)),
            audio_enabled: Arc::new(AtomicBool::new(true)),
            packet_count: Arc::default(),
            sample_rate: 48_000,
            channels: 6,
            media_key: ring.clone(),
            channel_id: Arc::new(AtomicU32::new(ROOM)),
            resampler: None,
            side_buf: Default::default(),
            out_channels: sound_channels(28),
            viewers: Arc::new(AtomicU32::new(1)),
            silence: SilenceFill::new(Instant::now()),
            weights: downmix::side_weights(&downmix::windows_layout(6)),
            sound_loss_ms: Arc::default(),
            last_sent: None,
            filled_at: Instant::now(),
        };
        // 5.1 (FL FR FC LFE BL BR): a tone on the front left for 20 frames, then on the centre
        let tone = |n: usize, at: usize| -> Vec<u8> {
            (0..SCREEN_AUDIO_FRAME_SIZE)
                .flat_map(|i| {
                    let s = 0.3 * ((n * SCREEN_AUDIO_FRAME_SIZE + i) as f32 * 0.05).sin();
                    let mut frame = [0.0f32; 6];
                    frame[at] = s;
                    frame
                })
                .flat_map(f32::to_ne_bytes)
                .collect()
        };
        let mut dec = l4f_audio::decoder::Decoder::new_stereo().unwrap();
        let mut lengths = std::collections::BTreeSet::new();
        let mut heard =
            |share: &mut AudioProcessor, rx: &mut mpsc::Receiver<Vec<u8>>, at: usize| {
                let (mut l, mut r) = (0.0f64, 0.0f64);
                for n in 0..20 {
                    share.process(&tone(n, at));
                    while let Ok(bytes) = rx.try_recv() {
                        let p = ScreenShareAudioPacket::from_bytes(&bytes).unwrap();
                        let opus = crate::network::open_media(
                            &mut ring.lock().unwrap(),
                            ROOM,
                            0x15,
                            p.session_id,
                            p.stream_id,
                            p.key_id,
                            (p.sequence, 0),
                            &p.opus_data,
                        )
                        .unwrap()
                        .unwrap();
                        lengths.insert(opus.len());
                        let pcm = dec.decode(&opus).unwrap();
                        assert_eq!(pcm.len(), 2 * SCREEN_AUDIO_FRAME_SIZE);
                        if n >= 4 {
                            for pair in pcm.as_chunks::<2>().0 {
                                l += (pair[0] as f64).powi(2);
                                r += (pair[1] as f64).powi(2);
                            }
                        }
                    }
                }
                (l, r)
            };
        let (l, r) = heard(&mut share, &mut audio_rx, 0);
        assert!(
            l > 1.0 && 10.0 * (l / r.max(1e-12)).log10() > 30.0,
            "front left: {l} / {r}"
        );
        let (l, r) = heard(&mut share, &mut audio_rx, 2);
        assert!(
            l > 1.0 && (10.0 * (l / r).log10()).abs() < 0.5,
            "centre: {l} / {r}"
        );
        assert_eq!(
            lengths.into_iter().collect::<Vec<_>>(),
            vec![SCREEN_AUDIO_STEREO_BITRATE as usize * 20 / 1000 / 8],
            "one length: 320 bytes"
        );
    }

    /// Row 5.4: while a viewer reported loss lately (`SOUND_COPIES_MS`), each packet is followed by the
    /// previous one again, byte for byte (the same nonce and plaintext: a retransmission);
    /// once the report is older, one packet a frame as before.
    #[test]
    fn while_a_viewer_reports_loss_each_sound_packet_goes_out_again_one_frame_later() {
        assert!(!sound_copies(10_000, 0), "no report ever");
        assert!(sound_copies(10_000, 6_000));
        assert!(sound_copies(6_000 + SOUND_COPIES_MS - 1, 6_000));
        assert!(
            !sound_copies(6_000 + SOUND_COPIES_MS, 6_000),
            "the hold over"
        );

        let e1: Epoch = (1, rand::random(), rand::random());
        let ring: Arc<std::sync::Mutex<MediaKeyRing>> = Arc::default();
        assert!(ring
            .lock()
            .unwrap()
            .install_gk(&voice_keys(1, &[e1], &[1, 2]), ROOM));
        let (audio_tx, mut audio_rx) = mpsc::channel(64);
        let sound_loss_ms = Arc::new(AtomicU64::new(epoch_ms()));
        let mut share = AudioProcessor {
            encoder: Some(
                l4f_audio::encoder::Encoder::new_screen_audio(SCREEN_AUDIO_BITRATE).unwrap(),
            ),
            accumulator: Vec::new(),
            sequence: 0,
            session_id: 1,
            start_time: Instant::now(),
            audio_tx,
            active: Arc::new(AtomicBool::new(true)),
            audio_enabled: Arc::new(AtomicBool::new(true)),
            packet_count: Arc::default(),
            sample_rate: 48_000,
            channels: 1,
            media_key: ring,
            channel_id: Arc::new(AtomicU32::new(ROOM)),
            resampler: None,
            side_buf: Default::default(),
            out_channels: 1,
            viewers: Arc::new(AtomicU32::new(1)),
            silence: SilenceFill::new(Instant::now()),
            weights: Vec::new(),
            sound_loss_ms: sound_loss_ms.clone(),
            last_sent: None,
            filled_at: Instant::now(),
        };
        let tone: Vec<u8> = (0..SCREEN_AUDIO_FRAME_SIZE)
            .flat_map(|i| ((i as f32 / 8.0).sin() * 0.25).to_ne_bytes())
            .collect();
        let drain = |rx: &mut mpsc::Receiver<Vec<u8>>| {
            let mut out = Vec::new();
            while let Ok(p) = rx.try_recv() {
                out.push(p);
            }
            out
        };
        share.process(&tone);
        let first = drain(&mut audio_rx);
        assert_eq!(first.len(), 1, "nothing to repeat yet");
        share.process(&tone);
        let second = drain(&mut audio_rx);
        assert_eq!(second.len(), 2);
        assert_eq!(
            second[1], first[0],
            "the copy is the previous packet, byte for byte"
        );
        share.process(&tone);
        let third = drain(&mut audio_rx);
        assert_eq!(third.len(), 2);
        assert_eq!(third[1], second[0]);
        // The report ages past the hold: single packets again
        sound_loss_ms.store(epoch_ms() - SOUND_COPIES_MS - 1, Ordering::Relaxed);
        share.process(&tone);
        assert_eq!(drain(&mut audio_rx).len(), 1);
        share.process(&tone);
        assert_eq!(drain(&mut audio_rx).len(), 1);
    }

    /// Row 5.6: each sound frame is stamped at its first sample's capture on the share's clock:
    /// two frames handed over at once are 20 ms apart, the later one stamped before the hand-over.
    #[test]
    fn sound_frames_are_stamped_at_their_capture_on_the_shares_clock() {
        let t = Instant::now() + std::time::Duration::from_secs(1);
        let frame = std::time::Duration::from_millis(20);
        assert_eq!(first_sample_at(t, 960), t - frame);
        assert_eq!(first_sample_at(t, 1920), t - 2 * frame);

        let e1: Epoch = (1, rand::random(), rand::random());
        let ring: Arc<std::sync::Mutex<MediaKeyRing>> = Arc::default();
        assert!(ring
            .lock()
            .unwrap()
            .install_gk(&voice_keys(1, &[e1], &[1, 2]), ROOM));
        let (audio_tx, mut audio_rx) = mpsc::channel(8);
        let start_time = Instant::now() - std::time::Duration::from_secs(5);
        let mut share = AudioProcessor {
            encoder: Some(
                l4f_audio::encoder::Encoder::new_screen_audio(SCREEN_AUDIO_BITRATE).unwrap(),
            ),
            accumulator: Vec::new(),
            sequence: 0,
            session_id: 1,
            start_time,
            audio_tx,
            active: Arc::new(AtomicBool::new(true)),
            audio_enabled: Arc::new(AtomicBool::new(true)),
            packet_count: Arc::default(),
            sample_rate: 48_000,
            channels: 1,
            media_key: ring,
            channel_id: Arc::new(AtomicU32::new(ROOM)),
            resampler: None,
            side_buf: Default::default(),
            out_channels: 1,
            viewers: Arc::new(AtomicU32::new(1)),
            silence: SilenceFill::new(Instant::now()),
            weights: Vec::new(),
            sound_loss_ms: Arc::default(),
            last_sent: None,
            filled_at: start_time,
        };
        // Two frames in one hand-over (a WASAPI or PipeWire quantum can carry that much)
        let two: Vec<u8> = (0..2 * SCREEN_AUDIO_FRAME_SIZE)
            .flat_map(|i| ((i as f32 / 8.0).sin() * 0.25).to_ne_bytes())
            .collect();
        share.process(&two);
        let handed = start_time.elapsed().as_millis() as i64;
        let stamps: Vec<i64> = std::iter::from_fn(|| audio_rx.try_recv().ok())
            .map(|p| ScreenShareAudioPacket::from_bytes(&p).unwrap().timestamp as i64)
            .collect();
        assert_eq!(stamps.len(), 2);
        assert!((19..=21).contains(&(stamps[1] - stamps[0])), "{stamps:?}");
        assert!(
            (handed - 41..=handed - 19).contains(&stamps[1]),
            "the second frame's first sample was captured 20 ms before the hand-over: {stamps:?}, {handed}"
        );
    }

    /// Row 5.2: a pause in the captured sound goes out as sealed silence frames, one per 20 ms,
    /// the sequence going on; with no viewer, nothing.
    #[test]
    fn a_pause_in_the_capture_goes_out_as_silence_frames() {
        let e1: Epoch = (1, rand::random(), rand::random());
        let ring: Arc<std::sync::Mutex<MediaKeyRing>> = Arc::default();
        assert!(ring
            .lock()
            .unwrap()
            .install_gk(&voice_keys(1, &[e1], &[1, 2]), ROOM));
        let (audio_tx, mut audio_rx) = mpsc::channel(64);
        let viewers = Arc::new(AtomicU32::new(1));
        let mut share = AudioProcessor {
            encoder: Some(
                l4f_audio::encoder::Encoder::new_screen_audio(SCREEN_AUDIO_BITRATE).unwrap(),
            ),
            accumulator: Vec::new(),
            sequence: 0,
            session_id: 1,
            start_time: Instant::now(),
            audio_tx,
            active: Arc::new(AtomicBool::new(true)),
            audio_enabled: Arc::new(AtomicBool::new(true)),
            packet_count: Arc::default(),
            sample_rate: 48_000,
            channels: 1,
            media_key: ring,
            channel_id: Arc::new(AtomicU32::new(ROOM)),
            resampler: None,
            side_buf: Default::default(),
            out_channels: 1,
            viewers: viewers.clone(),
            silence: SilenceFill::new(Instant::now()),
            weights: Vec::new(),
            sound_loss_ms: Arc::default(),
            last_sent: None,
            filled_at: Instant::now(),
        };
        let tone: Vec<u8> = (0..SCREEN_AUDIO_FRAME_SIZE)
            .flat_map(|i| ((i as f32 / 8.0).sin() * 0.25).to_ne_bytes())
            .collect();
        let sent = |rx: &mut mpsc::Receiver<Vec<u8>>| {
            let mut seqs = Vec::new();
            while let Ok(p) = rx.try_recv() {
                let p = ScreenShareAudioPacket::from_bytes(&p).unwrap();
                assert!(p.encrypted);
                seqs.push(p.sequence);
            }
            seqs
        };

        share.process(&tone);
        let t0 = Instant::now();
        let first = sent(&mut audio_rx);
        assert_eq!(first.len(), 1);
        share.tick(t0 + 20 * MS);
        assert!(
            sent(&mut audio_rx).is_empty(),
            "the capture is not late yet"
        );
        share.tick(t0 + 60 * MS);
        let pause = sent(&mut audio_rx);
        assert_eq!(pause.len(), 3, "60 ms of pause, three silence frames");
        // The sequence goes on (a process-wide counter, so other shares' frames may sit between)
        assert!(pause.windows(2).all(|w| w[1] > w[0]) && pause[0] > first[0]);
        share.tick(t0 + 80 * MS);
        assert_eq!(sent(&mut audio_rx).len(), 1);
        // Nobody watching: no silence either
        viewers.store(0, Ordering::Relaxed);
        share.tick(t0 + 200 * MS);
        assert!(sent(&mut audio_rx).is_empty());
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod group_key_tests {
    use super::*;
    use crate::network::tests::{voice_keys, Epoch, ROOM};
    use voipc_crypto::MediaKeyRing;

    /// Whether a screen-audio packet opens under `ring`, read as the datagram receiver
    /// reads one (`ScreenShareAudioPacket::from_bytes`, then `open_media`).
    fn opens(ring: &std::sync::Mutex<MediaKeyRing>, bytes: &[u8]) -> bool {
        let p = ScreenShareAudioPacket::from_bytes(bytes).unwrap();
        let opened = crate::network::open_media(
            &mut ring.lock().unwrap(),
            ROOM,
            0x15,
            p.session_id,
            p.stream_id,
            p.key_id,
            (p.sequence, 0),
            &p.opus_data,
        );
        p.encrypted && opened.is_some_and(|o| o.is_ok())
    }

    /// Plan part 5: a share's audio goes under its sharer's own key from the room's epoch
    /// key, with no change to the share's send site (`current()`, the ring's stream). Every
    /// member the roster seats opens it; after a leave the share goes on under the next
    /// epoch, which the leaver cannot open.
    #[test]
    fn under_the_group_key_a_shares_audio_opens_for_the_room_and_not_for_a_leaver() {
        let e1: Epoch = (1, rand::random(), rand::random());
        let e2: Epoch = (2, rand::random(), rand::random());
        let rings: Vec<Arc<std::sync::Mutex<MediaKeyRing>>> =
            (0..3).map(|_| Arc::default()).collect();
        let take = |sid: u32, epochs: &[Epoch], roster: &[u32]| {
            let keys = voice_keys(sid, epochs, roster);
            let ring = &rings[sid as usize - 1];
            assert!(ring.lock().unwrap().install_gk(&keys, ROOM));
        };
        for sid in 1..=3 {
            take(sid, &[e1], &[1, 2, 3]);
        }
        let (audio_tx, mut audio_rx) = mpsc::channel(8);
        let mut share = AudioProcessor {
            encoder: Some(
                l4f_audio::encoder::Encoder::new_screen_audio(SCREEN_AUDIO_BITRATE).unwrap(),
            ),
            accumulator: Vec::new(),
            sequence: 0,
            session_id: 1,
            start_time: Instant::now(),
            audio_tx,
            active: Arc::new(AtomicBool::new(true)),
            audio_enabled: Arc::new(AtomicBool::new(true)),
            packet_count: Arc::default(),
            sample_rate: 48_000,
            channels: 1,
            media_key: rings[0].clone(),
            channel_id: Arc::new(AtomicU32::new(ROOM)),
            resampler: None,
            side_buf: Default::default(),
            out_channels: 1,
            viewers: Arc::new(AtomicU32::new(2)),
            silence: SilenceFill::new(Instant::now()),
            weights: Vec::new(),
            sound_loss_ms: Arc::default(),
            last_sent: None,
            filled_at: Instant::now(),
        };
        let tone: Vec<u8> = (0..SCREEN_AUDIO_FRAME_SIZE)
            .flat_map(|i| ((i as f32 / 8.0).sin() * 0.25).to_ne_bytes())
            .collect();

        share.process(&tone);
        let first = audio_rx.try_recv().unwrap();
        assert!(opens(&rings[1], &first) && opens(&rings[2], &first));

        // Member 3 leaves: the opening's epoch reaches the sharer and member 2 only
        take(1, &[e1, e2], &[1, 2]);
        take(2, &[e1, e2], &[1, 2]);
        share.process(&tone);
        let next = audio_rx.try_recv().unwrap();
        assert_eq!(ScreenShareAudioPacket::from_bytes(&next).unwrap().key_id, 2);
        assert!(opens(&rings[1], &next), "the room hears the share go on");
        assert!(!opens(&rings[2], &next), "the leaver does not");
    }
}
