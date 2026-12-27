//! The device's picture to another layout and size through FFmpeg's scaler, on every host but
//! Android (`crate::plain`).

use ffmpeg_next::software::scaling;
use ffmpeg_next::util::frame::video::Video;
use l4f_video::convert::Pixel;

use super::{limited_tables, CameraFrame, CameraPixels};

/// A device's layout in FFmpeg's words.
fn ffmpeg(pixels: CameraPixels) -> Pixel {
    match pixels {
        CameraPixels::Yuyv => Pixel::YUYV422,
        CameraPixels::Nv12 => Pixel::NV12,
        CameraPixels::I420 => Pixel::YUV420P,
        CameraPixels::Bgrx => Pixel::BGRZ,
        CameraPixels::Rgbx => Pixel::RGBZ,
    }
}

impl CameraPixels {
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
            ffmpeg(pixels),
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
            input: Video::new(ffmpeg(pixels), src.0, src.1),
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
