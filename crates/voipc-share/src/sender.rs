//! The sharer's frame processing: a captured frame converted, encoded, fragmented, sealed and
//! handed to the send sink at the ladder's level, with a keyframe owed when one does not go out.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use l4f_video::convert;
use l4f_video::encoder::EncodedFrame;
use tracing::{info, warn};
use voipc_protocol::video::fragment_frame;

use crate::codec::ShareEncoder;
use crate::keys::Keys;
use crate::ladder::{
    climb_wait_after, epoch_ms, level_rate, level_tier, next_level, rung, Change, Content,
    CLIMB_AFTER_MS,
};
use crate::size;
use crate::slot::{CapturedFrame, PixFmt};
use crate::stats::GoingOut;

#[cfg(test)]
pub(crate) mod tests;

/// Where the sender's sealed fragments go: the connection's video channel in the app.
pub trait VideoSink {
    /// How many fragments it takes now without waiting.
    fn capacity(&self) -> usize;
    /// Hand one fragment over without waiting.
    fn try_send(&self, packet: Vec<u8>) -> Result<(), Refused>;
    /// Fragments it took are still waiting to go out (the connection's sender has not taken
    /// them yet): on the bottom rung a frame waits for none (`ladder::yields_to_voice`). A sink
    /// that hands every fragment on at once never has any waiting.
    fn waiting(&self) -> bool {
        false
    }
}

/// Why a sink did not take a fragment.
pub enum Refused {
    /// No room now: the fragment comes back.
    Full(Vec<u8>),
    /// Gone for good: the connection ended.
    Closed,
}

/// What the last encode took, wall time: for a bench to read (the app does not).
#[derive(Clone, Copy, Debug, Default)]
pub struct EncodeTimes {
    pub convert: Duration,
    pub encode: Duration,
}

/// One encode's outcome, made by [`FrameProcessor::encode`] and spent by
/// [`FrameProcessor::send_or_owe`]: the encoder's packets, the frame id the first of them is
/// sealed under, whether a keyframe was forced, and the frame's timestamp (ms since the share
/// started). Only the engine makes one and sending takes it by value, so no frame id seals two
/// packets; a further packet of the same encode takes a fresh id as it is sealed.
///
/// ```no_run
/// # use voipc_share::sender::{Encoded, FrameProcessor, VideoSink};
/// fn send<S: VideoSink>(p: &mut FrameProcessor<S>, encoded: Encoded) {
///     p.send_or_owe(encoded);
/// }
/// ```
///
/// Sent once only:
///
/// ```compile_fail,E0382
/// # use voipc_share::sender::{Encoded, FrameProcessor, VideoSink};
/// fn send<S: VideoSink>(p: &mut FrameProcessor<S>, encoded: Encoded) {
///     p.send_or_owe(encoded);
///     p.send_or_owe(encoded);
/// }
/// ```
///
/// And never made outside the engine, with a frame id of the caller's:
///
/// ```compile_fail,E0451
/// # use voipc_share::sender::Encoded;
/// let encoded = Encoded {
///     packets: Ok(Vec::new()),
///     frame_id: 0,
///     force_keyframe: false,
///     timestamp: 0,
/// };
/// ```
pub struct Encoded {
    /// Every packet the encoder gave back for the frame, in order: a bench may read or cut them.
    pub packets: anyhow::Result<Vec<EncodedFrame>>,
    /// The id the first packet goes under, taken from [`SHARE_FRAME_ID`] before the encode (the
    /// scalar encoder's pts too).
    frame_id: u32,
    force_keyframe: bool,
    timestamp: u32,
}

impl Encoded {
    /// Whether this encode forced a keyframe.
    pub fn forced(&self) -> bool {
        self.force_keyframe
    }
}

/// Video frame_id and screen-audio sequence feed the AES-GCM nonce
/// (session_id ‖ counter ‖ type/fragment) under the channel media key, which
/// outlives individual shares — so the counters must never restart while the
/// process runs, or share #2 would reuse share #1's nonces. Process-wide
/// monotonic, same reasoning as `voice_sequence` on the connection.
static SHARE_FRAME_ID: AtomicU32 = AtomicU32::new(0);

/// How long a share with no encoder (a rebuild found none to open) waits before it tries to
/// open one again: each try holds the encode thread for the whole chain's opens.
pub const REOPEN_AFTER: Duration = Duration::from_secs(3);

/// How long the source holds a new size before the encoder follows it (unless a key is owed
/// anyway): a window being dragged changes size on every frame, and each reopen sends a key.
pub const RESIZE_SETTLE: Duration = Duration::from_millis(300);

/// A frame id no packet has gone under yet: the next of [`SHARE_FRAME_ID`].
fn next_frame_id() -> u32 {
    SHARE_FRAME_ID.fetch_add(1, Ordering::Relaxed)
}

/// State for the encode → fragment → encrypt → send video pipeline.
/// Used by both Linux (PipeWire) and Windows (WGC) capture backends.
pub struct FrameProcessor<S, E = l4f_video::encoder::Encoder> {
    /// The open encoder. None after a rebuild found none to open (`set_level`), until a
    /// later try opens one.
    pub encoder: Option<E>,
    /// Codec of this share; the ladder rebuilds the encoder with it.
    pub codec: voipc_protocol::types::VideoCodec,
    pub i420_buf: Vec<u8>,
    pub full_res_i420_buf: Vec<u8>,
    /// SIMD-accelerated BGRA/RGBA → YUV420P converter (lazy-initialized on first frame).
    pub converter: Option<convert::FrameConverter>,
    /// The keyframe policy's bookkeeping: what is owed, when the last key went out.
    pub keys: Keys,
    pub start_time: Instant,
    /// The size the encoder is open at and the converter makes: the source's own shape within
    /// `tier` ([`size::send_size`]), which follows the source (`follow_source`).
    pub target_width: u32,
    pub target_height: u32,
    /// The size tier's box (the preset's, 1920x1080 at 1080p): its pixels are the picture's
    /// budget at level 0, its rate `base_bitrate_kbps`; a video share's lower rungs shrink it
    /// (`ladder::level_tier`).
    pub tier: (u32, u32),
    /// What the share shows (the sharer's choice): what the ladder gives up, frames or size.
    pub content: Content,
    /// Where its video starts (`ladder::start_level`: one lower over the TCP fallback).
    pub start_level: u8,
    /// The source's size at its last frame ((0, 0): none yet), which a rung's size follows.
    pub source: (u32, u32),
    /// A size the source asks for that the encoder is not at yet, and since when.
    pub resize: Option<((u32, u32), Instant)>,
    pub active: Arc<AtomicBool>,
    /// Requests from outside, counted: a viewer's, the relay's (`ShareHandles::keyframe_requests`).
    pub keyframe_requests: Arc<AtomicU32>,
    /// Epoch ms of the last loss signal (viewer report or local
    /// backpressure), 0 = none. See `next_level`.
    pub loss_ms: Arc<AtomicU64>,
    /// Configured quality; the ladder scales it.
    pub base_bitrate_kbps: u32,
    pub base_fps: u32,
    /// Ladder level currently applied to the encoder.
    pub level: u8,
    pub level_changed: Instant,
    /// What the last level change was (`next_level`).
    pub last_change: Change,
    /// How long climbs wait now ([`climb_wait_after`]); a share's video starts it at
    /// [`CLIMB_AFTER_MS`].
    pub climb_wait_ms: u64,
    /// A frame went out since the video started: until one does, the first
    /// climb's quiet does not count.
    pub sent_since_start: bool,
    pub video_tx: S,
    pub session_id: u32,
    pub media_key: Arc<std::sync::Mutex<voipc_crypto::MediaKeyRing>>,
    pub channel_id: Arc<AtomicU32>,
    /// Frames that went out whole (a delta skipped for lack of room did not), and their bytes.
    pub frames_sent: Arc<AtomicU32>,
    pub bytes_sent: Arc<AtomicU64>,
    /// The level, size and frame rate the last frame went out at, for the sharer's stats.
    pub going_out: Arc<GoingOut>,
    /// People watching (`ShareHandles::viewers` in the app). Capture also runs
    /// for the sharer's own preview with nobody watching; nothing is encoded
    /// or sent then.
    pub viewers: Arc<AtomicU32>,
    /// Whether the last frame had anyone to go to: the first one that does
    /// is a keyframe.
    pub watched: bool,
    /// The clock the ladder, the periodic IDR and the timestamps read: `Instant::now` in the
    /// app, a virtual one in the bench.
    pub clock: fn() -> Instant,
    /// What the last encode took.
    pub times: EncodeTimes,
}

impl<S: VideoSink, E: ShareEncoder> FrameProcessor<S, E> {
    /// Step the quality ladder if the loss picture changed: rebuilds the
    /// encoder at the new bitrate/fps (a fresh encoder starts with an IDR,
    /// which the viewers need anyway). With no encoder, tries to open one at
    /// the share's level once [`REOPEN_AFTER`] has passed.
    fn adapt(&mut self) {
        let loss_age = epoch_ms().saturating_sub(self.loss_ms.load(Ordering::Relaxed));
        // Nothing has crossed the link yet (no media key, a still screen): no quiet to count
        let since_change = if self.last_change == Change::Start && !self.sent_since_start {
            0
        } else {
            (self.clock)()
                .saturating_duration_since(self.level_changed)
                .as_millis() as u64
        };
        let next = next_level(
            self.level,
            loss_age,
            since_change,
            self.last_change,
            self.climb_wait_ms,
        );
        if next == self.level {
            let waited = (self.clock)().saturating_duration_since(self.level_changed);
            if self.encoder.is_none() && waited >= REOPEN_AFTER {
                self.set_level(next, self.last_change);
            }
            return;
        }
        let change = if next < self.level {
            Change::Up
        } else {
            Change::Down
        };
        self.climb_wait_ms = climb_wait_after(
            self.climb_wait_ms,
            self.level,
            self.last_change,
            change,
            since_change,
        );
        self.set_level(next, change);
    }

    /// Applies ladder level `next` to the encoder: in place where it can, else
    /// a rebuild, which closes the old encoder before it opens the new one. The
    /// open walks the encoder chain ([`ShareEncoder::open`]: l4f-video's
    /// hardware encoders in order, or the forced one, then software), so an
    /// encoder that will not open again falls to the next. If none opens, the
    /// level stays and the share has no encoder: nothing is encoded, an owed
    /// keyframe stays owed, and `adapt` tries again.
    pub fn set_level(&mut self, next: u8, change: Change) {
        let (kbps, fps) = level_rate(self.base_bitrate_kbps, self.base_fps, next, self.content);
        // A video share's rung may change the picture's size: then the encoder opens again at it
        let resized = (self.source != (0, 0))
            .then(|| size::send_size(self.source, level_tier(self.tier, next, self.content)))
            .filter(|want| *want != (self.target_width, self.target_height));
        if let Some(want) = resized {
            (self.target_width, self.target_height) = want;
            self.converter = None;
            self.resize = None;
        }
        // In place where the encoder can, without the IDR a rebuild forces
        // into the congested link (H3-08)
        if resized.is_none()
            && self
                .encoder
                .as_mut()
                .is_some_and(|encoder| encoder.set_rate(kbps, fps))
        {
            info!(
                from = self.level,
                to = next,
                kbps,
                fps,
                "screen share quality level changed in place"
            );
            self.level = next;
            self.last_change = change;
            self.level_changed = (self.clock)();
            return;
        }
        match self.reopen(kbps, fps) {
            Ok(()) => {
                info!(
                    from = self.level,
                    to = next,
                    kbps,
                    fps,
                    "screen share quality level changed"
                );
                self.level = next;
                self.last_change = change;
            }
            Err(e) => {
                warn!("no encoder opened for level {next}: {e}; nothing is encoded until one does");
                // Counted as tried, so a step back after a climb holds too
                self.last_change = Change::Down;
            }
        }
        // Also after a failure, so the open is not retried every frame
        self.level_changed = (self.clock)();
    }

    /// Opens the encoder again at the target size and `kbps`/`fps`, the old one closed first:
    /// with both open for a moment, NVENC (driver 620.73.04) crashed the process in libnvcuvid's
    /// worker thread on 8 of 9 ladder runs; closed first, on 0 of 7. The new encoder owes a key.
    /// On an error the share has no encoder.
    fn reopen(&mut self, kbps: u32, fps: u32) -> anyhow::Result<()> {
        let closed_format = self.encoder.take().map(|old| old.pixel_format());
        let encoder = E::open(self.codec, self.target_width, self.target_height, kbps, fps)?;
        // The converter's output format follows the encoder (NV12 for QSV)
        if closed_format != Some(encoder.pixel_format()) {
            self.converter = None;
        }
        self.encoder = Some(encoder);
        self.keys.owe();
        Ok(())
    }

    /// Follows the source's size: the encoder reopens at the size it asks for
    /// ([`size::send_size`]) at once while a key is owed anyway (a watch's first frame, a ladder
    /// step, a viewer's ask), else once the source has held it for [`RESIZE_SETTLE`]. Until then
    /// its frames are scaled into the old size. If no encoder opens, `adapt` tries again.
    fn follow_source(&mut self, src: (u32, u32)) {
        self.source = src;
        let want = size::send_size(src, level_tier(self.tier, self.level, self.content));
        if want == (self.target_width, self.target_height) {
            self.resize = None;
            return;
        }
        let now = (self.clock)();
        if self.resize.is_none_or(|(asked, _)| asked != want) {
            self.resize = Some((want, now));
        }
        let held = self.resize.map_or(Duration::ZERO, |(_, since)| {
            now.saturating_duration_since(since)
        });
        if !self.keys.owed() && held < RESIZE_SETTLE {
            return;
        }
        self.resize = None;
        (self.target_width, self.target_height) = want;
        self.converter = None;
        let (kbps, fps) = level_rate(
            self.base_bitrate_kbps,
            self.base_fps,
            self.level,
            self.content,
        );
        match self.reopen(kbps, fps) {
            Ok(()) => info!(
                width = want.0,
                height = want.1,
                "screen share size follows the source"
            ),
            Err(e) => {
                warn!(
                    "no encoder opened at {}x{}: {e}; nothing is encoded until one does",
                    want.0, want.1
                );
                // As a failed ladder step: tried again after REOPEN_AFTER
                self.last_change = Change::Down;
                self.level_changed = now;
            }
        }
    }

    /// Time between two encodes at the current ladder level.
    pub fn frame_interval(&self) -> Duration {
        Duration::from_secs(rung(self.content, self.level).1 as u64) / self.base_fps.max(1)
    }

    /// Process a single captured frame: convert → encode → fragment → encrypt → send. `fresh`:
    /// a frame not encoded before (the idle tick encodes the last one again).
    pub fn process(&mut self, frame: &CapturedFrame, fresh: bool) {
        // Nobody watching: capture runs for the sharer's preview alone. Before
        // the ladder, the media key and the keyframe swap, so an owed keyframe
        // stays owed; and the first watched frame is one, since a viewer
        // arriving within the IDR interval would otherwise start on deltas and
        // the server's keyframe relay is rate-limited.
        let watched = self.viewers.load(Ordering::Relaxed) > 0;
        if watched && !self.watched {
            self.keys.watch_started();
            // Its video starts one level low and climbs once the link carries
            // it (`next_level`); a level the ladder stepped below that stays, and
            // its quiet counts again from now: time with nobody watching tells
            // nothing of the link.
            if self.level <= self.start_level {
                if self.level != self.start_level {
                    self.set_level(self.start_level, Change::Start);
                }
                self.last_change = Change::Start;
                self.sent_since_start = false;
            }
            self.climb_wait_ms = CLIMB_AFTER_MS;
            self.level_changed = (self.clock)();
        }
        self.watched = watched;
        if !watched {
            return;
        }

        // Congestion control first: a new level rebuilds the encoder and owes
        // an IDR; its fps divisor is paced by time in `run_encode_loop`.
        self.adapt();
        // On the bottom rung video yields to voice (row 4.3): skipped before its encode, so
        // no frame id is taken and an owed key stays owed; the next frame or tick tries again
        if crate::ladder::yields_to_voice(self.level, self.video_tx.waiting()) {
            return;
        }
        if let Some(encoded) = self.encode(frame, fresh) {
            self.send_or_owe(encoded);
        }
    }

    /// Convert and encode one frame at the current level: what `send_or_owe` sends. None when
    /// nothing was encoded, and then no frame id was taken. `fresh`: a frame not encoded before;
    /// only such a one takes the periodic key.
    pub fn encode(&mut self, frame: &CapturedFrame, fresh: bool) -> Option<Encoded> {
        let CapturedFrame {
            pixels: ref frame_bytes,
            width: src_w,
            height: src_h,
            stride,
            fmt,
            at,
        } = *frame;
        // Stamped at capture (a re-encode of a held frame keeps its stamp)
        let timestamp = at.saturating_duration_since(self.start_time).as_millis() as u32;

        // No media key yet: spend neither an encode nor a frame id, and an
        // owed IDR stays owed
        self.media_key
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current()?;
        self.follow_source((src_w as u32, src_h as u32));
        // No encoder (a rebuild found none to open): the same
        let enc_pf = self.encoder.as_ref()?.pixel_format();

        let tw = self.target_width;
        let th = self.target_height;
        // What of the source the converter reads: an odd one sent 1:1 is cropped to even
        let (cw, ch) = size::converter_source((src_w as u32, src_h as u32), (tw, th));

        let ffmpeg_fmt = match fmt {
            PixFmt::Bgra | PixFmt::Bgrx => convert::Pixel::BGRA,
            PixFmt::Rgba | PixFmt::Rgbx => convert::Pixel::RGBA,
            PixFmt::Unknown => return None,
        };

        // Rebuild the converter if the source changed size or pixel format
        // (portal renegotiation, window resize) — a stale SwsContext would read
        // with the old stride, or swap red and blue.
        if self
            .converter
            .as_ref()
            .is_some_and(|c| c.src_dims() != (cw, ch) || c.input_format() != ffmpeg_fmt)
        {
            info!(
                "source format changed to {}x{} {:?} — rebuilding converter",
                src_w, src_h, fmt
            );
            self.converter = None;
        }

        // Lazy-init the SIMD converter on first frame (or if source dimensions change)
        let converter = match &mut self.converter {
            Some(c) => c,
            None => {
                // Output format must match what the encoder was opened with
                // (NV12 for QSV, YUV420P otherwise).
                match convert::FrameConverter::new(ffmpeg_fmt, cw, ch, tw, th, enc_pf) {
                    Ok(c) => {
                        info!(
                            "FrameConverter: initialized SwsContext ({}x{} {:?} → {}x{} {:?})",
                            src_w, src_h, fmt, tw, th, enc_pf
                        );
                        self.converter = Some(c);
                        self.converter.as_mut().unwrap()
                    }
                    Err(e) => {
                        warn!("FrameConverter init failed: {} — falling back to scalar", e);
                        return self.encode_scalar(
                            frame_bytes,
                            src_w,
                            src_h,
                            stride,
                            fmt,
                            timestamp,
                            fresh,
                        );
                    }
                }
            }
        };

        // Convert BGRA/RGBA → YUV420P using FFmpeg's SIMD-optimized SwsContext.
        // convert_strided handles stride padding natively — no separate strip needed.
        let started = Instant::now();
        let yuv_frame = match converter.convert_strided(frame_bytes, stride) {
            Ok(f) => f,
            Err(e) => {
                warn!("FrameConverter error: {} — falling back to scalar", e);
                self.converter = None;
                return self.encode_scalar(
                    frame_bytes,
                    src_w,
                    src_h,
                    stride,
                    fmt,
                    timestamp,
                    fresh,
                );
            }
        };
        self.times.convert = started.elapsed();

        let encoder = self.encoder.as_mut()?;
        let frame_id = next_frame_id();
        let now = (self.clock)();
        let force_keyframe = self.keys.force(&self.keyframe_requests, now, fresh);

        let started = Instant::now();
        let packets = encoder.encode_video_frame(yuv_frame, force_keyframe);
        self.times.encode = started.elapsed();
        self.keys.encoded(now, fresh, force_keyframe);
        Some(Encoded {
            packets,
            frame_id,
            force_keyframe,
            timestamp,
        })
    }

    /// Fallback: process using the naive scalar BGRA→I420 conversion.
    /// Only used if FrameConverter initialization or conversion fails.
    #[allow(clippy::too_many_arguments)]
    fn encode_scalar(
        &mut self,
        frame_bytes: &[u8],
        src_w: usize,
        src_h: usize,
        stride: usize,
        fmt: PixFmt,
        timestamp: u32,
        fresh: bool,
    ) -> Option<Encoded> {
        let tw = self.target_width as usize;
        let th = self.target_height as usize;

        let pixel_data: &[u8] = if stride == src_w * 4 && frame_bytes.len() >= src_w * src_h * 4 {
            &frame_bytes[..src_w * src_h * 4]
        } else {
            &[]
        };

        let owned_pixels;
        let pixel_data = if pixel_data.is_empty() {
            owned_pixels = strip_stride_padding(frame_bytes, src_w, src_h, stride);
            &owned_pixels
        } else {
            pixel_data
        };

        if pixel_data.len() < src_w * src_h * 4 {
            return None;
        }

        let needs_resize = src_w != tw || src_h != th;

        if needs_resize {
            match fmt {
                PixFmt::Bgra | PixFmt::Bgrx => {
                    convert::bgra_to_i420(pixel_data, src_w, src_h, &mut self.full_res_i420_buf);
                }
                PixFmt::Rgba | PixFmt::Rgbx => {
                    convert::rgba_to_i420(pixel_data, src_w, src_h, &mut self.full_res_i420_buf);
                }
                PixFmt::Unknown => return None,
            }
            convert::scale_i420_nearest(
                &self.full_res_i420_buf,
                src_w,
                src_h,
                &mut self.i420_buf,
                tw,
                th,
            );
        } else {
            match fmt {
                PixFmt::Bgra | PixFmt::Bgrx => {
                    convert::bgra_to_i420(pixel_data, tw, th, &mut self.i420_buf);
                }
                PixFmt::Rgba | PixFmt::Rgbx => {
                    convert::rgba_to_i420(pixel_data, tw, th, &mut self.i420_buf);
                }
                PixFmt::Unknown => return None,
            }
        }

        let encoder = self.encoder.as_mut()?;
        let frame_id = next_frame_id();
        let now = (self.clock)();
        let force_keyframe = self.keys.force(&self.keyframe_requests, now, fresh);

        let packets = encoder.encode(&self.i420_buf, frame_id as i64, force_keyframe);
        self.keys.encoded(now, fresh, force_keyframe);
        Some(Encoded {
            packets,
            frame_id,
            force_keyframe,
            timestamp,
        })
    }

    /// Send what the encoder produced. A forced IDR that did not go out
    /// whole is owed again; the next frame or the idle tick retries.
    pub fn send_or_owe(&mut self, encoded: Encoded) {
        let Encoded {
            packets,
            frame_id,
            force_keyframe,
            timestamp,
        } = encoded;
        let sent_key = match packets {
            Ok(frames) => self.send_encoded_frames(frames, frame_id, timestamp),
            Err(e) => {
                warn!("{:?} encode error: {}", self.codec, e);
                false
            }
        };
        if force_keyframe && !sent_key {
            self.keys.owe();
        }
    }

    /// Fragment → encrypt → send encoded frames over the video channel, the
    /// first under `first_id` (taken before the encode).
    /// Shared by both the fast (SwsContext) and scalar fallback paths.
    /// Returns whether a keyframe went out whole.
    fn send_encoded_frames(
        &mut self,
        encoded_frames: Vec<EncodedFrame>,
        first_id: u32,
        timestamp: u32,
    ) -> bool {
        let mut total_bytes: u64 = 0;
        let mut send_failed = false;
        let mut skipped = false;
        let mut sent_key = false;

        // Clone the key (small: id + 32B) instead of holding the mutex across
        // fragmenting/encrypting/sending — voice paths share this mutex.
        let (key, stream_id) = {
            let guard = self
                .media_key
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (guard.current().cloned(), guard.stream_id())
        };
        // Never send plaintext: no key means we are still waiting for the
        // channel's media key (the viewer sees a gap).
        let Some(key) = key else {
            return false;
        };

        for (n, ef) in encoded_frames.into_iter().enumerate() {
            // One frame id per packet: a second packet of this encode under the
            // first one's id would seal its fragments under the same nonces
            let frame_id = if n == 0 { first_id } else { next_frame_id() };
            // The smaller fragment size accounts for the GCM tag (16B) +
            // key_id header (2B) — keeps the total packet under
            // MAX_VIDEO_PACKET_SIZE (VPN-safe).
            let packets = fragment_frame(
                &ef.data,
                ef.is_keyframe,
                self.session_id,
                frame_id,
                timestamp,
                voipc_protocol::video::MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE,
            );

            // Pre-check: ensure channel has room for ALL fragments before
            // sending any. This guarantees all-or-nothing delivery — no
            // partial frames that would corrupt the viewer's decoder.
            let fragment_count = packets.len();
            let must_block = if self.video_tx.capacity() < fragment_count {
                if ef.is_keyframe {
                    true
                } else {
                    warn!(
                        "video channel low ({} < {} fragments) — skipping delta frame {}",
                        self.video_tx.capacity(),
                        fragment_count,
                        frame_id
                    );
                    self.keys.owe();
                    // Our own uplink is the bottleneck: counts as loss for the ladder
                    self.loss_ms.store(epoch_ms(), Ordering::Relaxed);
                    skipped = true;
                    break;
                }
            } else {
                false
            };

            let mut whole = true;
            for pkt in packets {
                let ch_id = self.channel_id.load(Ordering::Relaxed);
                let pkt_type = if ef.is_keyframe { 0x14u8 } else { 0x13u8 };
                let aad = voipc_crypto::media_keys::build_aad(ch_id, pkt_type, self.session_id);
                let final_pkt = match voipc_crypto::media_encrypt(
                    &key,
                    stream_id,
                    frame_id,
                    pkt.fragment_index as u32,
                    &aad,
                    &pkt.payload,
                ) {
                    Ok(encrypted) => {
                        use voipc_protocol::video::VideoPacket;
                        VideoPacket::encrypted_fragment(
                            ef.is_keyframe,
                            self.session_id,
                            frame_id,
                            pkt.fragment_index,
                            pkt.fragment_count,
                            timestamp,
                            key.key_id,
                            stream_id,
                            encrypted,
                        )
                    }
                    Err(e) => {
                        warn!("Video encryption failed: {}", e);
                        whole = false;
                        continue;
                    }
                };

                let bytes = final_pkt.to_bytes();
                let byte_len = bytes.len() as u64;

                if must_block {
                    // Wait for room rather than corrupt the frame, but stay
                    // interruptible: teardown signals only through `active`,
                    // and the stop/switch paths drop the task handle after a
                    // short timeout, so a parked send would strand this
                    // pipeline (and its encoder and capture session) alongside
                    // the next one.
                    let mut pending = bytes;
                    loop {
                        match self.video_tx.try_send(pending) {
                            Ok(()) => {
                                total_bytes += byte_len;
                                break;
                            }
                            Err(Refused::Full(returned)) => {
                                if !self.active.load(Ordering::Relaxed) {
                                    return false;
                                }
                                pending = returned;
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            Err(Refused::Closed) => {
                                self.active.store(false, Ordering::Relaxed);
                                return false;
                            }
                        }
                    }
                } else {
                    match self.video_tx.try_send(bytes) {
                        Ok(()) => {
                            total_bytes += byte_len;
                        }
                        Err(Refused::Full(_)) => {
                            warn!("unexpected channel full during frame {} send", frame_id);
                            self.keys.owe();
                            // Our own uplink is the bottleneck: counts as loss for the ladder
                            self.loss_ms.store(epoch_ms(), Ordering::Relaxed);
                            send_failed = true;
                            break;
                        }
                        Err(Refused::Closed) => {
                            self.active.store(false, Ordering::Relaxed);
                            return false;
                        }
                    }
                }
            }
            if send_failed {
                break;
            }
            if ef.is_keyframe && whole {
                sent_key = true;
                self.keys.sent((self.clock)());
            }
        }

        // The first frame out since the video started: the first climb's quiet counts from here
        if !self.sent_since_start {
            self.sent_since_start = true;
            if self.last_change == Change::Start {
                self.level_changed = (self.clock)();
            }
        }
        // A frame counts as sent once it went out whole: a delta skipped for lack of room, or one
        // cut off when the channel filled, reached nobody (the sharer's fps counted them, OP-F7)
        if total_bytes > 0 && !skipped && !send_failed {
            self.frames_sent.fetch_add(1, Ordering::Relaxed);
            let (_, fps) = level_rate(
                self.base_bitrate_kbps,
                self.base_fps,
                self.level,
                self.content,
            );
            self.going_out
                .set(self.level, (self.target_width, self.target_height), fps);
        }
        self.bytes_sent.fetch_add(total_bytes, Ordering::Relaxed);
        sent_key
    }
}

/// Strip row padding from capture buffer (when stride > width * 4).
pub fn strip_stride_padding(data: &[u8], width: usize, height: usize, stride: usize) -> Vec<u8> {
    let row_bytes = width * 4;
    let mut tight = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        let start = row * stride;
        let end = start + row_bytes;
        if end <= data.len() {
            tight.extend_from_slice(&data[start..end]);
        }
    }
    tight
}
