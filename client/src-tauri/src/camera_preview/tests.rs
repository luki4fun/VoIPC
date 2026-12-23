use super::*;

fn frame(width: u32, height: u32, data: usize) -> CameraFrame {
    CameraFrame {
        data: vec![0x80; data],
        width,
        height,
        pixels: CameraPixels::Yuyv,
        full_range: false,
        at: Instant::now(),
    }
}

/// `p` ready for its next picture, as if the interval had passed.
fn next(p: &mut OwnPreview) -> &mut OwnPreview {
    p.at = None;
    p
}

#[test]
fn a_picture_becomes_a_jpeg_at_most_every_interval() {
    let mut p = OwnPreview::default();
    let f = frame(640, 360, CameraPixels::Yuyv.len(640, 360));
    let shown = p.show(&f).expect("a picture");
    assert!(shown.starts_with("data:image/jpeg;base64,"));
    assert!(p.show(&f).is_none(), "within the interval");
}

#[test]
fn no_picture_is_made_while_nothing_shows_it_and_the_first_comes_at_once_when_something_does() {
    let mut p = OwnPreview::default();
    let f = frame(640, 360, CameraPixels::Yuyv.len(640, 360));
    assert!(p.show_if(false, &f).is_none());
    assert!(p.jpeg.is_none(), "nothing was compressed");
    assert!(p.show_if(true, &f).is_some());
}

#[test]
fn a_page_that_never_says_still_gets_its_picture() {
    assert!(SHOWN.load(Ordering::Relaxed));
}

#[test]
fn a_picture_no_converter_takes_is_not_tried_again_until_it_changes() {
    let mut p = OwnPreview::default();
    assert!(p.show(&frame(0, 0, 0)).is_none());
    let shape = p.unconvertible.expect("remembered");
    assert!(next(&mut p).show(&frame(0, 0, 0)).is_none());
    assert_eq!(p.unconvertible, Some(shape));
    // Another picture is tried, and shown
    let f = frame(640, 360, CameraPixels::Yuyv.len(640, 360));
    assert!(next(&mut p).show(&f).is_some());
}

#[test]
fn a_picture_that_does_not_convert_is_said_once_and_the_next_shown() {
    let mut p = OwnPreview::default();
    assert!(p.show(&frame(640, 360, 8)).is_none(), "too short");
    assert!(p.warned);
    let f = frame(640, 360, CameraPixels::Yuyv.len(640, 360));
    assert!(next(&mut p).show(&f).is_some());
}
