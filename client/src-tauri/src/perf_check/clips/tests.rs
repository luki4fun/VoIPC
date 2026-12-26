use super::*;
use l4f_video::encoder::Encoder;
use l4f_video::Codec;

#[test]
fn the_share_clip_starts_on_a_keyframe_a_decoder_can_start_on_and_the_rest_are_deltas() {
    // libx264 by name: the software encoder every machine has, as small as the test can make it
    let mut enc = Encoder::new(Codec::H264, 320, 180, 500, 60, Some("libx264")).unwrap();
    let (clip, figures) = share_clip(&mut enc, (320, 180), 60, 500, 30, &|| false).unwrap();
    assert_eq!((clip.frames.len(), clip.fps), (30, 60));
    assert!(clip.frames[0].key, "the first is a keyframe");
    let types = nal_types(&clip.frames[0].data);
    for t in [7, 8, 5] {
        assert!(types.contains(&t), "NAL {t} in the first frame: {types:?}");
    }
    assert!(
        clip.frames[1..].iter().all(|f| !f.key),
        "the rest are deltas"
    );
    assert!(clip.frames[1..]
        .iter()
        .all(|f| !nal_types(&f.data).contains(&5)));
    assert!(figures.key_params);
    assert_eq!(
        figures.delay, 0,
        "libx264 at zero latency answers each picture at once"
    );
    assert_eq!(
        (figures.width, figures.height, figures.frames),
        (320, 180, 30)
    );
    assert!(figures.encode_ms.max > 0.0 && figures.convert_ms.max > 0.0);
    assert_eq!(figures.key_bytes, clip.frames[0].data.len());
    assert!(figures.mean_bytes > 0 && figures.mean_bytes < figures.key_bytes);
}

#[test]
fn the_camera_clip_goes_through_the_cameras_own_open_and_converter() {
    let mut enc =
        <Encoder as CameraEncoder>::open_camera(VideoCodec::H264, 320, 180, 600, 30).unwrap();
    let (clip, figures) = camera_clip(&mut enc, (320, 180), 30, 600, 12, &|| false).unwrap();
    assert_eq!(clip.frames.len(), 12);
    assert!(clip.frames[0].key && starts_a_stream(&clip.frames[0].data));
    assert!(clip.frames[1..].iter().all(|f| !f.key));
    assert!(figures.key_params);
    // At the rung's size: a source no larger than it is never scaled
    assert_eq!((figures.width, figures.height), (320, 180));
}

/// A `stopped` that says yes from its `after`-th ask on, counting the asks.
fn stop_after(after: usize) -> (std::rc::Rc<std::cell::Cell<usize>>, impl Fn() -> bool) {
    let asked = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = asked.clone();
    (asked, move || {
        count.set(count.get() + 1);
        count.get() > after
    })
}

#[test]
fn a_stop_between_pictures_ends_the_clip_early() {
    // perf_check_stop, or a call that starts, during the encode step: five pictures, then out
    let mut enc = Encoder::new(Codec::H264, 320, 180, 500, 60, Some("libx264")).unwrap();
    let (asked, stopped) = stop_after(5);
    let err = share_clip(&mut enc, (320, 180), 60, 500, 240, &stopped)
        .err()
        .expect("stopped");
    assert!(err.is::<Stopped>(), "{err:#}");
    assert_eq!(err.to_string(), "stopped");
    assert_eq!(
        asked.get(),
        6,
        "asked before each picture, none after the stop"
    );

    let mut enc =
        <Encoder as CameraEncoder>::open_camera(VideoCodec::H264, 320, 180, 600, 30).unwrap();
    let (asked, stopped) = stop_after(3);
    let err = camera_clip(&mut enc, (320, 180), 30, 600, 60, &stopped)
        .err()
        .expect("stopped");
    assert!(err.is::<Stopped>());
    assert_eq!(asked.get(), 4);
}

#[test]
fn a_frame_names_its_nal_units_behind_three_and_four_byte_start_codes() {
    let key = [
        0, 0, 0, 1, 0x67, 0xAA, 0, 0, 1, 0x68, 0xBB, 0, 0, 1, 0x65, 0x88, 0x80,
    ];
    assert_eq!(nal_types(&key), [7, 8, 5]);
    assert!(starts_a_stream(&key));
    let delta = [0, 0, 0, 1, 0x41, 0x9A];
    assert_eq!(nal_types(&delta), [1]);
    assert!(!starts_a_stream(&delta));
    // An IDR without its parameter sets is no start
    assert!(!starts_a_stream(&[0, 0, 1, 0x65, 0x88]));
    assert!(nal_types(&[0, 0, 1]).is_empty());
}

#[test]
fn the_share_is_opened_at_the_rate_a_1080p60_text_share_starts_its_top_level_at() {
    // 5000 kbps at 1080p, +50 % at 60 fps; level 0 of "Text & slides" keeps all of it
    assert_eq!(share_rate(), 7500);
    let r = camera_rung();
    assert_eq!((r.width, r.height, r.fps, r.kbps), (960, 540, 30, 850));
}
