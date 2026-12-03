use anyhow::{anyhow, bail, Context, Result};
use ffmpeg::codec::{self, encoder};
use ffmpeg::util::format::Pixel;
use ffmpeg::util::frame::video::Video;
use ffmpeg::{Dictionary, Rational};
use ffmpeg_next as ffmpeg;
use std::sync::Once;
use tracing::{info, warn};
use voipc_protocol::types::VideoCodec;

static FFMPEG_INIT: Once = Once::new();

/// Initialize FFmpeg library (must be called before using any FFmpeg APIs)
fn init_ffmpeg() {
    FFMPEG_INIT.call_once(|| {
        ffmpeg::init().expect("Failed to initialize FFmpeg");
    });
}

/// An H.264 or H.265 encoder for screen share frames.
pub struct Encoder {
    encoder: encoder::Video,
    codec: VideoCodec,
    width: u32,
    height: u32,
    frame_index: i64,
    /// Pixel format used by this encoder (YUV420P for most, NV12 for QSV).
    pixel_format: Pixel,
    /// The frame rate it was opened with: its time base, which an in-place
    /// rate change keeps.
    fps: u32,
    /// libx264 takes a new rate on the open context (see [`Encoder::set_rate`]).
    in_place: bool,
    /// VAAPI's device and frame pool: each NV12 frame is uploaded into it before encoding.
    #[cfg(target_os = "linux")]
    vaapi: Option<Vaapi>,
}

/// A VAAPI device on one render node and its pool of NV12 surfaces (1.13, Track 4).
#[cfg(target_os = "linux")]
struct Vaapi {
    device: *mut ffmpeg::ffi::AVBufferRef,
    frames: *mut ffmpeg::ffi::AVBufferRef,
}

#[cfg(target_os = "linux")]
impl Vaapi {
    /// The device on `node` and an NV12 pool of `width` x `height`.
    fn open(node: &str, width: u32, height: u32) -> Result<Vaapi> {
        use ffmpeg::ffi::*;
        let node = std::ffi::CString::new(node)?;
        let mut device = std::ptr::null_mut();
        // SAFETY: FFmpeg's own constructors; every failure path unrefs what it made
        unsafe {
            let r = av_hwdevice_ctx_create(
                &mut device,
                AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                node.as_ptr(),
                std::ptr::null_mut(),
                0,
            );
            if r < 0 || device.is_null() {
                bail!("no VAAPI device ({r})");
            }
            let mut frames = av_hwframe_ctx_alloc(device);
            if frames.is_null() {
                av_buffer_unref(&mut device);
                bail!("no VAAPI frame pool");
            }
            let fc = (*frames).data as *mut AVHWFramesContext;
            (*fc).format = AVPixelFormat::AV_PIX_FMT_VAAPI;
            (*fc).sw_format = AVPixelFormat::AV_PIX_FMT_NV12;
            (*fc).width = width as i32;
            (*fc).height = height as i32;
            (*fc).initial_pool_size = 4;
            let r = av_hwframe_ctx_init(frames);
            if r < 0 {
                av_buffer_unref(&mut frames);
                av_buffer_unref(&mut device);
                bail!("VAAPI frame pool refused ({r})");
            }
            Ok(Vaapi { device, frames })
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for Vaapi {
    fn drop(&mut self) {
        // SAFETY: our own references; the codec context holds its own to the pool
        unsafe {
            ffmpeg::ffi::av_buffer_unref(&mut self.frames);
            ffmpeg::ffi::av_buffer_unref(&mut self.device);
        }
    }
}

// SAFETY: the buffers are reference-counted by FFmpeg and used from the one thread that owns
// the encoder at a time, as the codec context itself is.
#[cfg(target_os = "linux")]
unsafe impl Send for Vaapi {}

/// The render nodes a VAAPI device is looked for on, in order: a hybrid machine's first node
/// is often a GPU whose VAAPI driver only decodes (NVIDIA's), so every one is tried, but an
/// NVIDIA node is never opened (`vaapi_may_encode`).
#[cfg(target_os = "linux")]
fn render_nodes() -> impl Iterator<Item = String> {
    (128..=135)
        .map(|n| format!("renderD{n}"))
        .filter(|node| {
            let driver = std::fs::read_link(format!("/sys/class/drm/{node}/device/driver")).ok();
            vaapi_may_encode(driver.as_ref().and_then(|d| d.file_name()?.to_str()))
        })
        .map(|node| format!("/dev/dri/{node}"))
}

/// Whether a render node whose kernel driver is `driver` may be opened for a VAAPI encoder.
/// Not NVIDIA's: its VAAPI driver only decodes, and loading it starts CUDA from inside the
/// dynamic loader, which deadlocked against a CUDA start on another thread (NVENC opening,
/// seen in the tests, 1.13: loader lock against libcuda's lock).
#[cfg(target_os = "linux")]
fn vaapi_may_encode(driver: Option<&str>) -> bool {
    driver != Some("nvidia")
}

// SAFETY: The FFmpeg encoder context is not Send by default due to raw pointers,
// but FFmpeg encoding is safe to use from a single thread at a time.
unsafe impl Send for Encoder {}

/// An encoded video frame output from the encoder.
#[derive(Clone, Debug)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub is_keyframe: bool,
    pub pts: i64,
}

fn format_name(p: Pixel) -> &'static str {
    match p {
        Pixel::YUV420P => "yuv420p",
        Pixel::NV12 => "nv12",
        _ => "unknown",
    }
}

/// Say in the stream what it carries (H3-03). The converter produces sws's
/// default, the BT.601 matrix at limited range, from sRGB-primaried screen
/// pixels, and nothing said so: Chromium read the untagged stream as BT.709 and
/// shifted greens and reds. The matrix is tagged as produced rather than
/// converted to BT.709, because every native viewer hands the frame to JPEG,
/// whose YCbCr is BT.601: a phone then needs a range expansion, not a re-matrix.
fn tag_colour(encoder: &mut encoder::video::Video) {
    use ffmpeg::util::color::{Primaries, Range, Space, TransferCharacteristic};
    encoder.set_colorspace(Space::SMPTE170M);
    encoder.set_color_range(Range::MPEG);
    encoder.set_color_primaries(Primaries::BT709);
    encoder.set_color_transfer_characteristic(TransferCharacteristic::BT709);
}

/// Rate-control options shared by every encoder (generic AVCodecContext
/// AVOptions — libx265 maps maxrate/bufsize to its own vbv params).
///
/// - `g`: encoder-internal keyframes are only a safety net; the app forces an
///   IDR every `KEYFRAME_INTERVAL_SECS` via `encode_video_frame(_, true)`. Twice
///   that interval (not 1×) avoids beat-frequency double keyframes when the
///   forced IDR resets the internal GOP counter.
/// - VBV: bufsize caps the largest compliant frame. The UDP wire format
///   truncates frames above 255 fragments × 1239 B ≈ 316 KB, so bufsize is
///   clamped to 2.4 Mbit (300 KB) to keep keyframes under that ceiling.
fn set_rate_control_opts(opts: &mut Dictionary, bitrate_kbps: u32, fps: u32) {
    let bits = bitrate_kbps as u64 * 1000;
    opts.set("g", &(2 * crate::KEYFRAME_INTERVAL_SECS * fps).to_string());
    opts.set("maxrate", &bits.to_string());
    opts.set("bufsize", &(bits / 2).min(2_400_000).to_string());
}

/// Hardware encoders to try before falling back to software encoding.
/// Order: NVIDIA → Intel Quick Sync → AMD, then software fallback.
/// On Linux, VAAPI last: Intel and AMD through Mesa or the Intel media driver (1.13).
const HW_ENCODERS_H264: &[(&str, &str)] = &[
    ("h264_nvenc", "NVIDIA NVENC"),
    ("h264_qsv", "Intel Quick Sync"),
    ("h264_amf", "AMD AMF"),
    #[cfg(target_os = "linux")]
    ("h264_vaapi", "VAAPI"),
];
const HW_ENCODERS_H265: &[(&str, &str)] = &[
    ("hevc_nvenc", "NVIDIA NVENC"),
    ("hevc_qsv", "Intel Quick Sync"),
    ("hevc_amf", "AMD AMF"),
    #[cfg(target_os = "linux")]
    ("hevc_vaapi", "VAAPI"),
];

/// `VOIPC_VIDEO_ENCODER=<FFmpeg encoder name>`: the one encoder to try, for tests and support
/// (`h264_qsv`, `h264_vaapi`, `libx264`, …). A name of the other codec is not this share's,
/// and is left out with a warning.
fn forced_encoder(var: Option<&str>, video_codec: VideoCodec) -> Option<String> {
    let name = var.map(str::trim).filter(|n| !n.is_empty())?;
    let fits = match video_codec {
        VideoCodec::H264 => name.starts_with("h264_") || name == "libx264",
        VideoCodec::H265 => name.starts_with("hevc_") || name == "libx265",
        VideoCodec::Vp8 | VideoCodec::Vp9 => false,
    };
    if !fits {
        warn!("VOIPC_VIDEO_ENCODER={name} is not a {video_codec:?} encoder: left out");
        return None;
    }
    Some(name.to_owned())
}

impl Encoder {
    /// Create an encoder for `codec` (H.264 or H.265).
    ///
    /// Tries hardware encoders first (NVENC, QSV, AMF) for much faster encoding,
    /// falling back to the libx264/libx265 software encoder if none are available.
    /// VP8 and VP9 are decode-only natively — only browser sharers produce them.
    ///
    /// `width` and `height` must be divisible by 2.
    /// `bitrate_kbps` is the target bitrate in kilobits per second.
    /// `fps` is the target frame rate.
    pub fn new(
        video_codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u32,
    ) -> Result<Self> {
        let (hw_list, sw_name) = match video_codec {
            VideoCodec::H264 => (HW_ENCODERS_H264, "libx264"),
            VideoCodec::H265 => (HW_ENCODERS_H265, "libx265"),
            VideoCodec::Vp8 | VideoCodec::Vp9 => {
                bail!("{video_codec:?} is decode-only here — no native encoder")
            }
        };

        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            bail!("{video_codec:?} encoder: width and height must be divisible by 2");
        }

        init_ffmpeg();

        // One encoder by name, then software with a warning (never a dead share)
        let forced = forced_encoder(
            std::env::var("VOIPC_VIDEO_ENCODER").ok().as_deref(),
            video_codec,
        );
        let forced_list;
        let hw_list = match forced.as_deref() {
            Some(name) if name == sw_name => &[][..],
            Some(name) => {
                forced_list = [(name, "the forced (VOIPC_VIDEO_ENCODER)")];
                &forced_list[..]
            }
            None => hw_list,
        };

        // Try hardware encoders first — they're 10-50x faster than software.
        for &(name, label) in hw_list {
            if let Some(codec) = encoder::find_by_name(name) {
                #[cfg(target_os = "linux")]
                let opened = if name.ends_with("_vaapi") {
                    Self::try_open_vaapi(codec, name, video_codec, width, height, bitrate_kbps, fps)
                } else {
                    Self::try_open_hw(codec, name, video_codec, width, height, bitrate_kbps, fps)
                };
                #[cfg(not(target_os = "linux"))]
                let opened =
                    Self::try_open_hw(codec, name, video_codec, width, height, bitrate_kbps, fps);
                match opened {
                    Ok(enc) => {
                        info!("{video_codec:?} encoder: using {label} hardware encoder ({name})");
                        return Ok(enc);
                    }
                    Err(e) => {
                        info!("{video_codec:?} encoder: {name} not usable: {e}");
                    }
                }
            }
        }

        if forced.as_deref().is_some_and(|n| n != sw_name) {
            warn!("{video_codec:?} encoder: the forced one did not open: {sw_name} instead");
        }
        // Fall back to the software encoder.
        let enc = Self::open_software(sw_name, video_codec, width, height, bitrate_kbps, fps)?;
        info!("{video_codec:?} encoder: using {sw_name} software encoder");
        Ok(enc)
    }

    /// Try to open a hardware encoder with low-latency settings.
    #[allow(clippy::too_many_arguments)]
    fn try_open_hw(
        codec: ffmpeg::Codec,
        name: &str,
        video_codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u32,
    ) -> Result<Self> {
        // QSV doesn't support YUV420P — it needs NV12 (semi-planar UV).
        // We'll convert I420→NV12 in encode() when this format is used.
        let formats_to_try = if name.ends_with("_qsv") {
            &[Pixel::NV12][..]
        } else {
            &[Pixel::YUV420P, Pixel::NV12]
        };

        let mut last_err = None;
        for &pixel_format in formats_to_try {
            match Self::try_open_hw_with_format(
                codec,
                name,
                video_codec,
                width,
                height,
                bitrate_kbps,
                fps,
                pixel_format,
            ) {
                Ok(enc) => return Ok(enc),
                Err(e) => last_err = Some(e),
            }
        }

        Err(last_err.unwrap_or_else(|| anyhow!("{}: no compatible pixel format", name)))
    }

    #[allow(clippy::too_many_arguments)]
    fn try_open_hw_with_format(
        codec: ffmpeg::Codec,
        name: &str,
        video_codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u32,
        pixel_format: Pixel,
    ) -> Result<Self> {
        let mut encoder = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .context("failed to create encoder context")?;

        encoder.set_width(width);
        encoder.set_height(height);
        encoder.set_format(pixel_format);
        encoder.set_time_base(Rational::new(1, fps as i32));
        encoder.set_frame_rate(Some(Rational::new(fps as i32, 1)));
        encoder.set_bit_rate(bitrate_kbps as usize * 1000);
        encoder.set_max_b_frames(0);
        tag_colour(&mut encoder);

        let mut opts = Dictionary::new();
        set_rate_control_opts(&mut opts, bitrate_kbps, fps);

        // Option names are the same for the h264_* and hevc_* variants of each
        // vendor's encoder, so match on the vendor suffix.
        match name.rsplit('_').next().unwrap_or("") {
            "nvenc" => {
                opts.set("preset", "p1"); // Fastest NVENC preset
                opts.set("tune", "ull"); // Ultra low latency
                                         // VBR capped at the rate (maxrate, set above): CBR padded a
                                         // busy-but-static screen with 55–60 % filler NAL units, which
                                         // the relay fanned out to every viewer (H3-06)
                opts.set("rc", "vbr");
                opts.set("delay", "0"); // No encoding delay
                opts.set("zerolatency", "1");
                opts.set("forced-idr", "1"); // pict_type I → real IDR
            }
            "qsv" => {
                opts.set("preset", "veryfast");
                opts.set("async_depth", "1"); // Minimal pipeline depth
                opts.set("low_power", "1"); // Use LP encode mode if available
                opts.set("forced_idr", "1");
            }
            "amf" => {
                opts.set("usage", "ultralowlatency");
                opts.set("quality", "speed");
                opts.set("rc", "cbr");
                opts.set("forced_idr", "1");
            }
            _ => {}
        }

        let encoder = encoder
            .open_with(opts)
            .with_context(|| format!("{} ({}): failed to open", name, format_name(pixel_format)))?;

        Ok(Self {
            encoder,
            codec: video_codec,
            width,
            height,
            frame_index: 0,
            pixel_format,
            fps,
            in_place: false,
            #[cfg(target_os = "linux")]
            vaapi: None,
        })
    }

    /// VAAPI on the first render node that opens it (`render_nodes`), with and then without
    /// `low_power` (Intel's low-power entrypoint; AMD has none).
    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn try_open_vaapi(
        codec: ffmpeg::Codec,
        name: &str,
        video_codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u32,
    ) -> Result<Self> {
        let mut last_err = anyhow!("{name}: no render node");
        for node in render_nodes().filter(|n| std::path::Path::new(n).exists()) {
            for low_power in [true, false] {
                match Self::open_vaapi_on(
                    codec,
                    name,
                    video_codec,
                    width,
                    height,
                    bitrate_kbps,
                    fps,
                    &node,
                    low_power,
                ) {
                    Ok(enc) => {
                        info!("{video_codec:?} encoder: VAAPI on {node} (low power {low_power})");
                        return Ok(enc);
                    }
                    Err(e) => last_err = anyhow!("{node}: {e:#}"),
                }
            }
        }
        Err(last_err)
    }

    #[cfg(target_os = "linux")]
    #[allow(clippy::too_many_arguments)]
    fn open_vaapi_on(
        codec: ffmpeg::Codec,
        name: &str,
        video_codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u32,
        node: &str,
        low_power: bool,
    ) -> Result<Self> {
        let vaapi = Vaapi::open(node, width, height)?;
        let mut encoder = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .context("failed to create encoder context")?;
        encoder.set_width(width);
        encoder.set_height(height);
        encoder.set_format(Pixel::VAAPI);
        encoder.set_time_base(Rational::new(1, fps as i32));
        encoder.set_frame_rate(Some(Rational::new(fps as i32, 1)));
        encoder.set_bit_rate(bitrate_kbps as usize * 1000);
        encoder.set_max_b_frames(0);
        tag_colour(&mut encoder);
        // SAFETY: the context takes its own reference to the pool
        unsafe {
            (*encoder.as_mut_ptr()).hw_frames_ctx = ffmpeg::ffi::av_buffer_ref(vaapi.frames);
        }
        let mut opts = Dictionary::new();
        set_rate_control_opts(&mut opts, bitrate_kbps, fps);
        // VBR capped at the rate: CBR pads a still screen with filler (H3-06)
        opts.set("rc_mode", "VBR");
        opts.set("async_depth", "1");
        if low_power {
            opts.set("low_power", "1");
        }
        if video_codec == VideoCodec::H264 {
            opts.set("profile", "high");
        }
        let encoder = encoder
            .open_with(opts)
            .with_context(|| format!("{name}: failed to open"))?;
        Ok(Self {
            encoder,
            codec: video_codec,
            width,
            height,
            frame_index: 0,
            // What the caller hands: NV12, uploaded in `send`
            pixel_format: Pixel::NV12,
            fps,
            in_place: false,
            vaapi: Some(vaapi),
        })
    }

    /// A frame to the encoder; with VAAPI uploaded into a surface first, its time and its
    /// picture type (a forced IDR) carried along.
    fn send(&mut self, frame: &Video) -> Result<()> {
        #[cfg(target_os = "linux")]
        if let Some(vaapi) = &self.vaapi {
            use ffmpeg::ffi::*;
            // SAFETY: a frame from the pool, freed on every path; `frame` is a valid NV12 frame
            unsafe {
                let mut hw = av_frame_alloc();
                if hw.is_null() {
                    bail!("{:?} encoder: no frame", self.codec);
                }
                let r = av_hwframe_get_buffer(vaapi.frames, hw, 0);
                let r = if r < 0 {
                    r
                } else {
                    av_hwframe_transfer_data(hw, frame.as_ptr(), 0)
                };
                if r < 0 {
                    av_frame_free(&mut hw);
                    bail!("{:?} encoder: VAAPI upload failed ({r})", self.codec);
                }
                (*hw).pts = (*frame.as_ptr()).pts;
                (*hw).pict_type = (*frame.as_ptr()).pict_type;
                let r = avcodec_send_frame(self.encoder.as_mut_ptr(), hw);
                av_frame_free(&mut hw);
                if r < 0 {
                    bail!("{:?} encoder: failed to send frame ({r})", self.codec);
                }
            }
            return Ok(());
        }
        self.encoder
            .send_frame(frame)
            .with_context(|| format!("{:?} encoder: failed to send frame", self.codec))
    }

    /// Open the libx264/libx265 software encoder with ultrafast + zerolatency settings.
    ///
    /// `pub(crate)` for the tests: `new` prefers the hardware encoders, so on a
    /// machine with a GPU nothing would ever exercise this path.
    pub(crate) fn open_software(
        name: &str,
        video_codec: VideoCodec,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        fps: u32,
    ) -> Result<Self> {
        let codec = encoder::find_by_name(name)
            .ok_or_else(|| anyhow!("{name} codec not found (is FFmpeg built with it?)"))?;

        let mut encoder = codec::context::Context::new_with_codec(codec)
            .encoder()
            .video()
            .context("failed to create encoder context")?;

        encoder.set_width(width);
        encoder.set_height(height);
        encoder.set_format(Pixel::YUV420P);
        encoder.set_time_base(Rational::new(1, fps as i32));
        encoder.set_frame_rate(Some(Rational::new(fps as i32, 1)));
        encoder.set_bit_rate(bitrate_kbps as usize * 1000);
        encoder.set_max_b_frames(0);
        tag_colour(&mut encoder);

        let mut opts = Dictionary::new();
        set_rate_control_opts(&mut opts, bitrate_kbps, fps);
        // superfast without the old `me=dia:subme=0`: +1–2 dB on text at the
        // bottom rungs for half a millisecond a frame (H3-13)
        opts.set("preset", "superfast");
        opts.set("tune", "zerolatency");
        opts.set("forced-idr", "1");

        // keyint matches the "g" safety net; the app forces its own IDR every
        // KEYFRAME_INTERVAL_SECS. repeat-headers puts SPS/PPS (and VPS) in front
        // of every IDR: viewers decode a bare Annex B stream with no out-of-band
        // parameter sets, and a late joiner must be able to start on any IDR.
        let k = 2 * crate::KEYFRAME_INTERVAL_SECS * fps;
        let params = format!("scenecut=0:keyint={k}:min-keyint={k}:repeat-headers=1:annexb=1");
        match video_codec {
            VideoCodec::H264 => opts.set("x264-params", &params),
            _ => opts.set("x265-params", &params),
        }

        let encoder = encoder
            .open_with(opts)
            .with_context(|| format!("{name}: failed to open encoder"))?;

        Ok(Self {
            encoder,
            codec: video_codec,
            width,
            height,
            frame_index: 0,
            pixel_format: Pixel::YUV420P,
            fps,
            in_place: name == "libx264",
            #[cfg(target_os = "linux")]
            vaapi: None,
        })
    }

    /// Encode an I420 frame.
    ///
    /// `i420_data` must be width*height*3/2 bytes (Y plane + U plane + V plane).
    /// `pts` is the presentation timestamp (frame index).
    /// `force_keyframe` forces this frame to be encoded as a keyframe (IDR).
    ///
    /// If the encoder uses NV12 format (e.g. QSV), the I420 data is converted
    /// automatically by interleaving the U and V planes.
    pub fn encode(
        &mut self,
        i420_data: &[u8],
        pts: i64,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>> {
        // Chroma is half size rounded up, which is what the copy below reads:
        // `w*h*3/2` comes out short for odd sizes and the copy slices past it.
        let (w, h) = (self.width as usize, self.height as usize);
        let expected_size = w * h + 2 * w.div_ceil(2) * h.div_ceil(2);
        if i420_data.len() < expected_size {
            bail!(
                "{:?} encoder: I420 data too short (got {}, expected {})",
                self.codec,
                i420_data.len(),
                expected_size
            );
        }

        let mut frame = Video::new(self.pixel_format, self.width, self.height);
        frame.set_pts(Some(pts));

        if force_keyframe {
            frame.set_kind(ffmpeg::picture::Type::I);
        }

        let uv_w = w.div_ceil(2);
        let uv_h = h.div_ceil(2);
        let y_size = w * h;
        let uv_size = uv_w * uv_h;

        // Y plane (same layout for both YUV420P and NV12)
        let y_stride = frame.stride(0);
        let y_dst = frame.data_mut(0);
        for row in 0..h {
            let src_off = row * w;
            let dst_off = row * y_stride;
            y_dst[dst_off..dst_off + w].copy_from_slice(&i420_data[src_off..src_off + w]);
        }

        if self.pixel_format == Pixel::NV12 {
            // NV12: single UV plane with interleaved U,V pairs.
            // Convert from I420's separate U and V planes.
            let uv_stride = frame.stride(1);
            let uv_dst = frame.data_mut(1);
            let u_src = &i420_data[y_size..y_size + uv_size];
            let v_src = &i420_data[y_size + uv_size..];
            for row in 0..uv_h {
                let dst_row = row * uv_stride;
                let src_row = row * uv_w;
                for col in 0..uv_w {
                    uv_dst[dst_row + col * 2] = u_src[src_row + col];
                    uv_dst[dst_row + col * 2 + 1] = v_src[src_row + col];
                }
            }
        } else {
            // YUV420P: separate U and V planes.
            let u_stride = frame.stride(1);
            let u_dst = frame.data_mut(1);
            let u_src_base = y_size;
            for row in 0..uv_h {
                let src_off = u_src_base + row * uv_w;
                let dst_off = row * u_stride;
                u_dst[dst_off..dst_off + uv_w].copy_from_slice(&i420_data[src_off..src_off + uv_w]);
            }

            let v_stride = frame.stride(2);
            let v_dst = frame.data_mut(2);
            let v_src_base = y_size + uv_size;
            for row in 0..uv_h {
                let src_off = v_src_base + row * uv_w;
                let dst_off = row * v_stride;
                v_dst[dst_off..dst_off + uv_w].copy_from_slice(&i420_data[src_off..src_off + uv_w]);
            }
        }

        self.send(&frame)?;

        let mut frames = Vec::new();
        let mut packet = ffmpeg::Packet::empty();

        while self.encoder.receive_packet(&mut packet).is_ok() {
            let data = packet.data().unwrap_or(&[]).to_vec();
            let is_keyframe = packet.is_key();

            frames.push(EncodedFrame {
                data,
                is_keyframe,
                pts: packet.pts().unwrap_or(pts),
            });
        }

        self.frame_index += 1;
        Ok(frames)
    }

    /// Encode a pre-converted YUV420P video frame directly.
    ///
    /// This avoids copying I420 data into an intermediate FFmpeg frame — the
    /// `FrameConverter` output frame is passed straight to the encoder. Use this
    /// instead of `encode()` in the hot path for maximum performance.
    ///
    /// The caller must set PTS on the frame before calling. `force_keyframe`
    /// forces this frame to be encoded as an IDR keyframe.
    pub fn encode_video_frame(
        &mut self,
        frame: &mut Video,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>> {
        let pts = self.frame_index;
        frame.set_pts(Some(pts));

        if force_keyframe {
            frame.set_kind(ffmpeg::picture::Type::I);
        } else {
            frame.set_kind(ffmpeg::picture::Type::None);
        }

        self.send(frame)?;

        let mut frames = Vec::new();
        let mut packet = ffmpeg::Packet::empty();

        while self.encoder.receive_packet(&mut packet).is_ok() {
            let data = packet.data().unwrap_or(&[]).to_vec();
            let is_keyframe = packet.is_key();

            frames.push(EncodedFrame {
                data,
                is_keyframe,
                pts: packet.pts().unwrap_or(pts),
            });
        }

        self.frame_index += 1;
        Ok(frames)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// The codec this encoder produces.
    pub fn codec(&self) -> VideoCodec {
        self.codec
    }

    /// The pixel format this encoder was opened with (YUV420P or NV12).
    /// Frames passed to `encode_video_frame` must match it.
    pub fn pixel_format(&self) -> Pixel {
        self.pixel_format
    }

    /// Change the rate on the open encoder, for frames now arriving at `fps`.
    /// `false` when this encoder cannot, and has to be rebuilt instead.
    ///
    /// Rebuilding forces an IDR — 250 ms of the new rate at 1080p — into the
    /// link that just reported loss (H3-08). libx264 reconfigures on the next
    /// frame without one. Its time base stays the opening fps, so a ladder
    /// step that also halves the frame rate doubles the per-frame budget here.
    /// libx265 and the hardware encoders keep the rebuild: FFmpeg's NVENC
    /// forces an IDR on any rate change anyway, and libx265 has no reconfigure.
    pub fn set_rate(&mut self, bitrate_kbps: u32, fps: u32) -> bool {
        if !self.in_place || fps == 0 {
            return false;
        }
        let bits = bitrate_kbps as i64 * 1000 * self.fps as i64 / fps as i64;
        // SAFETY: plain fields of the context this encoder owns; libx264's
        // wrapper compares them with its own settings before every frame.
        unsafe {
            let ctx = self.encoder.as_mut_ptr();
            (*ctx).bit_rate = bits;
            (*ctx).rc_max_rate = bits;
            (*ctx).rc_buffer_size = (bits / 2).min(2_400_000) as i32;
        }
        true
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // Flush encoder
        let _ = self.encoder.send_eof();
        let mut packet = ffmpeg::Packet::empty();
        while self.encoder.receive_packet(&mut packet).is_ok() {
            // Drain remaining packets
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::Decoder;

    /// Both codecs a native client can encode.
    const NATIVE: [VideoCodec; 2] = [VideoCodec::H264, VideoCodec::H265];

    #[test]
    fn a_forced_encoder_is_taken_only_for_its_own_codec() {
        let h264 = VideoCodec::H264;
        assert_eq!(
            forced_encoder(Some("h264_vaapi"), h264).as_deref(),
            Some("h264_vaapi")
        );
        assert_eq!(
            forced_encoder(Some(" libx264 "), h264).as_deref(),
            Some("libx264")
        );
        assert_eq!(
            forced_encoder(Some("hevc_qsv"), VideoCodec::H265).as_deref(),
            Some("hevc_qsv")
        );
        assert_eq!(
            forced_encoder(Some("hevc_qsv"), h264),
            None,
            "another codec's"
        );
        assert_eq!(forced_encoder(Some("libx265"), h264), None);
        assert_eq!(forced_encoder(Some(""), h264), None);
        assert_eq!(forced_encoder(None, h264), None);
    }

    #[test]
    fn encoder_new_valid() {
        for codec in NATIVE {
            let enc = Encoder::new(codec, 640, 480, 1000, 30).unwrap();
            assert_eq!(enc.width(), 640);
            assert_eq!(enc.height(), 480);
            assert_eq!(enc.codec(), codec);
        }
    }

    #[test]
    fn encoder_odd_dimensions_fails() {
        assert!(Encoder::new(VideoCodec::H264, 641, 480, 1000, 30).is_err());
    }

    #[test]
    fn encoder_rejects_browser_only_codecs() {
        assert!(Encoder::new(VideoCodec::Vp8, 64, 64, 500, 30).is_err());
        assert!(Encoder::new(VideoCodec::Vp9, 64, 64, 500, 30).is_err());
    }

    #[test]
    fn encoder_encode_gray_frame() {
        for codec in NATIVE {
            let mut enc = Encoder::new(codec, 64, 64, 500, 30).unwrap();
            // Gray I420 frame: Y=128, U=128, V=128
            let y_size = 64 * 64;
            let uv_size = 32 * 32;
            let i420 = vec![128u8; y_size + 2 * uv_size];
            let frames = enc.encode(&i420, 0, true).unwrap();
            assert!(!frames.is_empty());
            assert!(!frames[0].data.is_empty());
            assert!(frames[0].is_keyframe);
        }
    }

    #[test]
    fn decoder_new() {
        // Every codec a viewer can be asked to decode
        for codec in [
            VideoCodec::H264,
            VideoCodec::H265,
            VideoCodec::Vp8,
            VideoCodec::Vp9,
        ] {
            assert!(Decoder::new(codec).is_ok(), "no decoder for {codec:?}");
        }
    }

    #[test]
    fn encode_decode_roundtrip() {
        for codec in NATIVE {
            let mut enc = Encoder::new(codec, 64, 64, 500, 30).unwrap();
            let y_size = 64 * 64;
            let uv_size = 32 * 32;
            let i420 = vec![128u8; y_size + 2 * uv_size];
            let encoded = enc.encode(&i420, 0, true).unwrap();
            assert!(!encoded.is_empty());

            let mut dec = Decoder::new(codec).unwrap();
            let decoded = dec.decode(&encoded[0].data).unwrap();
            assert!(!decoded.is_empty(), "{codec:?}: no frame decoded");
            assert_eq!(decoded[0].width, 64);
            assert_eq!(decoded[0].height, 64);

            // Verify pixel data is not all zeros (black screen regression)
            let y_plane = &decoded[0].i420_data[..y_size];
            let avg_y: f64 = y_plane.iter().map(|&b| b as f64).sum::<f64>() / y_size as f64;
            // Input Y=128, lossy compression should keep it in range ~110-145
            assert!(avg_y > 100.0 && avg_y < 160.0,
                "{codec:?}: decoded Y average {avg_y} is way off from input 128 — data likely corrupt");
        }
    }

    /// The software encoders are the fallback every machine without a usable
    /// GPU encoder lands on, and `Encoder::new` hides them behind the hardware
    /// list — so open them directly and check the same properties.
    #[test]
    fn software_encoders_work() {
        init_ffmpeg();
        for (name, codec) in [("libx264", VideoCodec::H264), ("libx265", VideoCodec::H265)] {
            let mut enc = Encoder::open_software(name, codec, 64, 64, 500, 30)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(enc.codec(), codec);
            let i420 = vec![128u8; 64 * 64 + 2 * 32 * 32];
            let frames = enc.encode(&i420, 0, true).unwrap();
            assert!(!frames.is_empty(), "{name}: no frame came out");
            assert!(frames[0].is_keyframe);
            assert!(
                sps_present(codec, &frames[0].data),
                "{name}: keyframe has no SPS"
            );

            let mut dec = Decoder::new(codec).unwrap();
            assert!(!dec.decode(&frames[0].data).unwrap().is_empty());
        }
    }

    /// H3-08: libx264 drops its rate on the open encoder, with no keyframe;
    /// the others say they cannot, so the ladder rebuilds them.
    #[test]
    fn libx264_changes_rate_in_place_without_a_keyframe() {
        init_ffmpeg();
        let (w, h) = (320usize, 240usize);
        let mut enc =
            Encoder::open_software("libx264", VideoCodec::H264, 320, 240, 2000, 30).unwrap();
        // Noise that moves every frame, so the rate control has work to do
        let mut seed = 1u32;
        let mut frame = || {
            (0..w * h + 2 * (w / 2) * (h / 2))
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect::<Vec<u8>>()
        };
        let mut bytes = |enc: &mut Encoder, from: i64, n: i64| {
            let mut total = 0usize;
            let mut keys = 0;
            for pts in from..from + n {
                for f in enc.encode(&frame(), pts, pts == 0).unwrap() {
                    total += f.data.len();
                    keys += (f.is_keyframe && pts != 0) as usize;
                }
            }
            (total, keys)
        };
        let (before, _) = bytes(&mut enc, 0, 60);
        assert!(enc.set_rate(400, 30));
        let (after, keys) = bytes(&mut enc, 60, 60);
        assert_eq!(keys, 0, "the rate change forced a keyframe");
        assert!(
            after * 2 < before,
            "the rate did not drop: {before} -> {after} bytes"
        );

        let mut x265 =
            Encoder::open_software("libx265", VideoCodec::H265, 64, 64, 500, 30).unwrap();
        assert!(
            !x265.set_rate(250, 30),
            "libx265 has no in-place reconfigure"
        );
    }

    /// A frame bigger than the viewer's cap is an error from the decoder, not
    /// an allocation of whatever size the sharer's parameter sets claim.
    #[test]
    fn decoder_refuses_frames_over_its_pixel_cap() {
        for codec in NATIVE {
            let mut enc = Encoder::new(codec, 128, 128, 500, 30).unwrap();
            let i420 = vec![128u8; 128 * 128 + 2 * 64 * 64];
            let frames = enc.encode(&i420, 0, true).unwrap();

            let mut capped = Decoder::with_max_pixels(codec, 64 * 64).unwrap();
            let got = capped.decode(&frames[0].data);
            assert!(
                got.as_ref().map_or(true, |f| f.is_empty()),
                "{codec:?}: a 128x128 frame came out of a 64x64 decoder"
            );
            let mut normal = Decoder::new(codec).unwrap();
            assert!(!normal.decode(&frames[0].data).unwrap().is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_nvidia_render_node_is_never_opened_for_vaapi() {
        assert!(!vaapi_may_encode(Some("nvidia")));
        for driver in [
            Some("i915"),
            Some("xe"),
            Some("amdgpu"),
            Some("radeon"),
            None,
        ] {
            assert!(vaapi_may_encode(driver), "{driver:?}");
        }
    }

    /// VAAPI where the machine has it (a CI runner does not, and then there is nothing to
    /// check): it opens on a render node that encodes (not one that only decodes), a forced
    /// keyframe is a real IDR with its parameter sets, and the decoder reads the stream back.
    #[cfg(target_os = "linux")]
    #[test]
    fn vaapi_encodes_where_there_is_a_device() {
        init_ffmpeg();
        let Some(codec) = encoder::find_by_name("h264_vaapi") else {
            return;
        };
        let (w, h) = (640usize, 480usize);
        let Ok(mut enc) = Encoder::try_open_vaapi(
            codec,
            "h264_vaapi",
            VideoCodec::H264,
            w as u32,
            h as u32,
            1500,
            30,
        ) else {
            eprintln!("no VAAPI encoder on this machine");
            return;
        };
        assert_eq!(enc.pixel_format(), Pixel::NV12, "the caller hands NV12");
        let mut frames = Vec::new();
        for pts in 0..10i64 {
            // A ramp that moves, so deltas are not empty
            let mut i420 = vec![128u8; w * h + 2 * (w / 2) * (h / 2)];
            for (i, y) in i420[..w * h].iter_mut().enumerate() {
                *y = ((i % w + pts as usize * 8) % 220 + 16) as u8;
            }
            frames.extend(enc.encode(&i420, pts, pts == 0 || pts == 6).unwrap());
        }
        let idr = |d: &[u8]| {
            d.windows(4)
                .any(|x| x[0] == 0 && x[1] == 0 && x[2] == 1 && x[3] & 0x1f == 5)
        };
        let keys: Vec<_> = frames.iter().filter(|f| f.is_keyframe).collect();
        assert!(
            keys.len() >= 2,
            "a second forced keyframe: {} keyframes",
            keys.len()
        );
        for k in &keys {
            assert!(
                idr(&k.data) && sps_present(VideoCodec::H264, &k.data),
                "a real IDR with its SPS"
            );
        }
        let mut dec = Decoder::new(VideoCodec::H264).unwrap();
        let decoded: usize = frames
            .iter()
            .map(|f| dec.decode(&f.data).unwrap().len())
            .sum();
        assert!(decoded >= 8, "decoded {decoded} of {}", frames.len());
    }

    /// nal type 7 (H.264 SPS) / 33 (HEVC SPS) somewhere in an Annex B frame.
    fn sps_present(codec: VideoCodec, data: &[u8]) -> bool {
        data.windows(4).any(|w| {
            w[0] == 0
                && w[1] == 0
                && w[2] == 1
                && match codec {
                    VideoCodec::H264 => w[3] & 0x1f == 7,
                    _ => (w[3] >> 1) & 0x3f == 33,
                }
        })
    }

    /// A keyframe must carry its parameter sets: browsers and the native
    /// decoder alike start from a bare Annex B keyframe with nothing out of band.
    #[test]
    fn keyframes_carry_parameter_sets() {
        for codec in NATIVE {
            let mut enc = Encoder::new(codec, 64, 64, 500, 30).unwrap();
            let i420 = vec![128u8; 64 * 64 + 2 * 32 * 32];
            // Encode a few frames, then force a second IDR
            let mut key_frames = Vec::new();
            for pts in 0..5 {
                for f in enc.encode(&i420, pts, pts == 0 || pts == 4).unwrap() {
                    if f.is_keyframe {
                        key_frames.push(f.data);
                    }
                }
            }
            assert!(
                key_frames.len() >= 2,
                "{codec:?}: expected a second forced IDR"
            );
            for (i, kf) in key_frames.iter().enumerate() {
                assert!(sps_present(codec, kf), "{codec:?}: keyframe {i} has no SPS");
            }
        }
    }
}
