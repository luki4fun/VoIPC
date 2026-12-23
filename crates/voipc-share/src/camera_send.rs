//! Our camera's frame path (1.17), without Tauri, sockets or the device: a captured picture in
//! the device's own YUV made into sealed camera frames for the sink, at the face ladder's rung.
//! The browser's `web/backend/camera.ts` does the same with WebCodecs; the rules both follow are
//! `camera.rs` (`camera-rules.ts` on the page).
//!
//! A picture is converted straight from the device's YUV to the encoder's (no RGB round trip),
//! a full-range one compressed to limited range on the way, which is what l4f-video tags every
//! stream as. It is encoded by the software encoder (640x360 is cheap, and a camera then never
//! opens or closes a hardware session beside the share's, camera-c0 "NVIDIA"), sealed on the
//! camera's packet types (0x16/0x17, its own nonce domain) under a frame counter of its own, and
//! handed over whole, only when the sink has room: a camera yields to the share (rule 6).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use ffmpeg_next::software::scaling;
use ffmpeg_next::util::frame::video::Video;
use l4f_video::convert::Pixel;
use l4f_video::encoder::EncodedFrame;
use tracing::{info, warn};
use voipc_protocol::types::VideoCodec;
use voipc_protocol::video::{
    fragment_frame, VideoPacket, VideoPacketType, MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE,
    MAX_FRAGMENTS_PER_FRAME,
};

use crate::camera::{self, Rung, PAUSED, YIELDS_FOR_TROUBLE};
use crate::codec::{coder_for, ShareEncoder};

#[cfg(test)]
mod tests;

/// The camera's frame ids feed the AES-GCM nonce under the channel's media key, which outlives a
/// camera turned off and on: process-wide and never restarting, as the share's
/// (`sender::SHARE_FRAME_ID`). Its packet types are its own nonce domain, so the two counters
/// may meet the same numbers.
static CAMERA_FRAME_ID: AtomicU32 = AtomicU32::new(0);

/// How a device hands its picture over, rows packed tight (no stride padding): the camera's
/// usual YUV, and 32-bit RGB for a test source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraPixels {
    /// Packed 4:2:2, Y0 U Y1 V (YUY2): most USB cameras.
    Yuyv,
    /// 4:2:0, a Y plane then interleaved UV: Media Foundation's own, and some cameras.
    Nv12,
    /// 4:2:0, three planes.
    I420,
    /// 32-bit blue, green, red, unused.
    Bgrx,
    /// 32-bit red, green, blue, unused.
    Rgbx,
}

impl CameraPixels {
    /// The bytes a tight picture of `width` x `height` takes.
    pub fn len(self, width: u32, height: u32) -> usize {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        match self {
            Self::Yuyv => 2 * cw * 2 * h,
            Self::Nv12 => w * h + 2 * cw * ch,
            Self::I420 => w * h + 2 * cw * ch,
            Self::Bgrx | Self::Rgbx => 4 * w * h,
        }
    }

    fn ffmpeg(self) -> Pixel {
        match self {
            Self::Yuyv => Pixel::YUYV422,
            Self::Nv12 => Pixel::NV12,
            Self::I420 => Pixel::YUV420P,
            Self::Bgrx => Pixel::BGRZ,
            Self::Rgbx => Pixel::RGBZ,
        }
    }

    /// Each plane's bytes per row and rows, packed tight.
    fn planes(self, width: u32, height: u32) -> Vec<(usize, usize)> {
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        match self {
            Self::Yuyv => vec![(2 * 2 * cw, h)],
            Self::Nv12 => vec![(w, h), (2 * cw, ch)],
            Self::I420 => vec![(w, h), (cw, ch), (cw, ch)],
            Self::Bgrx | Self::Rgbx => vec![(4 * w, h)],
        }
    }

    fn is_yuv(self) -> bool {
        matches!(self, Self::Yuyv | Self::Nv12 | Self::I420)
    }
}

/// One picture from the camera, handed from its capture thread to the camera's thread.
pub struct CameraFrame {
    /// The picture, packed tight as `pixels` says.
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub pixels: CameraPixels,
    /// Its YUV spans 0-255 (JPEG range) rather than 16-235: what the device said.
    pub full_range: bool,
    /// When it was captured: its stamp on the camera's clock.
    pub at: Instant,
}

/// Where the camera's sealed frames go: the connection's camera lane in the app.
pub trait CameraSink {
    /// Whether one more frame of ours may go now, with at most `cap` of them on their way: none
    /// while the share has frames waiting to go out, nor while the link shows a queue (rule 6).
    fn room(&self, cap: usize) -> bool;
    /// The least round trip the link showed, in ms; None before it showed one.
    fn least_rtt_ms(&self) -> Option<u64>;
    /// Hand a whole frame over, its sealed fragments in order; false when it did not go.
    fn send(&self, fragments: Vec<Vec<u8>>) -> bool;
}

/// What the camera's encoder is: one of the share's kind ([`ShareEncoder`]), opened as the
/// camera opens it.
pub trait CameraEncoder: ShareEncoder {
    /// Opens one for a camera; a stand-in may open as it opens for a share.
    fn open_camera(
        codec: VideoCodec,
        width: u32,
        height: u32,
        kbps: u32,
        fps: u32,
    ) -> anyhow::Result<Self> {
        Self::open(codec, width, height, kbps, fps)
    }
}

impl CameraEncoder for l4f_video::encoder::Encoder {
    /// The software encoder by name: a face at 640x360 costs a few percent of one core, and no
    /// hardware session opens or closes beside the share's (camera-c0, NVIDIA).
    fn open_camera(
        codec: VideoCodec,
        width: u32,
        height: u32,
        kbps: u32,
        fps: u32,
    ) -> anyhow::Result<Self> {
        let software = match codec {
            VideoCodec::H265 => "libx265",
            _ => "libx264",
        };
        Self::new(coder_for(codec)?, width, height, kbps, fps, Some(software))
    }
}

/// What the camera's sender is told from outside its thread, by the control reader: a viewer's
/// key ask, and trouble in the relay's link counts (`CameraLinkSummary`). Our own uplink found
/// queued reaches the ladder as yields instead ([`CameraSink::room`] said no: five in a second
/// step it down), the native twin of the page's `uplinkQueuedAt` (cam-b review F9).
#[derive(Default)]
pub struct CameraSignals {
    /// A viewer asked for a keyframe (`CameraKeyframeRequested`).
    pub key_asked: AtomicBool,
    /// The last trouble seen outside the sender: when (epoch ms), and what it was, for the log
    /// line of the step it causes.
    trouble: Mutex<Option<(u64, String)>>,
}

impl CameraSignals {
    /// Trouble at `now_ms`: the ladder steps down (at most once per its hold).
    pub fn trouble(&self, now_ms: u64, why: String) {
        *self.trouble.lock().unwrap_or_else(PoisonError::into_inner) = Some((now_ms, why));
    }

    /// The last trouble, if any.
    pub fn last_trouble(&self) -> Option<(u64, String)> {
        self.trouble
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// What the camera sent, for its stats (`get_camera_stats`).
#[derive(Default)]
pub struct CameraCounts {
    pub frames_sent: AtomicU32,
    pub bytes_sent: AtomicU64,
    pub yields: AtomicU32,
    /// The face ladder's level now.
    pub level: AtomicU32,
    /// The size the encoder is open at, width << 16 | height; 0 with none open.
    pub size: AtomicU32,
}

/// When a frame stamped `ts_us` goes, the next due at `due_us` with frames `interval_us` apart
/// (`paceFrame` on the page): at once when it is at most a quarter interval early (or the clock
/// jumped back over a second), as the next due; else skipped (None).
fn pace(due_us: Option<i64>, ts_us: i64, interval_us: i64) -> Option<i64> {
    let Some(due) = due_us else {
        return Some(ts_us);
    };
    if due - ts_us > 1_000_000 {
        return Some(ts_us);
    }
    if ts_us + interval_us / 4 < due {
        return None;
    }
    Some((due + interval_us).max(ts_us))
}

/// 16 + 219/255 of a full-range luma, 128 + 224/255 of a chroma's swing: limited range.
fn limited_tables() -> ([u8; 256], [u8; 256]) {
    let mut luma = [0u8; 256];
    let mut chroma = [0u8; 256];
    for v in 0..256i32 {
        luma[v as usize] = (16 + (v * 219 + 127) / 255) as u8;
        let c = v - 128;
        let scaled = (c * 224 + if c < 0 { -127 } else { 127 }) / 255;
        chroma[v as usize] = (128 + scaled).clamp(16, 240) as u8;
    }
    (luma, chroma)
}

/// Whether `format` is one of the encoder's YUV layouts (else the preview's RGB).
fn is_encoder_yuv(format: Pixel) -> bool {
    matches!(format, Pixel::YUV420P | Pixel::NV12)
}

/// The device's picture to another layout and size in one pass of FFmpeg's scaler: the
/// encoder's YUV, a full-range picture compressed to limited range after it; or RGB for our own
/// preview, the scaler told the picture's range.
pub struct CameraConverter {
    scaler: scaling::Context,
    input: Video,
    output: Video,
    src: (u32, u32),
    pixels: CameraPixels,
    full_range: bool,
    dst: (u32, u32),
    out_format: Pixel,
    tables: ([u8; 256], [u8; 256]),
}

// SAFETY: as l4f-video's FrameConverter: used from the camera's one thread only.
unsafe impl Send for CameraConverter {}

/// Tells the scaler its source spans the full range (JPEG's), for an RGB output.
fn source_full_range(scaler: &mut scaling::Context) {
    use ffmpeg_next::ffi::{sws_getColorspaceDetails, sws_setColorspaceDetails};
    // SAFETY: the context is valid for the scaler's life; get fills every pointer it is given,
    // and set takes back the tables get handed out, as FFmpeg documents
    unsafe {
        let ctx = scaler.as_mut_ptr();
        let mut inv_table: *mut std::ffi::c_int = std::ptr::null_mut();
        let mut table: *mut std::ffi::c_int = std::ptr::null_mut();
        let (mut src_range, mut dst_range) = (0, 0);
        let (mut brightness, mut contrast, mut saturation) = (0, 0, 0);
        if sws_getColorspaceDetails(
            ctx,
            &mut inv_table,
            &mut src_range,
            &mut table,
            &mut dst_range,
            &mut brightness,
            &mut contrast,
            &mut saturation,
        ) >= 0
        {
            sws_setColorspaceDetails(
                ctx, inv_table, 1, table, dst_range, brightness, contrast, saturation,
            );
        }
    }
}

impl CameraConverter {
    /// A converter of `pixels` pictures of `src` to `out_format` at `dst`; `full_range`: the
    /// pictures span 0-255.
    pub fn new(
        pixels: CameraPixels,
        full_range: bool,
        src: (u32, u32),
        dst: (u32, u32),
        out_format: Pixel,
    ) -> anyhow::Result<Self> {
        let flags = if src == dst {
            scaling::Flags::AREA
        } else {
            scaling::Flags::BICUBIC
        };
        let mut scaler = scaling::Context::get(
            pixels.ffmpeg(),
            src.0,
            src.1,
            out_format,
            dst.0,
            dst.1,
            flags,
        )?;
        if full_range && pixels.is_yuv() && !is_encoder_yuv(out_format) {
            source_full_range(&mut scaler);
        }
        Ok(CameraConverter {
            scaler,
            input: Video::new(pixels.ffmpeg(), src.0, src.1),
            output: Video::new(out_format, dst.0, dst.1),
            src,
            pixels,
            full_range,
            dst,
            out_format,
            tables: limited_tables(),
        })
    }

    /// Whether it converts `frame` to `out_format` at `dst`.
    pub fn fits(&self, frame: &CameraFrame, dst: (u32, u32), out_format: Pixel) -> bool {
        self.src == (frame.width, frame.height)
            && self.pixels == frame.pixels
            && self.full_range == frame.full_range
            && self.dst == dst
            && self.out_format == out_format
    }

    /// `frame` converted: the output picture, valid until the next call.
    pub fn convert(&mut self, frame: &CameraFrame) -> anyhow::Result<&mut Video> {
        let need = frame.pixels.len(frame.width, frame.height);
        anyhow::ensure!(
            frame.data.len() >= need,
            "camera picture too short ({} < {need})",
            frame.data.len()
        );
        let mut at = 0;
        for (plane, (row, rows)) in frame
            .pixels
            .planes(frame.width, frame.height)
            .into_iter()
            .enumerate()
        {
            let stride = self.input.stride(plane);
            let dst = self.input.data_mut(plane);
            for r in 0..rows {
                dst[r * stride..r * stride + row]
                    .copy_from_slice(&frame.data[at + r * row..at + (r + 1) * row]);
            }
            at += row * rows;
        }
        self.scaler.run(&self.input, &mut self.output)?;
        if frame.full_range && frame.pixels.is_yuv() && is_encoder_yuv(self.out_format) {
            let (luma, chroma) = &self.tables;
            for (plane, table) in [luma, chroma, chroma].into_iter().enumerate() {
                if plane >= self.output.planes() {
                    break;
                }
                for v in self.output.data_mut(plane) {
                    *v = table[*v as usize];
                }
            }
        }
        Ok(&mut self.output)
    }
}

/// Our camera's sender: the face ladder, the keys, and each picture made into sealed frames for
/// the sink. Runs on the camera's own thread; its time is epoch ms (`ladder::epoch_ms` in the
/// app), which the outside signals are stamped with too.
pub struct CameraSender<S, E = l4f_video::encoder::Encoder> {
    sink: S,
    codec: VideoCodec,
    session_id: u32,
    media_key: Arc<Mutex<voipc_crypto::MediaKeyRing>>,
    channel_id: Arc<AtomicU32>,
    signals: Arc<CameraSignals>,
    counts: Arc<CameraCounts>,
    encoder: Option<E>,
    converter: Option<CameraConverter>,
    /// The size and level the encoder is open at.
    enc_size: (u32, u32),
    enc_level: usize,
    level: usize,
    level_changed_ms: u64,
    /// Our own trouble: frames that had to yield, enough of them in a second.
    own_trouble_ms: Option<u64>,
    yield_times: std::collections::VecDeque<u64>,
    last_key_ms: Option<u64>,
    last_forced_ms: Option<u64>,
    drop_deltas_until_key: bool,
    /// The next frame due, µs on the camera's clock; the first frame encoded sets its origin.
    due_us: Option<i64>,
    origin: Option<Instant>,
    /// Encodes failed in a row, with no frame out in between.
    failures: u32,
}

/// Encoder failures in a row, with no frame out between them, before the camera gives up
/// (`MAX_ENCODER_FAILURES` on the page).
pub const MAX_ENCODER_FAILURES: u32 = 3;

impl<S: CameraSink, E: CameraEncoder> CameraSender<S, E> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        sink: S,
        codec: VideoCodec,
        session_id: u32,
        media_key: Arc<Mutex<voipc_crypto::MediaKeyRing>>,
        channel_id: Arc<AtomicU32>,
        signals: Arc<CameraSignals>,
        counts: Arc<CameraCounts>,
        now_ms: u64,
    ) -> Self {
        // A new device's sender starts at the top rung: the level the stats show is its own
        // from here (the one writer of `counts.level`), whatever an earlier device's left there
        counts.level.store(0, Ordering::Relaxed);
        CameraSender {
            sink,
            codec,
            session_id,
            media_key,
            channel_id,
            signals,
            counts,
            encoder: None,
            converter: None,
            enc_size: (0, 0),
            enc_level: 0,
            level: 0,
            level_changed_ms: now_ms,
            own_trouble_ms: None,
            yield_times: Default::default(),
            last_key_ms: None,
            last_forced_ms: None,
            drop_deltas_until_key: false,
            due_us: None,
            origin: None,
            failures: 0,
        }
    }

    /// The face ladder's level now ([`PAUSED`]: "paused: weak link").
    pub fn level(&self) -> usize {
        self.level
    }

    /// Whether its encoder failed [`MAX_ENCODER_FAILURES`] times in a row: the camera goes off.
    pub fn failed(&self) -> bool {
        self.failures >= MAX_ENCODER_FAILURES
    }

    /// Someone watches again (the first viewer, `CameraViewerCount` > 0): the encode starts
    /// fresh, on a keyframe (`startEncoding` on the page).
    pub fn watch_started(&mut self) {
        self.encoder = None;
        self.converter = None;
        self.due_us = None;
        self.origin = None;
        self.last_key_ms = None;
        self.last_forced_ms = None;
        self.drop_deltas_until_key = false;
        self.yield_times.clear();
        self.failures = 0;
        self.counts.size.store(0, Ordering::Relaxed);
    }

    /// Nobody watches: nothing is encoded, the encoder closes (`stopEncoding`).
    pub fn watch_ended(&mut self) {
        self.encoder = None;
        self.converter = None;
        self.counts.size.store(0, Ordering::Relaxed);
    }

    /// One picture while someone watches, at `now_ms`: the ladder stepped, paced to the rung's
    /// rate, encoded and sent, or yielded. Whether the level changed.
    pub fn process(&mut self, frame: &CameraFrame, now_ms: u64) -> bool {
        let stepped = self.adapt(now_ms);
        let Some(rung) = camera::rung(self.level) else {
            return stepped; // paused: weak link
        };
        let origin = *self.origin.get_or_insert(frame.at);
        let ts_us = frame.at.saturating_duration_since(origin).as_micros() as i64;
        let Some(due) = pace(self.due_us, ts_us, 1_000_000 / i64::from(rung.fps)) else {
            return stepped;
        };
        self.due_us = Some(due);
        self.encode(frame, rung, ts_us, now_ms);
        stepped
    }

    /// The face ladder: trouble steps it down, quiet climbs it (`camera::next_level`).
    fn adapt(&mut self, now_ms: u64) -> bool {
        let own = self
            .own_trouble_ms
            .map(|at| (at, "our frames had to yield".to_string()));
        let trouble = [own, self.signals.last_trouble()]
            .into_iter()
            .flatten()
            .max_by_key(|&(at, _)| at);
        let since_change = now_ms.saturating_sub(self.level_changed_ms);
        let next = camera::next_level(
            self.level,
            trouble.as_ref().map(|&(at, _)| now_ms.saturating_sub(at)),
            since_change,
        );
        if next == self.level {
            return false;
        }
        let why = match trouble {
            Some((_, why)) if next > self.level => why,
            _ => "quiet".to_string(),
        };
        match camera::rung(next) {
            Some(r) => info!(
                level = next,
                why,
                width = r.width,
                height = r.height,
                fps = r.fps,
                kbps = r.kbps,
                "camera level changed"
            ),
            None => info!(why, "camera paused: weak link"),
        }
        self.level = next;
        self.level_changed_ms = now_ms;
        self.counts.level.store(next as u32, Ordering::Relaxed);
        if next >= PAUSED {
            self.encoder = None;
            self.counts.size.store(0, Ordering::Relaxed);
        }
        true
    }

    fn encode(&mut self, frame: &CameraFrame, rung: Rung, ts_us: i64, now_ms: u64) {
        // No media key: nothing could be sent, so nothing is encoded
        if self
            .media_key
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current()
            .is_none()
        {
            return;
        }
        let size = camera::size((frame.width, frame.height), self.level);
        if self.encoder.is_none() || size != self.enc_size || self.enc_level != self.level {
            self.encoder = None;
            match E::open_camera(self.codec, size.0, size.1, rung.kbps, rung.fps) {
                Ok(encoder) => {
                    info!(
                        width = size.0,
                        height = size.1,
                        kbps = rung.kbps,
                        fps = rung.fps,
                        "camera encoder opened"
                    );
                    self.encoder = Some(encoder);
                    self.enc_size = size;
                    self.enc_level = self.level;
                    // A fresh encoder starts on a keyframe
                    self.last_key_ms = None;
                    self.counts
                        .size
                        .store(size.0 << 16 | size.1, Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("no camera encoder opened: {e}");
                    self.failures += 1;
                    return;
                }
            }
        }
        // The camera yields (rule 6): to the share's frames waiting, to a queue the link
        // shows, and to its own frames on their way past what the round trip holds. Before the
        // encode, so no delta is lost after it
        let cap = camera::in_flight_cap(rung.fps, self.sink.least_rtt_ms());
        if !self.sink.room(cap) {
            self.yielded(now_ms);
            return;
        }
        let asked = self.signals.key_asked.load(Ordering::Relaxed) || self.drop_deltas_until_key;
        let key = camera::wants_key(
            asked,
            self.last_key_ms.map(|t| now_ms.saturating_sub(t)),
            self.last_forced_ms.map(|t| now_ms.saturating_sub(t)),
        );
        let Some(encoder) = self.encoder.as_mut() else {
            return;
        };
        let out_format = encoder.pixel_format();
        if !self
            .converter
            .as_ref()
            .is_some_and(|c| c.fits(frame, size, out_format))
        {
            self.converter = match CameraConverter::new(
                frame.pixels,
                frame.full_range,
                (frame.width, frame.height),
                size,
                out_format,
            ) {
                Ok(c) => Some(c),
                Err(e) => {
                    warn!("camera converter: {e}");
                    self.failures += 1;
                    return;
                }
            };
        }
        let converter = self.converter.as_mut().expect("just made");
        let picture = match converter.convert(frame) {
            Ok(p) => p,
            Err(e) => {
                warn!("camera convert: {e}");
                self.converter = None;
                return;
            }
        };
        let packets = match encoder.encode_video_frame(picture, key) {
            Ok(p) => p,
            Err(e) => {
                warn!("camera encode: {e}");
                self.failures += 1;
                self.encoder = None;
                return;
            }
        };
        if key {
            self.signals.key_asked.store(false, Ordering::Relaxed);
            self.last_forced_ms = Some(now_ms);
        }
        let timestamp = (ts_us / 1000).max(0) as u32;
        for packet in packets {
            self.send(packet, timestamp, now_ms);
        }
    }

    /// One encoded frame: sealed on 0x16/0x17 and sent, or dropped with the deltas after it.
    fn send(&mut self, frame: EncodedFrame, timestamp: u32, now_ms: u64) {
        self.failures = 0;
        let key = frame.is_keyframe;
        if self.drop_deltas_until_key && !key {
            return;
        }
        let Some(fragments) = self.seal(&frame.data, key, timestamp) else {
            self.dropped(now_ms);
            return;
        };
        let bytes: usize = fragments.iter().map(Vec::len).sum();
        if !self.sink.send(fragments) {
            self.dropped(now_ms);
            return;
        }
        if key {
            self.last_key_ms = Some(now_ms);
            self.drop_deltas_until_key = false;
        }
        self.counts.frames_sent.fetch_add(1, Ordering::Relaxed);
        self.counts
            .bytes_sent
            .fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// A frame's fragments, each sealed under the channel's key on the camera's packet type and
    /// a fresh camera frame id. None: no key (never plaintext), or more than the wire carries.
    fn seal(&self, data: &[u8], key_frame: bool, timestamp: u32) -> Option<Vec<Vec<u8>>> {
        if data.len().div_ceil(MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE) > MAX_FRAGMENTS_PER_FRAME {
            warn!(
                bytes = data.len(),
                "camera frame larger than the wire carries: dropped"
            );
            return None;
        }
        let (key, stream_id) = {
            let ring = self
                .media_key
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (ring.current().cloned(), ring.stream_id())
        };
        let key = key?;
        let packet_type = if key_frame {
            VideoPacketType::EncryptedCameraKeyframeFragment
        } else {
            VideoPacketType::EncryptedCameraFragment
        };
        let aad = voipc_crypto::media_keys::build_aad(
            self.channel_id.load(Ordering::Relaxed),
            packet_type as u8,
            self.session_id,
        );
        let frame_id = CAMERA_FRAME_ID.fetch_add(1, Ordering::Relaxed);
        let mut out = Vec::new();
        for pkt in fragment_frame(
            data,
            key_frame,
            self.session_id,
            frame_id,
            timestamp,
            MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE,
        ) {
            let sealed = match voipc_crypto::media_encrypt(
                &key,
                stream_id,
                frame_id,
                u32::from(pkt.fragment_index),
                &aad,
                &pkt.payload,
            ) {
                Ok(s) => s,
                Err(e) => {
                    warn!("camera frame sealing failed: {e}");
                    return None;
                }
            };
            let mut packet = VideoPacket::encrypted_fragment(
                key_frame,
                self.session_id,
                frame_id,
                pkt.fragment_index,
                pkt.fragment_count,
                timestamp,
                key.key_id,
                stream_id,
                sealed,
            );
            packet.packet_type = packet_type;
            out.push(packet.to_bytes());
        }
        Some(out)
    }

    /// A frame that did not go: the deltas after it wait for a keyframe, and it was a yield.
    fn dropped(&mut self, now_ms: u64) {
        self.drop_deltas_until_key = true;
        self.yielded(now_ms);
    }

    /// A frame the link had no room for: enough of them in a second is trouble for the ladder.
    fn yielded(&mut self, now_ms: u64) {
        self.counts.yields.fetch_add(1, Ordering::Relaxed);
        self.yield_times.push_back(now_ms);
        while self
            .yield_times
            .front()
            .is_some_and(|&t| now_ms.saturating_sub(t) > 1000)
        {
            self.yield_times.pop_front();
        }
        if self.yield_times.len() >= YIELDS_FOR_TROUBLE {
            self.own_trouble_ms = Some(now_ms);
            self.yield_times.clear();
        }
    }
}
