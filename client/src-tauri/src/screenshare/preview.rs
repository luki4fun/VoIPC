//! The sharer's own preview: each frame the share sends, at the stream's scaling and no wider
//! than the page shows it, as a JPEG to the main window, at most every `PREVIEW_INTERVAL`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use l4f_video::convert;
use tauri::Emitter;
use tracing::warn;
use voipc_share::pacing::Preview;
use voipc_share::slot::{CapturedFrame, PixFmt};

use super::FrameDecodeBuffers;

/// How often the sharer's own preview is redrawn. It is a check of what goes
/// out, not the stream itself, and every frame of it is a JPEG over IPC.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(100);

/// The sharer's own preview: the frames the share sends, drawn for the sharer.
pub(crate) struct SharePreview {
    /// The sharer's own preview is on screen (`set_share_preview`).
    pub preview: Arc<AtomicBool>,
    /// How wide the page shows it, in device pixels (`set_share_preview`); 0: not said.
    pub want_width: Arc<AtomicU32>,
    pub app: tauri::AppHandle,
    /// Source → preview size in RGB, for the preview JPEG. Rebuilt like the
    /// encoder's converter when the source changes, and when the preview's size does.
    pub preview_conv: Option<convert::FrameConverter>,
    /// The size `preview_conv` draws.
    pub preview_dims: (u32, u32),
    pub preview_jpeg: Option<turbojpeg::Compressor>,
    /// Last preview rendered; None while it is off, or not drawn yet.
    pub preview_at: Option<Instant>,
    /// The share's size tier: the preview is drawn at the size the stream goes out at
    /// (`size::send_size`).
    pub tier: (u32, u32),
}

impl Preview for SharePreview {
    fn drawn(&self) -> bool {
        self.preview_at.is_some()
    }

    fn show(&mut self, frame: &CapturedFrame) {
        self.render_preview(frame);
    }
}

impl SharePreview {
    /// Show the sharer what they send: the frame at the stream's own size and
    /// scaling, as a JPEG data URL on `screenshare-preview`, at most every
    /// `PREVIEW_INTERVAL`.
    ///
    /// bernd: a second scale/convert pass beside the encoder's, which on most
    /// encoders already holds the same picture in YUV. Reuse that if this
    /// ever shows in a profile.
    pub fn render_preview(&mut self, frame: &CapturedFrame) {
        if !self.preview.load(Ordering::Relaxed) {
            // Shown again later, it starts from the last frame (run_encode_loop)
            self.preview_at = None;
            return;
        }
        if self
            .preview_at
            .is_some_and(|t| t.elapsed() < PREVIEW_INTERVAL)
        {
            return;
        }
        let fmt = match frame.fmt {
            PixFmt::Bgra | PixFmt::Bgrx => convert::Pixel::BGRA,
            PixFmt::Rgba | PixFmt::Rgbx => convert::Pixel::RGBA,
            PixFmt::Unknown => return,
        };
        let (src_w, src_h) = (frame.width as u32, frame.height as u32);
        // The stream's own picture, no wider than its box on the page
        let (tw, th) = voipc_share::size::preview_size(
            voipc_share::size::send_size((src_w, src_h), self.tier),
            self.want_width.load(Ordering::Relaxed),
        );
        if self.preview_conv.as_ref().is_some_and(|c| {
            c.src_dims() != (src_w, src_h)
                || c.input_format() != fmt
                || self.preview_dims != (tw, th)
        }) {
            self.preview_conv = None;
        }
        self.preview_dims = (tw, th);
        let conv = match &mut self.preview_conv {
            Some(c) => c,
            None => {
                match convert::FrameConverter::new(fmt, src_w, src_h, tw, th, convert::Pixel::RGB24)
                {
                    Ok(c) => self.preview_conv.insert(c),
                    Err(e) => {
                        warn!("preview converter: {e}");
                        // Retried at the preview's rate, not on every frame
                        self.preview_at = Some(Instant::now());
                        return;
                    }
                }
            }
        };
        self.preview_at = Some(Instant::now());
        let rgb = match conv.convert_strided(&frame.pixels, frame.stride) {
            Ok(f) => f,
            Err(e) => {
                warn!("preview convert: {e}");
                self.preview_conv = None;
                return;
            }
        };
        if self.preview_jpeg.is_none() {
            match FrameDecodeBuffers::new() {
                Ok(b) => self.preview_jpeg = Some(b.compressor),
                Err(e) => {
                    warn!("preview JPEG: {e}");
                    return;
                }
            }
        }
        let Some(jpeg) = self.preview_jpeg.as_mut() else {
            return;
        };
        let image = turbojpeg::Image {
            pixels: rgb.data(0),
            width: tw as usize,
            pitch: rgb.stride(0),
            height: th as usize,
            format: turbojpeg::PixelFormat::RGB,
        };
        match jpeg.compress_to_vec(image) {
            Ok(data) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
                let data_url = format!("data:image/jpeg;base64,{b64}");
                // The main window's: the popout shows somebody else's share
                let _ = self.app.emit_to("main", "screenshare-preview", &data_url);
            }
            Err(e) => warn!("preview JPEG encode: {e}"),
        }
    }
}
