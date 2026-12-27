//! A camera's pictures without FFmpeg, which Android's build has none of: an I420 picture to
//! another size, at the limited range the encoder's stream says it has, or at the full one our own
//! preview's JPEG takes as it is.

use crate::camera_send::{limited_tables, CameraFrame, CameraPixels};

/// What a picture is converted to; both are tight I420 in the BT.601 matrix.
#[allow(clippy::upper_case_acronyms)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pixel {
    /// Limited range: the encoder's.
    YUV420P,
    /// Full range: JPEG's.
    YUVJ420P,
}

/// A converted picture: a tight I420 one.
pub struct Picture {
    data: Vec<u8>,
    width: u32,
    height: u32,
}

impl Picture {
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }
}

/// One side scaled: for each pixel out, the first one in it covers and how much of each from
/// there it takes, in 256ths that sum to 256 (an area average, so a picture made much smaller
/// does not shimmer).
struct Side {
    taps: Vec<(usize, Vec<u16>)>,
    /// The same with three shares each, where no pixel out covers more (down to half the size):
    /// twice as fast, and most of what a phone's camera thread does.
    three: Option<Vec<(usize, [u16; 3])>>,
}

impl Side {
    fn new(from: usize, to: usize) -> Self {
        let step = from as f64 / to as f64;
        let taps: Vec<(usize, Vec<u16>)> = (0..to)
            .map(|i| {
                let (start, end) = (i as f64 * step, (i + 1) as f64 * step);
                let first = (start as usize).min(from - 1);
                let last = (end.ceil() as usize).clamp(first + 1, from);
                let mut given = 0u16;
                let shares = (first..last)
                    .map(|s| {
                        // Rounded as a running sum, so the shares always sum to 256
                        let upto = if s + 1 == last {
                            256
                        } else {
                            (((s + 1) as f64 - start) / step * 256.0).round() as u16
                        };
                        let share = upto - given;
                        given = upto;
                        share
                    })
                    .collect();
                (first, shares)
            })
            .collect();
        let three = taps
            .iter()
            .map(|(first, shares)| {
                // At the edge from further in, so all three are pixels of the picture
                let at = (*first).min(from.checked_sub(3)?);
                let mut all = [0; 3];
                all.get_mut(first - at..first - at + shares.len())?
                    .copy_from_slice(shares);
                Some((at, all))
            })
            .collect();
        Side { taps, three }
    }

    /// One line scaled, a pixel for each in `out`, each times 256.
    fn line(&self, line: &[u8], out: &mut [u16]) {
        if let Some(three) = &self.three {
            for (out, (at, shares)) in out.iter_mut().zip(three) {
                let v = &line[*at..*at + 3];
                *out = shares[0] * u16::from(v[0])
                    + shares[1] * u16::from(v[1])
                    + shares[2] * u16::from(v[2]);
            }
            return;
        }
        for (out, (first, shares)) in out.iter_mut().zip(&self.taps) {
            *out = shares
                .iter()
                .zip(&line[*first..])
                .map(|(&share, &v)| share * u16::from(v))
                .sum();
        }
    }
}

/// One plane from `src` (`width` wide) to `out`, through `across` and `down`.
fn scale_plane(src: &[u8], width: usize, across: &Side, down: &Side, out: &mut Vec<u8>) {
    let wide = across.taps.len();
    let mut rows = vec![0u16; src.len() / width * wide];
    for (line, row) in src.chunks_exact(width).zip(rows.chunks_exact_mut(wide)) {
        across.line(line, row);
    }
    let mut sums = vec![0u32; wide];
    for (first, shares) in &down.taps {
        sums.fill(1 << 15);
        for (&share, line) in shares.iter().zip(rows[first * wide..].chunks_exact(wide)) {
            for (sum, &v) in sums.iter_mut().zip(line) {
                *sum += u32::from(share) * u32::from(v);
            }
        }
        out.extend(sums.iter().map(|&s| (s >> 16) as u8));
    }
}

/// The device's I420 picture to another size and range: `camera_send::sws`'s twin.
pub struct CameraConverter {
    src: (u32, u32),
    full_range: bool,
    out_format: Pixel,
    /// Luma's sides, then the chroma planes'.
    sides: [(Side, Side); 2],
    output: Picture,
    tables: ([u8; 256], [u8; 256]),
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
        anyhow::ensure!(
            pixels == CameraPixels::I420,
            "no converter for {pixels:?} here"
        );
        anyhow::ensure!(
            src.0 > 0 && src.1 > 0 && dst.0 > 0 && dst.1 > 0,
            "an empty picture ({src:?} to {dst:?})"
        );
        let sides = |half: bool| {
            let side = |from: u32, to: u32| {
                let of = |n: u32| (if half { n.div_ceil(2) } else { n }) as usize;
                Side::new(of(from), of(to))
            };
            (side(src.0, dst.0), side(src.1, dst.1))
        };
        Ok(CameraConverter {
            src,
            full_range,
            out_format,
            sides: [sides(false), sides(true)],
            output: Picture {
                data: Vec::with_capacity(CameraPixels::I420.len(dst.0, dst.1)),
                width: dst.0,
                height: dst.1,
            },
            tables: limited_tables(),
        })
    }

    /// Whether it converts `frame` to `out_format` at `dst`.
    pub fn fits(&self, frame: &CameraFrame, dst: (u32, u32), out_format: Pixel) -> bool {
        self.src == (frame.width, frame.height)
            && frame.pixels == CameraPixels::I420
            && self.full_range == frame.full_range
            && (self.output.width, self.output.height) == dst
            && self.out_format == out_format
    }

    /// `frame` converted: the output picture, valid until the next call.
    pub fn convert(&mut self, frame: &CameraFrame) -> anyhow::Result<&mut Picture> {
        let (w, h) = (self.src.0 as usize, self.src.1 as usize);
        let need = frame.pixels.len(frame.width, frame.height);
        anyhow::ensure!(
            (frame.width, frame.height) == self.src && frame.data.len() >= need,
            "camera picture too short ({} < {need})",
            frame.data.len()
        );
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let (luma, chroma) = frame.data[..need].split_at(w * h);
        let out = &mut self.output.data;
        out.clear();
        let (dw, dh) = (self.output.width as usize, self.output.height as usize);
        if (w, h) == (dw, dh) {
            out.extend_from_slice(&frame.data[..need]);
        } else {
            let [y, c] = &self.sides;
            scale_plane(luma, w, &y.0, &y.1, out);
            for plane in chroma.chunks_exact(cw * ch) {
                scale_plane(plane, cw, &c.0, &c.1, out);
            }
        }
        match (self.full_range, self.out_format) {
            (true, Pixel::YUV420P) => {
                let (luma, chroma) = &self.tables;
                let (y, c) = self.output.data.split_at_mut(dw * dh);
                y.iter_mut().for_each(|v| *v = luma[*v as usize]);
                c.iter_mut().for_each(|v| *v = chroma[*v as usize]);
            }
            (false, Pixel::YUVJ420P) => {
                l4f_video::to_jpeg_ycbcr(&mut self.output.data, dw, dh, false, false);
            }
            _ => {}
        }
        Ok(&mut self.output)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn frame(width: u32, height: u32, data: Vec<u8>, full_range: bool) -> CameraFrame {
        CameraFrame {
            data,
            width,
            height,
            pixels: CameraPixels::I420,
            full_range,
            at: Instant::now(),
        }
    }

    fn flat(width: u32, height: u32, y: u8, u: u8, v: u8, full_range: bool) -> CameraFrame {
        let c = (width.div_ceil(2) * height.div_ceil(2)) as usize;
        let mut data = vec![y; (width * height) as usize];
        data.extend(std::iter::repeat_n(u, c));
        data.extend(std::iter::repeat_n(v, c));
        frame(width, height, data, full_range)
    }

    /// The first byte of each plane of `f` at `dst`.
    fn planes(f: &CameraFrame, dst: (u32, u32), format: Pixel) -> (u8, u8, u8) {
        let src = (f.width, f.height);
        let mut c = CameraConverter::new(f.pixels, f.full_range, src, dst, format).unwrap();
        let out = c.convert(f).unwrap();
        assert_eq!(out.data().len(), CameraPixels::I420.len(dst.0, dst.1));
        let (y, chroma) = out.data().split_at((dst.0 * dst.1) as usize);
        (y[0], chroma[0], chroma[chroma.len() / 2])
    }

    #[test]
    fn a_phones_full_range_picture_goes_out_at_limited_range_and_shows_as_it_is() {
        let to = (352, 640);
        let black = flat(480, 640, 0, 128, 128, true);
        assert_eq!(planes(&black, to, Pixel::YUV420P), (16, 128, 128));
        assert_eq!(planes(&black, to, Pixel::YUVJ420P), (0, 128, 128));
        let bright = flat(480, 640, 255, 0, 255, true);
        assert_eq!(planes(&bright, to, Pixel::YUV420P), (235, 16, 240));
        assert_eq!(planes(&bright, to, Pixel::YUVJ420P), (255, 0, 255));
        // A limited one the other way round
        let black = flat(480, 640, 16, 128, 128, false);
        assert_eq!(planes(&black, to, Pixel::YUV420P), (16, 128, 128));
        assert_eq!(planes(&black, to, Pixel::YUVJ420P), (0, 128, 128));
    }

    #[test]
    fn a_smaller_picture_is_the_average_of_what_it_covers() {
        // Stripes one pixel wide: half the width is their grey, not one of them
        let (w, h) = (64u32, 32u32);
        let stripes = (0..w * h).map(|i| if i % 2 == 0 { 0 } else { 200 });
        let mut data: Vec<u8> = stripes.collect();
        data.extend(vec![128; 2 * (w * h / 4) as usize]);
        let f = frame(w, h, data, true);
        let mut c =
            CameraConverter::new(f.pixels, true, (w, h), (w / 2, h / 2), Pixel::YUVJ420P).unwrap();
        let out = c.convert(&f).unwrap();
        assert!(out.data()[..(w * h / 4) as usize].iter().all(|&v| v == 100));
    }

    #[test]
    fn the_three_share_line_is_the_general_one() {
        let line: Vec<u8> = (0..1280).map(|i| (i * 31 % 251) as u8).collect();
        let scaled = |side: &Side, from: usize| {
            let mut out = vec![0; side.taps.len()];
            side.line(&line[..from], &mut out);
            out
        };
        for (from, to) in [
            (1280, 1280),
            (1280, 960),
            (1024, 960),
            (360, 352),
            (640, 320),
            (3, 2),
        ] {
            let mut side = Side::new(from, to);
            let fast = scaled(&side, from);
            assert!(side.three.take().is_some(), "{from} to {to}");
            assert_eq!(fast, scaled(&side, from), "{from} to {to}");
        }
        // Smaller than half, or a picture under three pixels wide: the general one
        assert!(Side::new(1280, 320).three.is_none());
        assert!(Side::new(2, 1).three.is_none());
    }

    #[test]
    fn the_same_size_is_the_same_picture_and_a_ramp_stays_one() {
        let (w, h) = (48u32, 32u32);
        let ramp = |w: u32, h: u32| -> Vec<u8> {
            let of = |w: u32, h: u32| (0..h).flat_map(move |_| (0..w).map(move |x| (x * 5) as u8));
            of(w, h).chain(of(w / 2, h)).collect()
        };
        let f = frame(w, h, ramp(w, h), true);
        let mut same =
            CameraConverter::new(f.pixels, true, (w, h), (w, h), Pixel::YUVJ420P).unwrap();
        assert_eq!(same.convert(&f).unwrap().data(), f.data);
        // Two thirds: still rises from edge to edge, no step twice another
        let mut less =
            CameraConverter::new(f.pixels, true, (w, h), (32, 32), Pixel::YUVJ420P).unwrap();
        let out = less.convert(&f).unwrap();
        for pair in out.data()[..32].windows(2) {
            let step = i32::from(pair[1]) - i32::from(pair[0]);
            assert!((6..=9).contains(&step), "{:?}", &out.data()[..32]);
        }
    }

    #[test]
    fn a_short_picture_or_another_layout_is_refused_not_read_past() {
        let mut c =
            CameraConverter::new(CameraPixels::I420, true, (64, 36), (32, 16), Pixel::YUV420P)
                .unwrap();
        assert!(c.convert(&frame(64, 36, vec![0; 100], true)).is_err());
        assert!(c
            .convert(&flat(32, 16, 1, 1, 1, true))
            .is_err_and(|e| e.to_string().contains("too short")));
        assert!(
            CameraConverter::new(CameraPixels::Nv12, true, (64, 36), (32, 16), Pixel::YUV420P)
                .is_err()
        );
    }
}
