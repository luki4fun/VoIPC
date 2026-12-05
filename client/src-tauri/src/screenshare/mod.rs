//! Our screen share on the desktop around its frame path (the `voipc-share` crate): capture
//! (PipeWire, WGC), the sharer's preview and share sound, and a watched share's frame on screen.
#[cfg(not(target_os = "android"))]
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
// What the page asks of our share (its Tauri commands)
pub(crate) mod control;
// The sharer's own preview
#[cfg(not(target_os = "android"))]
mod preview;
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
pub(crate) struct VideoTx(pub mpsc::Sender<Vec<u8>>);

#[cfg(not(target_os = "android"))]
impl voipc_share::sender::VideoSink for VideoTx {
    fn capacity(&self) -> usize {
        self.0.capacity()
    }

    fn try_send(&self, packet: Vec<u8>) -> Result<(), voipc_share::sender::Refused> {
        use voipc_share::sender::Refused;
        self.0.try_send(packet).map_err(|e| match e {
            mpsc::error::TrySendError::Full(packet) => Refused::Full(packet),
            mpsc::error::TrySendError::Closed(_) => Refused::Closed,
        })
    }
}

// ── Platform-specific capture backends ───────────────────────────────────

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{
    enumerate_displays, enumerate_windows, share_session, spawn_capture_task, x11_parent,
    CaptureSession,
};

#[cfg(target_os = "windows")]
mod windows;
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
    /// Device-rate → 48kHz resampler, lazily built when `sample_rate` isn't
    /// 48kHz (WASAPI loopback runs at the output device's rate). Keyed by the
    /// rate it was built for so a renegotiation rebuilds it.
    pub resampler: Option<(u32, l4f_audio::resample::Resampler)>,
    /// Scratch for the downmixed mono chunk before resampling.
    pub mono_buf: Vec<f32>,
    /// People watching; with none, capture runs for the video preview only
    /// and no screen audio is sent.
    pub viewers: Arc<AtomicU32>,
}

#[cfg(not(target_os = "android"))]
impl AudioProcessor {
    /// Process raw f32 audio bytes: downmix to mono, accumulate, Opus-encode, send.
    pub fn process(&mut self, raw_data: &[u8]) {
        if !self.audio_enabled.load(Ordering::Relaxed) || self.viewers.load(Ordering::Relaxed) == 0
        {
            self.accumulator.clear();
            return;
        }

        let encoder = match self.encoder.as_mut() {
            Some(e) => e,
            None => return,
        };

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
        let rate = self.sample_rate;
        if rate != 0 && rate != 48_000 {
            // Device delivers at its own rate (WASAPI loopback especially);
            // Opus frames must be 48kHz — downmix, then resample into the
            // accumulator. Without this the audio plays pitch-shifted.
            self.mono_buf.clear();
            for i in 0..frame_count {
                let mut sum = 0.0f32;
                for ch in 0..channels {
                    sum += sample(i * channels + ch);
                }
                self.mono_buf.push(sum / channels as f32);
            }
            if self.resampler.as_ref().is_none_or(|(r, _)| *r != rate) {
                self.resampler = Some((rate, l4f_audio::resample::Resampler::new(rate, 48_000)));
            }
            let (_, resampler) = self.resampler.as_mut().expect("just set");
            resampler.process(&self.mono_buf, &mut self.accumulator);
        } else {
            for i in 0..frame_count {
                let mut sum = 0.0f32;
                for ch in 0..channels {
                    sum += sample(i * channels + ch);
                }
                self.accumulator.push(sum / channels as f32);
            }
        }

        while self.accumulator.len() >= SCREEN_AUDIO_FRAME_SIZE {
            let frame: Vec<f32> = self.accumulator.drain(..SCREEN_AUDIO_FRAME_SIZE).collect();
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

            let timestamp = self.start_time.elapsed().as_millis() as u32;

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

            match self.audio_tx.try_send(packet.to_bytes()) {
                Ok(()) => {
                    self.packet_count.fetch_add(1, Ordering::Relaxed);
                }
                Err(mpsc::error::TrySendError::Full(_)) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.active.store(false, Ordering::Relaxed);
                    return;
                }
            }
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
/// YCbCr: only the frame shown pays for that conversion.
pub fn render_frame(
    frame: &mut l4f_video::decoder::DecodedFrame,
    app_handle: &tauri::AppHandle,
    buffers: &mut FrameDecodeBuffers,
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
        &SharedFrame { url, seq, at_ms },
    );
    crate::view_timing::rendered(
        converted - started,
        compressed - converted,
        compressed.elapsed(),
    );
}

/// A shown frame as the WebView gets it: the picture, its number, and the wall-clock ms
/// it went out at, for `report_view_timing`.
#[derive(serde::Serialize)]
struct SharedFrame {
    url: String,
    seq: u64,
    at_ms: u64,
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
            mono_buf: Vec::new(),
            viewers: Arc::new(AtomicU32::new(2)),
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
