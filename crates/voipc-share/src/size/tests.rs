use super::*;

const P480: (u32, u32) = (854, 480);
const P720: (u32, u32) = (1280, 720);
const P1080: (u32, u32) = (1920, 1080);

#[test]
fn a_source_that_fits_its_tier_goes_out_at_its_own_size() {
    assert_eq!(send_size((1920, 1080), P1080), (1920, 1080));
    // 16:10, within the slack: 1:1, not bent into 16:9 (FA-2 F9: a circle 1.111 wide)
    assert_eq!(send_size((1920, 1200), P1080), (1920, 1200));
    // A window smaller than the box: never scaled up
    assert_eq!(send_size((1280, 720), P1080), (1280, 720));
    assert_eq!(send_size((800, 600), P720), (800, 600));
    assert_eq!(send_size((640, 1000), P720), (640, 1000));
}

#[test]
fn a_larger_source_is_scaled_to_the_tiers_pixels_with_its_shape() {
    assert_eq!(send_size((3840, 2160), P1080), (1920, 1080));
    assert_eq!(send_size((2560, 1440), P1080), (1920, 1080));
    assert_eq!(send_size((3840, 2160), P720), (1280, 720));
    assert_eq!(send_size((1920, 1080), P720), (1280, 720));
    // 21:9 and 16:10 over the budget: the shape kept, the pixels the box's
    for (src, tier) in [
        ((2560u32, 1080u32), P1080),
        ((3440, 1440), P1080),
        ((5120, 1440), P1080),
        ((2560, 1600), P1080),
        ((1920, 1200), P720),
        ((1920, 1080), P480),
        ((1080, 1920), P720),
    ] {
        let (w, h) = send_size(src, tier);
        let shape = |a: u32, b: u32| a as f64 / b as f64;
        // Within the two pixels lost to rounding down to even
        assert!(
            (shape(w, h) - shape(src.0, src.1)).abs() <= shape(w, h) * 2.0 / h.min(w) as f64,
            "{src:?} at {tier:?} -> {w}x{h}"
        );
        assert!(w <= src.0 && h <= src.1, "{src:?} -> {w}x{h}: scaled up");
        assert!(
            w as f64 * h as f64 <= tier.0 as f64 * tier.1 as f64,
            "{src:?} at {tier:?} -> {w}x{h}: over the box's pixels"
        );
    }
    assert_eq!(send_size((2560, 1080), P1080), (2216, 934));
    // A long, thin window within the pixels: its long side to MAX_SIDE
    assert_eq!(send_size((8192, 64), P1080), (4096, 32));
}

#[test]
fn every_side_is_even_and_an_odd_source_is_cropped_not_resampled() {
    assert_eq!(send_size((1365, 767), P1080), (1364, 766));
    assert_eq!(converter_source((1365, 767), (1364, 766)), (1364, 766));
    assert_eq!(converter_source((1920, 1080), (1920, 1080)), (1920, 1080));
    // Scaled: the converter reads the whole source
    assert_eq!(converter_source((3841, 2161), (1920, 1080)), (3841, 2161));
    // Degenerate sources: never past the source's own pixels
    assert_eq!(send_size((1, 1), P720), (2, 2));
    assert_eq!(converter_source((1, 1), (2, 2)), (1, 1));
    for w in 1..300u32 {
        let (sw, sh) = send_size((w, w * 3 / 2 + 1), P480);
        assert!(sw % 2 == 0 && sh % 2 == 0, "{w}: {sw}x{sh}");
    }
}

#[cfg(not(target_os = "android"))]
#[test]
fn every_size_sent_fits_the_viewers_decode_cap() {
    // As the codecs store them, aligned up to 16 (l4f-video's own test for the presets)
    for tier in [P480, P720, P1080] {
        for src in [
            (1920, 1200),
            (2150, 1200),
            (2560, 1080),
            (5120, 1440),
            (7680, 2160),
            (1080, 1920),
            (8192, 64),
        ] {
            let (w, h) = send_size(src, tier);
            assert!(
                l4f_video::frame_size::fits(w.div_ceil(16) * 16, h.div_ceil(16) * 16),
                "{src:?} at {tier:?} -> {w}x{h}"
            );
        }
    }
}

/// The sharer's own preview is drawn at the size its box shows, in steps: the floating card
/// (280 px wide) no longer costs a full-size JPEG ten times a second.
#[test]
fn the_preview_is_no_wider_than_its_box_in_steps_and_never_larger_than_the_stream() {
    let hd = (1920, 1080);
    assert_eq!(preview_size(hd, 0), hd, "not said: the stream's own size");
    assert_eq!(preview_size(hd, 280), (320, 180), "the floating card");
    assert_eq!(preview_size(hd, 321), (480, 270), "up to the next step");
    assert_eq!(preview_size(hd, 640), (640, 360));
    assert_eq!(preview_size(hd, 1900), hd, "big: the stream as it goes out");
    assert_eq!(preview_size(hd, 5000), hd, "never larger than the stream");
    assert_eq!(preview_size((854, 480), 2000), (854, 480));
    // Its shape kept, both sides even
    assert_eq!(preview_size((1920, 1200), 640), (640, 400));
    assert_eq!(preview_size((1080, 1920), 320), (320, 568));
    for wanted in 1..2000u32 {
        let (w, h) = preview_size((1366, 768), wanted);
        assert!(
            w % 2 == 0 && h % 2 == 0 && w <= 1366 && h <= 768,
            "{wanted}: {w}x{h}"
        );
    }
}
