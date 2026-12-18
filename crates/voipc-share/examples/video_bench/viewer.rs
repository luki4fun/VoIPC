//! The two pictures a viewer can get from one decoded frame, as RGB24.
//!
//! - `decoded`: the I420 turned into RGB by what the stream says it carries (matrix and range),
//!   chroma upsampled with the triangle filter a GPU's bilinear sampling (and libjpeg's fancy
//!   upsampling) gives: what a correct viewer shows, as the browser's canvas does.
//! - `native`: the desktop viewer's path. MIRROR of the app's `render_frame`
//!   (`client/src-tauri/src/screenshare/mod.rs`, which emits over Tauri): `to_jpeg_ycbcr` in
//!   place, TurboJPEG q90 4:2:0 from the YUV planes; then the JPEG decoded the way an `<img>`
//!   shows it (libjpeg-turbo, fancy upsampling, ISLOW DCT: TurboJPEG's defaults).
//!
//! A picture of another shape than the preset's box (the sharer keeps the source's shape) is shown
//! as a viewer's CSS shows it (`object-fit: contain`): scaled to fit, letterboxed ([`fit_into`]).

use l4f_video::decoder::DecodedFrame;
use std::time::Instant;

pub struct Native {
    compressor: turbojpeg::Compressor,
    decompressor: turbojpeg::Decompressor,
}

/// The native view of one frame, and what each half cost.
pub struct NativeOut {
    pub rgb: Vec<u8>,
    /// to_jpeg_ycbcr + compress: the app's own cost per frame shown.
    pub jpeg_ms: f64,
}

impl Native {
    pub fn new() -> Result<Self, String> {
        let mut compressor = turbojpeg::Compressor::new().map_err(|e| format!("turbojpeg: {e}"))?;
        // mod.rs:1347: q90
        compressor
            .set_quality(90)
            .map_err(|e| format!("turbojpeg quality: {e}"))?;
        let decompressor = turbojpeg::Decompressor::new().map_err(|e| format!("turbojpeg: {e}"))?;
        Ok(Native {
            compressor,
            decompressor,
        })
    }

    pub fn view(&mut self, frame: &DecodedFrame) -> Result<NativeOut, String> {
        let started = Instant::now();
        let mut i420 = frame.i420_data.clone();
        l4f_video::to_jpeg_ycbcr(
            &mut i420,
            frame.width as usize,
            frame.height as usize,
            frame.full_range,
            frame.bt709,
        );
        let yuv = turbojpeg::YuvImage {
            pixels: i420.as_slice(),
            width: frame.width as usize,
            height: frame.height as usize,
            align: 1,
            subsamp: turbojpeg::Subsamp::Sub2x2,
        };
        let jpeg = self
            .compressor
            .compress_yuv_to_vec(yuv)
            .map_err(|e| format!("TurboJPEG encode: {e}"))?;
        let jpeg_ms = started.elapsed().as_secs_f64() * 1e3;
        let header = self
            .decompressor
            .read_header(&jpeg)
            .map_err(|e| format!("JPEG header: {e}"))?;
        let mut image = turbojpeg::Image {
            pixels: vec![0u8; header.width * header.height * 3],
            width: header.width,
            pitch: header.width * 3,
            height: header.height,
            format: turbojpeg::PixelFormat::RGB,
        };
        self.decompressor
            .decompress(&jpeg, image.as_deref_mut())
            .map_err(|e| format!("JPEG decode: {e}"))?;
        Ok(NativeOut {
            rgb: image.pixels,
            jpeg_ms,
        })
    }
}

/// `rgb` (`w` x `h`, RGB24) as a viewer shows it in a `bw` x `bh` box: scaled to fit with its shape
/// kept (lanczos, as the scorer's `ideal` reference), centred on black. The same picture when it
/// is the box's size.
pub fn fit_into(rgb: Vec<u8>, w: u32, h: u32, bw: u32, bh: u32) -> Result<Vec<u8>, String> {
    use ffmpeg_next::software::scaling;
    use ffmpeg_next::util::format::Pixel;
    use ffmpeg_next::util::frame::video::Video;
    if (w, h) == (bw, bh) {
        return Ok(rgb);
    }
    // As ffmpeg's force_original_aspect_ratio=decrease: the side that limits takes the box's
    let (fw, fh) = if w as u64 * bh as u64 > h as u64 * bw as u64 {
        (
            bw,
            ((h as u64 * bw as u64) as f64 / w as f64).round() as u32,
        )
    } else {
        (
            ((w as u64 * bh as u64) as f64 / h as f64).round() as u32,
            bh,
        )
    };
    let mut ctx = scaling::Context::get(
        Pixel::RGB24,
        w,
        h,
        Pixel::RGB24,
        fw,
        fh,
        scaling::Flags::LANCZOS | scaling::Flags::ACCURATE_RND,
    )
    .map_err(|e| format!("fit scaler: {e}"))?;
    let mut src = Video::new(Pixel::RGB24, w, h);
    let stride = src.stride(0);
    for (row, line) in rgb.chunks_exact(w as usize * 3).enumerate() {
        src.data_mut(0)[row * stride..row * stride + line.len()].copy_from_slice(line);
    }
    let mut dst = Video::new(Pixel::RGB24, fw, fh);
    ctx.run(&src, &mut dst).map_err(|e| format!("fit: {e}"))?;
    let mut out = vec![0u8; bw as usize * bh as usize * 3];
    let (ox, oy) = (((bw - fw) / 2) as usize, ((bh - fh) / 2) as usize);
    let ds = dst.stride(0);
    for row in 0..fh as usize {
        let at = ((oy + row) * bw as usize + ox) * 3;
        out[at..at + fw as usize * 3]
            .copy_from_slice(&dst.data(0)[row * ds..row * ds + fw as usize * 3]);
    }
    Ok(out)
}

/// The decoded frame as RGB24 by its own tags (BT.601 or BT.709 matrix, limited or full range).
pub fn decoded_rgb(frame: &DecodedFrame, rgb: &mut Vec<u8>) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (y_plane, rest) = frame.i420_data.split_at(w * h);
    let (u_plane, v_plane) = rest.split_at(cw * ch);
    let (kr, kb) = if frame.bt709 {
        (0.2126f32, 0.0722f32)
    } else {
        (0.299f32, 0.114f32)
    };
    let kg = 1.0 - kr - kb;
    let (y_off, y_scale, c_scale) = if frame.full_range {
        (0.0f32, 1.0f32 / 255.0, 1.0f32 / 255.0)
    } else {
        (16.0f32, 1.0f32 / 219.0, 1.0f32 / 224.0)
    };
    // R = Y + cr_r Cr; G = Y - cb_g Cb - cr_g Cr; B = Y + cb_b Cb (normalised, then x255)
    let cr_r = 2.0 * (1.0 - kr);
    let cb_b = 2.0 * (1.0 - kb);
    let cb_g = 2.0 * kb * (1.0 - kb) / kg;
    let cr_g = 2.0 * kr * (1.0 - kr) / kg;
    rgb.resize(w * h * 3, 0);
    let mut urow = vec![0f32; cw];
    let mut vrow = vec![0f32; cw];
    let to_u8 = |v: f32| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
    for y in 0..h {
        // Vertical triangle filter (centre-sited chroma): 3/4 of the near row, 1/4 of the far one
        let near = y / 2;
        let far = if y % 2 == 0 {
            near.saturating_sub(1)
        } else {
            (near + 1).min(ch - 1)
        };
        for x in 0..cw {
            let (a, b) = (near * cw + x, far * cw + x);
            urow[x] = 0.75 * u_plane[a] as f32 + 0.25 * u_plane[b] as f32;
            vrow[x] = 0.75 * v_plane[a] as f32 + 0.25 * v_plane[b] as f32;
        }
        let out = &mut rgb[y * w * 3..(y + 1) * w * 3];
        for x in 0..w {
            let n = x / 2;
            let f = if x % 2 == 0 {
                n.saturating_sub(1)
            } else {
                (n + 1).min(cw - 1)
            };
            let u = 0.75 * urow[n] + 0.25 * urow[f];
            let v = 0.75 * vrow[n] + 0.25 * vrow[f];
            let yy = (y_plane[y * w + x] as f32 - y_off) * y_scale;
            let cb = (u - 128.0) * c_scale;
            let cr = (v - 128.0) * c_scale;
            out[x * 3] = to_u8(yy + cr_r * cr);
            out[x * 3 + 1] = to_u8(yy - cb_g * cb - cr_g * cr);
            out[x * 3 + 2] = to_u8(yy + cb_b * cb);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(y: u8, u: u8, v: u8, full_range: bool, bt709: bool) -> DecodedFrame {
        DecodedFrame {
            width: 4,
            height: 4,
            i420_data: [vec![y; 16], vec![u; 4], vec![v; 4]].concat(),
            full_range,
            bt709,
        }
    }

    /// A picture of another shape fills the box as `object-fit: contain` shows it: a white 16x8
    /// in a 16x16 box is 16x8 of white between two black bars of 4 rows; one of the box's size is
    /// the same picture.
    #[test]
    fn a_picture_of_another_shape_is_letterboxed_into_the_box() {
        let white = vec![255u8; 16 * 8 * 3];
        let out = fit_into(white.clone(), 16, 8, 16, 16).expect("fits");
        assert_eq!(out.len(), 16 * 16 * 3);
        let row = |r: usize| &out[r * 16 * 3..(r + 1) * 16 * 3];
        assert!(
            (0..4).chain(12..16).all(|r| row(r).iter().all(|&c| c == 0)),
            "bars"
        );
        assert!(
            (5..11).all(|r| row(r).iter().all(|&c| c >= 250)),
            "the picture"
        );
        assert_eq!(fit_into(white.clone(), 16, 8, 16, 8).expect("same"), white);
    }

    #[test]
    fn limited_bt601_white_black_and_red() {
        let mut rgb = Vec::new();
        decoded_rgb(&solid(235, 128, 128, false, false), &mut rgb);
        assert_eq!(&rgb[..3], &[255, 255, 255]);
        decoded_rgb(&solid(16, 128, 128, false, false), &mut rgb);
        assert_eq!(&rgb[..3], &[0, 0, 0]);
        // BT.601 limited red: Y 81, Cb 90, Cr 240
        decoded_rgb(&solid(81, 90, 240, false, false), &mut rgb);
        assert!(
            rgb[0] >= 253 && rgb[1] <= 2 && rgb[2] <= 2,
            "{:?}",
            &rgb[..3]
        );
    }
}
