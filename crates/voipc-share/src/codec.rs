//! The video codec and encoder a share runs: the protocol's codec in l4f-video's terms, what the
//! frame path asks of an encoder (l4f-video's, or a test's stand-in), and how one opens.

use l4f_video::encoder::EncodedFrame;

/// A converted picture and its format, as this host's encoder takes it: FFmpeg's, or
/// `plain.rs`'s on Android.
#[cfg(not(target_os = "android"))]
pub use ffmpeg_next::util::frame::video::Video as Picture;
#[cfg(not(target_os = "android"))]
pub use l4f_video::convert::Pixel;

#[cfg(target_os = "android")]
pub use crate::plain::{Picture, Pixel};

/// The video crate's copy of a share's codec; `None` for AV1 (protocol 28), which l4f-video
/// neither encodes nor decodes, so the desktop app never says it decodes it.
pub fn codec_of(codec: voipc_protocol::types::VideoCodec) -> Option<l4f_video::Codec> {
    use voipc_protocol::types::VideoCodec;
    match codec {
        VideoCodec::H264 => Some(l4f_video::Codec::H264),
        VideoCodec::H265 => Some(l4f_video::Codec::H265),
        VideoCodec::Vp8 => Some(l4f_video::Codec::Vp8),
        VideoCodec::Vp9 => Some(l4f_video::Codec::Vp9),
        VideoCodec::Av1 => None,
    }
}

/// `codec_of`, or the error of a codec this build has no coder for.
pub(crate) fn coder_for(
    codec: voipc_protocol::types::VideoCodec,
) -> anyhow::Result<l4f_video::Codec> {
    codec_of(codec).ok_or_else(|| anyhow::anyhow!("no {codec:?} coder in this build"))
}

/// `VOIPC_VIDEO_ENCODER=<FFmpeg encoder name>`: the one encoder to try, for tests and support
/// (`h264_qsv`, `h264_vaapi`, `libx264`, …).
#[cfg(not(target_os = "android"))]
pub fn forced_encoder() -> Option<String> {
    std::env::var("VOIPC_VIDEO_ENCODER").ok()
}

/// What the frame path asks of a share's encoder: l4f-video's [`Encoder`], or a test's stand-in.
///
/// [`Encoder`]: l4f_video::encoder::Encoder
pub trait ShareEncoder: Sized {
    /// Opens one for `codec` at `width` x `height`, `kbps` and `fps`.
    fn open(
        codec: voipc_protocol::types::VideoCodec,
        width: u32,
        height: u32,
        kbps: u32,
        fps: u32,
    ) -> anyhow::Result<Self>;
    /// The pixel format it takes frames in (the converter's output).
    fn pixel_format(&self) -> Pixel;
    /// A new rate on the open encoder; `false` when it has to be rebuilt for one.
    fn set_rate(&mut self, kbps: u32, fps: u32) -> bool;
    /// Encodes a converted frame: every packet the encoder gives back for this call.
    fn encode_video_frame(
        &mut self,
        frame: &mut Picture,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>>;
    /// Encodes an I420 frame (the scalar fallback) at `pts`: every packet it gives back.
    fn encode(
        &mut self,
        i420: &[u8],
        pts: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>>;
}

#[cfg(not(target_os = "android"))]
impl ShareEncoder for l4f_video::encoder::Encoder {
    /// l4f-video's chain: the forced encoder or the hardware ones in order, then software.
    fn open(
        codec: voipc_protocol::types::VideoCodec,
        width: u32,
        height: u32,
        kbps: u32,
        fps: u32,
    ) -> anyhow::Result<Self> {
        Self::new(
            coder_for(codec)?,
            width,
            height,
            kbps,
            fps,
            forced_encoder().as_deref(),
        )
    }

    fn pixel_format(&self) -> Pixel {
        l4f_video::encoder::Encoder::pixel_format(self)
    }

    fn set_rate(&mut self, kbps: u32, fps: u32) -> bool {
        l4f_video::encoder::Encoder::set_rate(self, kbps, fps)
    }

    fn encode_video_frame(
        &mut self,
        frame: &mut Picture,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        l4f_video::encoder::Encoder::encode_video_frame(self, frame, force_keyframe)
    }

    fn encode(
        &mut self,
        i420: &[u8],
        pts: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        l4f_video::encoder::Encoder::encode(self, i420, pts, force_keyframe)
    }
}

/// Android's encoder is the phone's own, and only a camera's: the app shares no screen there.
#[cfg(target_os = "android")]
impl ShareEncoder for l4f_video::encoder::Encoder {
    fn open(
        codec: voipc_protocol::types::VideoCodec,
        width: u32,
        height: u32,
        kbps: u32,
        fps: u32,
    ) -> anyhow::Result<Self> {
        Self::new(coder_for(codec)?, width, height, kbps, fps, None)
    }

    fn pixel_format(&self) -> Pixel {
        Pixel::YUV420P
    }

    fn set_rate(&mut self, _kbps: u32, _fps: u32) -> bool {
        false
    }

    fn encode_video_frame(
        &mut self,
        frame: &mut Picture,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        l4f_video::encoder::Encoder::encode(self, frame.data(), 0, force_keyframe)
    }

    fn encode(
        &mut self,
        i420: &[u8],
        pts: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        l4f_video::encoder::Encoder::encode(self, i420, pts, force_keyframe)
    }
}
