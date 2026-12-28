//! The picture sizes a peer's frame names, read before a decoder sees it, so one past what a
//! viewer shows is dropped unopened (`camera::frame_too_large`, the app's `view_queue`). Every
//! size in the frame is read, on any frame: each H.264 or H.265 parameter set, not the first
//! alone, each picture of a VP9 superframe, and a VP9 frame that is no keyframe and still names a
//! size. Reading one is l4f-video's `frame_size`, but for that last.
//!
//! What cannot be read passes, for the decoder's own limits. So do VP9 pictures put behind each
//! other without the index a superframe has: only a decoder knows where the first ends.

use l4f_video::frame_size::keyframe_size;
use l4f_video::Codec;

/// Whether any picture size `data` names is one `refused` says no to.
pub fn any(codec: Codec, data: &[u8], refused: impl Fn(u32, u32) -> bool) -> bool {
    let too_large = |size: Option<(u32, u32)>| size.is_some_and(|(w, h)| refused(w, h));
    match codec {
        Codec::H264 => units(data)
            .filter(|unit| unit.get(3).is_some_and(|header| header & 0x1F == 7))
            .any(|set| too_large(keyframe_size(codec, set))),
        Codec::H265 => units(data)
            .filter(|unit| unit.get(3).is_some_and(|header| (header >> 1) & 0x3F == 33))
            .any(|set| too_large(keyframe_size(codec, set))),
        Codec::Vp8 => too_large(keyframe_size(codec, data)),
        Codec::Vp9 => pictures(data).any(|picture| too_large(vp9_size(picture))),
    }
}

/// The units of an Annex B stream, each with its start code, up to the next one's.
fn units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = data
        .windows(3)
        .enumerate()
        .filter(|(_, w)| w[2] == 1 && w[1] == 0 && w[0] == 0)
        .map(|(at, _)| at)
        .peekable();
    std::iter::from_fn(move || {
        let start = starts.next()?;
        Some(&data[start..starts.peek().copied().unwrap_or(data.len())])
    })
}

/// The pictures of a VP9 frame: those its superframe index lists, or the frame itself.
fn pictures(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let sizes = superframe(data).unwrap_or_else(|| vec![data.len()]);
    let mut rest = data;
    sizes.into_iter().map(move |size| {
        let (picture, after) = rest.split_at(size.min(rest.len()));
        rest = after;
        picture
    })
}

/// The sizes in a superframe's index, its last bytes: a marker byte (0b110, a size's bytes less
/// one, how many pictures less one) at both ends of the sizes, each little-endian.
fn superframe(data: &[u8]) -> Option<Vec<usize>> {
    let marker = *data.last()?;
    if marker >> 5 != 0b110 {
        return None;
    }
    let (count, bytes) = ((marker & 7) as usize + 1, (marker >> 3 & 3) as usize + 1);
    let index = &data[data.len().checked_sub(2 + count * bytes)?..];
    if index[0] != marker {
        return None;
    }
    let size = |s: &[u8]| s.iter().rev().fold(0, |size, &b| size << 8 | b as usize);
    Some(index[1..index.len() - 1].chunks(bytes).map(size).collect())
}

/// The size a VP9 picture's uncompressed header names: a keyframe's, or that of another picture
/// that brings its own (intra only, or one that takes none of its references' sizes).
fn vp9_size(d: &[u8]) -> Option<(u32, u32)> {
    let mut bits = Bits { data: d, at: 0 };
    if bits.read(2)? != 0b10 {
        return None;
    }
    let profile = bits.read(1)? | bits.read(1)? << 1;
    if profile == 3 {
        bits.read(1)?;
    }
    if bits.flag()? {
        return None; // shows a picture from before
    }
    if !bits.flag()? {
        return keyframe_size(Codec::Vp9, d);
    }
    let (shown, resilient) = (bits.flag()?, bits.flag()?);
    let intra_only = !shown && bits.flag()?;
    if !resilient {
        bits.read(2)?; // reset_frame_context
    }
    if intra_only {
        if bits.read(24)? != 0x49_83_42 {
            return None;
        }
        if profile > 0 {
            if profile >= 2 {
                bits.read(1)?; // ten_or_twelve_bit
            }
            let rgb = bits.read(3)? == 7;
            // color_range without RGB; subsampling and a reserved bit in the odd profiles
            let odd = profile == 1 || profile == 3;
            bits.read(u32::from(!rgb) + if odd && !rgb { 3 } else { u32::from(odd) })?;
        }
        bits.read(8)?; // refresh_frame_flags
    } else {
        bits.read(8 + 3 * 4)?; // refresh_frame_flags, the three references
        for _ in 0..3 {
            if bits.flag()? {
                return None; // as large as that reference
            }
        }
    }
    Some((bits.read(16)? + 1, bits.read(16)? + 1))
}

/// Bits, most significant first.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn read(&mut self, n: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..n {
            let byte = *self.data.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        self.read(1).map(|bit| bit == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bits written most significant first.
    #[derive(Default)]
    struct Out(Vec<bool>);

    impl Out {
        fn bits(mut self, value: u32, n: u32) -> Self {
            self.0.extend((0..n).rev().map(|i| value >> i & 1 == 1));
            self
        }
        fn ue(self, value: u32) -> Self {
            let n = 32 - (value + 1).leading_zeros();
            self.bits(0, n - 1).bits(value + 1, n)
        }
        fn bytes(mut self) -> Vec<u8> {
            while !self.0.len().is_multiple_of(8) {
                self.0.push(false);
            }
            let byte = |c: &[bool]| c.iter().fold(0, |b, &bit| b << 1 | u8::from(bit));
            self.0.chunks(8).map(byte).collect()
        }
    }

    /// An H.264 parameter set (baseline) of a picture this many macroblocks wide and high.
    fn h264_set(wide: u32, high: u32) -> Vec<u8> {
        let set = Out::default()
            .bits(0x67, 8)
            .bits(66, 8)
            .bits(0xC028, 16)
            .ue(0)
            .ue(0)
            .ue(0)
            .ue(0)
            .ue(1)
            .bits(0, 1)
            .ue(wide - 1)
            .ue(high - 1)
            .bits(0b11, 2);
        [vec![0, 0, 0, 1], set.bytes()].concat()
    }

    /// An H.265 parameter set of a picture this wide and high.
    fn h265_set(wide: u32, high: u32) -> Vec<u8> {
        let mut set = Out::default().bits(0x4201, 16).bits(1, 8);
        for _ in 0..12 {
            set = set.bits(0xFF, 8);
        }
        let set = set.ue(0).ue(1).ue(wide).ue(high).bits(1, 1);
        [vec![0, 0, 0, 1], set.bytes()].concat()
    }

    /// A slice: no size in it.
    const SLICE: [u8; 8] = [0, 0, 1, 0x41, 0x9A, 0x24, 0x6C, 0x43];

    fn too_large(codec: Codec, data: &[u8]) -> bool {
        any(codec, data, |w, h| !l4f_video::frame_size::fits(w, h))
    }

    #[test]
    fn every_parameter_set_of_a_frame_is_read_not_the_first_alone() {
        for (codec, small, large) in [
            (Codec::H264, h264_set(80, 45), h264_set(256, 256)),
            (Codec::H265, h265_set(1280, 720), h265_set(4096, 4096)),
        ] {
            assert_eq!(
                keyframe_size(codec, &small),
                Some((1280, 720)),
                "the builder"
            );
            assert_eq!(
                keyframe_size(codec, &large),
                Some((4096, 4096)),
                "the builder"
            );
            assert!(!too_large(codec, &[&small[..], &SLICE].concat()));
            assert!(too_large(codec, &large));
            // The first set is the one the library looks at
            let behind = [&small[..], &SLICE, &large, &SLICE].concat();
            assert!(l4f_video::frame_size::keyframe_fits(codec, &behind));
            assert!(too_large(codec, &behind), "{codec:?}");
            assert!(!too_large(codec, &SLICE), "a frame that names none");
            assert!(!too_large(codec, &[]));
        }
    }

    /// A VP9 header, its start as `start` writes it, of a picture this wide and high.
    fn vp9(start: impl Fn(Out) -> Out, wide: u32, high: u32) -> Vec<u8> {
        start(Out::default().bits(0b1000, 4))
            .bits(wide - 1, 16)
            .bits(high - 1, 16)
            .bits(0xA5A5, 16)
            .bytes()
    }
    fn key(o: Out) -> Out {
        o.bits(0b0010, 4).bits(0x49_83_42, 24).bits(0b0010, 4)
    }
    fn intra_only(o: Out) -> Out {
        o.bits(0b01001, 5)
            .bits(0, 2)
            .bits(0x49_83_42, 24)
            .bits(1, 8)
    }
    fn own_size(o: Out) -> Out {
        o.bits(0b0110, 4)
            .bits(0, 2)
            .bits(1, 8)
            .bits(0, 12)
            .bits(0, 3)
    }
    fn as_its_reference(o: Out) -> Out {
        o.bits(0b0110, 4)
            .bits(0, 2)
            .bits(1, 8)
            .bits(0, 12)
            .bits(1, 1)
    }

    #[test]
    fn a_vp9_picture_that_is_no_keyframe_and_names_its_size_is_read_too() {
        for start in [key, intra_only, own_size] {
            assert_eq!(vp9_size(&vp9(start, 1280, 720)), Some((1280, 720)));
            assert!(!too_large(Codec::Vp9, &vp9(start, 1280, 720)));
            assert!(too_large(Codec::Vp9, &vp9(start, 8000, 8000)));
        }
        assert_eq!(vp9_size(&vp9(as_its_reference, 8000, 8000)), None);
        assert!(!too_large(Codec::Vp9, &[0x82]), "cut short");
    }

    #[test]
    fn every_picture_of_a_superframe_is_read() {
        let (small, large) = (vp9(key, 1280, 720), vp9(own_size, 8000, 8000));
        let frame = |pictures: &[&[u8]]| {
            // Two bytes a size
            let marker = 0b1100_1000 | (pictures.len() as u8 - 1);
            let sizes = pictures.iter().flat_map(|p| (p.len() as u16).to_le_bytes());
            let mut frame = pictures.concat();
            frame.push(marker);
            frame.extend(sizes);
            frame.push(marker);
            frame
        };
        assert!(!too_large(Codec::Vp9, &frame(&[&small, &small])));
        assert!(too_large(Codec::Vp9, &frame(&[&small, &large])));
        assert!(too_large(Codec::Vp9, &frame(&[&small, &small, &large])));
        // Sizes past the end of the frame are cut to it
        assert!(!too_large(
            Codec::Vp9,
            &[0x82, 0b1100_0000, 200, 0b1100_0000]
        ));
    }
}
