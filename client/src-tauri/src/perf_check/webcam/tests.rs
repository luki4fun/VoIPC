use super::*;

#[test]
fn the_webcam_step_measures_what_the_device_delivers_and_encodes_it_as_our_camera_does() {
    // The stand-in device: a grey 640x360 YUY2 picture every 10 ms
    let slot = PictureSlot::new();
    let (capture, _) = camera_capture::stand_in(slot.clone());
    let got = watch(&slot, Duration::from_millis(600), &|| false);
    drop(capture);
    assert_eq!((got.width, got.height), (640, 360));
    assert_eq!((got.pixels.as_str(), got.full_range), ("Yuyv", false));
    assert!(got.frames >= 20, "{} pictures", got.frames);
    assert!(got.fps > 40.0, "{} fps", got.fps);
    assert!(got.interval_ms.mean >= 5.0 && got.longest_gap_ms >= got.interval_ms.p95);
    assert_eq!(got.encoder_error, None);
    assert!(got.encode_ms.max > 0.0 && got.convert_ms.max > 0.0);
}

#[test]
fn a_device_that_closes_ends_the_step_with_what_it_had() {
    let slot = PictureSlot::new();
    slot.close();
    let started = Instant::now();
    let got = watch(&slot, Duration::from_secs(5), &|| false);
    assert!(started.elapsed() < Duration::from_secs(1), "not waited out");
    assert_eq!((got.frames, got.fps), (0, 0.0));
}

#[test]
fn a_call_that_starts_ends_the_webcam_step_at_once() {
    let slot = PictureSlot::new();
    let (capture, _) = camera_capture::stand_in(slot.clone());
    let calls = std::sync::atomic::AtomicU32::new(0);
    let started = Instant::now();
    // The third look finds a call
    let got = watch(&slot, Duration::from_secs(5), &|| {
        calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 2
    });
    drop(capture);
    assert!(got.call_started);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "not the whole 5 s"
    );
    assert!(got.frames <= 2);
}

#[test]
fn the_label_is_the_chosen_cameras_or_the_first() {
    let cam = |id: &str, label: &str| CameraDevice {
        id: id.into(),
        label: label.into(),
        facing: None,
    };
    let known = [cam("a", "Front"), cam("b", "Desk")];
    assert_eq!(label_of(&known, Some("b")), "Desk");
    assert_eq!(label_of(&known, None), "Front");
    assert_eq!(label_of(&known, Some("gone")), "");
    assert_eq!(label_of(&[], None), "");
}
