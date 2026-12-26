//! The check's two clips, encoded as a call encodes them but never sealed: the share's 240
//! pictures of 1080p60 through the share's converter and encoder, two seconds of a face through
//! the camera's, each timed per picture (convert, encode) and kept whole in memory for the replay.
//! Asked between pictures whether to stop (the page stopped the check, a call started).

use std::time::{Duration, Instant};

use anyhow::Context as _;
use l4f_video::convert::{FrameConverter, Pixel};
use l4f_video::encoder::EncodedFrame;
use voipc_protocol::types::VideoCodec;
use voipc_share::camera;
use voipc_share::camera_send::{CameraConverter, CameraEncoder, CameraFrame, CameraPixels};
use voipc_share::codec::ShareEncoder;
use voipc_share::ladder::{level_rate, Content};

use super::figures::{ms, Figures};
use super::scene::{Face, Screen};

#[cfg(test)]
mod tests;

/// The share a call's 1080p60 "Text & slides" share sends at its top level.
pub(crate) const SHARE_SIZE: (u32, u32) = (1920, 1080);
pub(crate) const SHARE_FPS: u32 = 60;
/// Four seconds of it: long enough for the encoder to settle, short enough to hold in memory.
pub(crate) const SHARE_FRAMES: usize = 240;
/// A camera at the default quality, two seconds of it.
pub(crate) const CAMERA_FRAMES: usize = 60;
/// Pictures fed past the clip's length for a pipelined encoder's late frames, at most.
const MOST_DELAY: usize = 120;

/// The encode was stopped between pictures: the page stopped the check, or a call started.
#[derive(Debug)]
pub(crate) struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for Stopped {}

/// One encoded frame, as the encoder gave it.
pub(crate) struct ClipFrame {
    pub data: Vec<u8>,
    pub key: bool,
}

/// Encoded frames to loop, and the rate they were made for.
pub(crate) struct Clip {
    pub frames: Vec<ClipFrame>,
    pub fps: u32,
}

/// What encoding a clip cost and made.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct ClipFigures {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub frames: usize,
    /// Pictures the encoder took before its first frame came out, past the first: 0 for one that
    /// answers each picture at once.
    pub delay: usize,
    pub convert_ms: Figures,
    pub encode_ms: Figures,
    /// The first frame's size, and the mean of every frame's.
    pub key_bytes: usize,
    pub mean_bytes: usize,
    /// The first frame is a keyframe a decoder starts on (H.264: SPS, PPS and an IDR).
    pub key_params: bool,
}

/// The share's rate at 1080p60, level 0 (the top), as `FrameProcessor` opens it.
pub(crate) fn share_rate() -> u32 {
    let kbps = l4f_video::Resolution::P1080.bitrate_kbps_at(SHARE_FPS);
    level_rate(kbps, SHARE_FPS, 0, Content::Text).0
}

/// The rung a camera goes out at by default: its size, rate and frame rate.
pub(crate) fn camera_rung() -> camera::Rung {
    camera::LEVELS[camera::DEFAULT_TOP]
}

/// Opens the share's encoder as a share does: the forced one or the hardware chain, then
/// software.
pub(crate) fn open_share<E: ShareEncoder>() -> anyhow::Result<E> {
    E::open(
        VideoCodec::H264,
        SHARE_SIZE.0,
        SHARE_SIZE.1,
        share_rate(),
        SHARE_FPS,
    )
}

/// Opens the camera's encoder as our camera does (the software one, camera_send.rs).
pub(crate) fn open_camera<E: CameraEncoder>() -> anyhow::Result<E> {
    let r = camera_rung();
    E::open_camera(VideoCodec::H264, r.width, r.height, r.kbps, r.fps)
}

/// Pictures in, frames out, and the time each picture took.
#[derive(Default)]
struct Encoding {
    frames: Vec<ClipFrame>,
    convert: Vec<f64>,
    encode: Vec<f64>,
    fed: usize,
    first_out: Option<usize>,
}

impl Encoding {
    fn took(
        &mut self,
        packets: anyhow::Result<Vec<EncodedFrame>>,
        convert: Duration,
        encode: Duration,
    ) -> anyhow::Result<()> {
        self.fed += 1;
        self.convert.push(ms(convert));
        self.encode.push(ms(encode));
        for p in packets.context("the encoder refused a picture")? {
            self.first_out.get_or_insert(self.fed);
            self.frames.push(ClipFrame {
                data: p.data,
                key: p.is_keyframe,
            });
        }
        Ok(())
    }

    /// Fed enough: `want` frames out, or as many pictures as a late encoder may take.
    fn enough(&self, want: usize) -> bool {
        self.frames.len() >= want || self.fed >= want + MOST_DELAY
    }

    fn finish(mut self, want: usize, size: (u32, u32), fps: u32, kbps: u32) -> (Clip, ClipFigures) {
        self.frames.truncate(want);
        let key_bytes = self.frames.first().map_or(0, |f| f.data.len());
        let total: usize = self.frames.iter().map(|f| f.data.len()).sum();
        let figures = ClipFigures {
            width: size.0,
            height: size.1,
            fps,
            kbps,
            frames: self.frames.len(),
            delay: self.first_out.map_or(0, |n| n - 1),
            convert_ms: Figures::of(&self.convert),
            encode_ms: Figures::of(&self.encode),
            key_bytes,
            mean_bytes: total / self.frames.len().max(1),
            key_params: self
                .frames
                .first()
                .is_some_and(|f| f.key && starts_a_stream(&f.data)),
        };
        (
            Clip {
                frames: self.frames,
                fps,
            },
            figures,
        )
    }
}

/// The share's clip: `want` frames of the screen scene at `size`, converted from BGRA as a
/// screen capture comes and encoded by `enc` (opened at `size`, `kbps` and `fps`), the first
/// forced to a keyframe, as `FrameProcessor::encode` does. [`Stopped`] once `stopped` says so.
pub(crate) fn share_clip<E: ShareEncoder>(
    enc: &mut E,
    size: (u32, u32),
    fps: u32,
    kbps: u32,
    want: usize,
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<(Clip, ClipFigures)> {
    let (w, h) = size;
    let mut screen = Screen::new(w, h);
    let stride = screen.stride();
    let mut converter = FrameConverter::new(Pixel::BGRA, w, h, w, h, enc.pixel_format())?;
    let mut e = Encoding::default();
    while !e.enough(want) {
        if stopped() {
            return Err(Stopped.into());
        }
        let n = e.fed;
        let pixels = screen.frame(n as u64);
        let started = Instant::now();
        let yuv = converter.convert_strided(pixels, stride)?;
        let convert = started.elapsed();
        let started = Instant::now();
        let packets = enc.encode_video_frame(yuv, n == 0);
        let encode = started.elapsed();
        e.took(packets, convert, encode)?;
    }
    Ok(e.finish(want, size, fps, kbps))
}

/// The camera's clip: `want` frames of the face scene at `size` in NV12, as a camera comes,
/// through the camera's converter (to the rung's size, `camera::size`) and `enc`. [`Stopped`]
/// once `stopped` says so.
pub(crate) fn camera_clip<E: CameraEncoder>(
    enc: &mut E,
    size: (u32, u32),
    fps: u32,
    kbps: u32,
    want: usize,
    stopped: &dyn Fn() -> bool,
) -> anyhow::Result<(Clip, ClipFigures)> {
    let dst = camera::size(size, camera::DEFAULT_TOP);
    let mut converter =
        CameraConverter::new(CameraPixels::Nv12, false, size, dst, enc.pixel_format())?;
    let mut face = Face::new(size.0, size.1);
    let mut picture = CameraFrame {
        data: Vec::new(),
        width: size.0,
        height: size.1,
        pixels: CameraPixels::Nv12,
        full_range: false,
        at: Instant::now(),
    };
    let mut e = Encoding::default();
    while !e.enough(want) {
        if stopped() {
            return Err(Stopped.into());
        }
        let n = e.fed;
        picture.data.clear();
        picture.data.extend_from_slice(face.frame(n as u64));
        let started = Instant::now();
        let yuv = converter.convert(&picture)?;
        let convert = started.elapsed();
        let started = Instant::now();
        let packets = enc.encode_video_frame(yuv, n == 0);
        let encode = started.elapsed();
        e.took(packets, convert, encode)?;
    }
    Ok(e.finish(want, dst, fps, kbps))
}

/// The NAL unit types of an Annex B H.264 frame, in order.
pub(crate) fn nal_types(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            out.push(data[i + 3] & 0x1F);
            i += 3;
        } else {
            i += 1;
        }
    }
    out
}

/// Whether a decoder can start on this H.264 frame: its parameter sets (SPS 7, PPS 8) and an
/// IDR slice (5).
pub(crate) fn starts_a_stream(data: &[u8]) -> bool {
    let types = nal_types(data);
    [7, 8, 5].iter().all(|t| types.contains(t))
}
