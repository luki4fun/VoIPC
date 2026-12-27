//! One Motion JPEG picture of a Linux camera as a picture the camera's frame path reads. Most USB
//! cameras send more than 640x480 at a fluid rate only as MJPEG.

use turbojpeg::{Decompressor, Image, PixelFormat, Subsamp, YuvImage};
use voipc_share::camera_send::CameraPixels;

use super::buffer::Dropped;

/// The camera's pictures decoded, one after another.
pub(super) struct Jpeg(Decompressor);

impl Jpeg {
    pub(super) fn new() -> Result<Self, String> {
        Decompressor::new()
            .map(Jpeg)
            .map_err(|e| format!("The camera's pictures cannot be read here ({e})."))
    }

    /// The picture in `jpeg`, packed tight at `width` x `height`, and its layout: JPEG's full
    /// range either way.
    pub(super) fn decode(
        &mut self,
        jpeg: &[u8],
        width: u32,
        height: u32,
    ) -> Result<(Vec<u8>, CameraPixels), Dropped> {
        // A copy: the driver may write into the buffer while it is read, and the picture's place
        // is made by the header read first
        let jpeg = jpeg.to_vec();
        let header = self.0.read_header(&jpeg).map_err(|_| Dropped::Corrupted)?;
        let (w, h) = (width as usize, height as usize);
        if (header.width, header.height) != (w, h) || w == 0 || h == 0 {
            return Err(Dropped::Short);
        }
        if !matches!(header.subsamp, Subsamp::Sub2x1 | Subsamp::Sub2x2) {
            // A layout no camera is known to send: as RGB, which every JPEG decodes to
            let mut out = vec![0; CameraPixels::Rgbx.len(width, height)];
            whole(self.0.decompress(
                &jpeg,
                Image {
                    pixels: out.as_mut_slice(),
                    width: w,
                    pitch: 4 * w,
                    height: h,
                    format: PixelFormat::RGBX,
                },
            ))?;
            return Ok((out, CameraPixels::Rgbx));
        }
        let len =
            turbojpeg::yuv_pixels_len(w, 1, h, header.subsamp).map_err(|_| Dropped::Corrupted)?;
        let mut out = vec![0; len];
        whole(self.0.decompress_to_yuv(
            &jpeg,
            YuvImage {
                pixels: out.as_mut_slice(),
                width: w,
                align: 1,
                height: h,
                subsamp: header.subsamp,
            },
        ))?;
        if header.subsamp == Subsamp::Sub2x1 {
            halve_chroma(&mut out, w, h);
        }
        Ok((out, CameraPixels::I420))
    }
}

/// The library's words for bytes too many before a picture's end marker.
const BEFORE_THE_END: &str = "extraneous bytes before marker 0xd9";

/// Whether a picture is whole. Many cameras put a few bytes too many before a picture's end,
/// which the library reports as an error though the picture is whole; any other report is a
/// picture with a part missing.
fn whole(decoded: turbojpeg::Result<()>) -> Result<(), Dropped> {
    match decoded {
        Ok(()) => Ok(()),
        Err(e) if e.to_string().contains(BEFORE_THE_END) => Ok(()),
        Err(_) => Err(Dropped::Corrupted),
    }
}

/// 4:2:2 planes to 4:2:0 in place: each two rows of colour become their mean.
fn halve_chroma(planes: &mut Vec<u8>, width: usize, height: usize) {
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    let luma = width * height;
    let mut to = luma;
    for plane in 0..2 {
        let from = luma + plane * cw * height;
        for row in 0..ch {
            let upper = from + 2 * row * cw;
            let lower = from + (2 * row + 1).min(height - 1) * cw;
            for x in 0..cw {
                planes[to + x] = planes[upper + x].midpoint(planes[lower + x]);
            }
            to += cw;
        }
    }
    planes.truncate(to);
}

#[cfg(test)]
mod tests;
