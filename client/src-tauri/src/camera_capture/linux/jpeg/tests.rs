use super::*;
use turbojpeg::Compressor;

/// A picture of `w` x `h` as a camera's JPEG: grey growing brighter to the right, one colour.
fn picture(w: usize, h: usize, subsamp: Subsamp) -> Vec<u8> {
    let rgb: Vec<u8> = (0..h)
        .flat_map(|_| (0..w).flat_map(|x| [(x * 255 / w) as u8, 40, 200]))
        .collect();
    let mut c = Compressor::new().unwrap();
    c.set_quality(95).unwrap();
    c.set_subsamp(subsamp).unwrap();
    c.compress_to_vec(Image {
        pixels: rgb.as_slice(),
        width: w,
        pitch: 3 * w,
        height: h,
        format: PixelFormat::RGB,
    })
    .unwrap()
}

/// What the picture decodes to, 4:2:0 as itself.
fn wanted(w: usize, h: usize) -> Vec<u8> {
    let jpeg = picture(w, h, Subsamp::Sub2x2);
    turbojpeg::decompress_to_yuv(&jpeg).map(|_| ()).unwrap();
    Jpeg::new()
        .unwrap()
        .decode(&jpeg, w as u32, h as u32)
        .unwrap()
        .0
}

#[test]
fn a_cameras_picture_is_read_as_i420_in_either_layout_cameras_send() {
    let mut jpeg = Jpeg::new().unwrap();
    for (w, h) in [(64, 48), (1280, 720), (62, 46)] {
        let (got, pixels) = jpeg
            .decode(&picture(w, h, Subsamp::Sub2x1), w as u32, h as u32)
            .unwrap();
        assert_eq!(pixels, CameraPixels::I420);
        assert_eq!(got.len(), CameraPixels::I420.len(w as u32, h as u32));
        // The same picture either way, but for the two compressions' rounding
        let want = wanted(w, h);
        let off = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(off <= Some(12), "{w}x{h}: {off:?}");
    }
}

#[test]
fn a_layout_cameras_do_not_send_is_read_as_rgb() {
    let (got, pixels) = Jpeg::new()
        .unwrap()
        .decode(&picture(64, 48, Subsamp::None), 64, 48)
        .unwrap();
    assert_eq!(pixels, CameraPixels::Rgbx);
    assert_eq!(got.len(), pixels.len(64, 48));
    assert!(got[2] > 180 && got[1] < 60, "blue is blue: {:?}", &got[..4]);
}

#[test]
fn bytes_too_many_at_the_end_cost_nothing_and_a_picture_cut_off_is_dropped() {
    let whole = picture(64, 48, Subsamp::Sub2x1);
    let mut jpeg = Jpeg::new().unwrap();
    // Before the end marker, as several webcams send them
    let mut padded = whole.clone();
    let end = padded.len() - 2;
    padded.splice(end..end, [0x11; 7]);
    assert!(jpeg.decode(&padded, 64, 48).is_ok());
    // Half a picture (a transfer that broke off), no picture, and another size than agreed
    let cut = picture(640, 480, Subsamp::Sub2x1);
    assert_eq!(
        jpeg.decode(&cut[..cut.len() / 2], 640, 480),
        Err(Dropped::Corrupted)
    );
    assert_eq!(jpeg.decode(&[], 64, 48), Err(Dropped::Corrupted));
    assert_eq!(jpeg.decode(&whole, 128, 48), Err(Dropped::Short));
    // The next whole one is read again
    assert!(jpeg.decode(&whole, 64, 48).is_ok());
}
