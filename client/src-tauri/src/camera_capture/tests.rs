use super::*;
use voipc_share::camera_send::CameraPixels;

fn picture(n: u8) -> CameraFrame {
    CameraFrame {
        data: vec![n; 8],
        width: 2,
        height: 2,
        pixels: CameraPixels::Yuyv,
        full_range: false,
        at: Instant::now(),
    }
}

#[test]
fn the_slot_hands_over_the_newest_picture_and_nothing_once_closed() {
    let slot = PictureSlot::new();
    slot.put(picture(1));
    slot.put(picture(2));
    assert_eq!(slot.take(Duration::ZERO).map(|f| f.data[0]), Some(2));
    assert!(slot.take(Duration::from_millis(5)).is_none(), "taken once");
    slot.put(picture(3));
    slot.close();
    assert!(slot.take(Duration::ZERO).is_none(), "closed: nothing more");
    assert!(!slot.is_open());
}

#[test]
fn a_closed_slot_wakes_a_waiting_take_at_once() {
    let slot = PictureSlot::new();
    let waiter = std::thread::spawn({
        let slot = slot.clone();
        move || {
            let started = Instant::now();
            let got = slot.take(Duration::from_secs(5));
            (got.is_none(), started.elapsed())
        }
    });
    std::thread::sleep(Duration::from_millis(20));
    slot.close();
    let (none, waited) = waiter.join().unwrap();
    assert!(none);
    assert!(waited < Duration::from_secs(1), "{waited:?}");
}

#[test]
fn dropping_a_capture_closes_its_device_before_it_returns() {
    // Privacy rule 3: the device's thread has ended when the drop returns
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in(slot.clone());
    assert!(slot.take(Duration::from_secs(1)).is_some(), "it delivers");
    assert!(capture.alive());
    drop(capture);
    assert!(closed.load(Ordering::Relaxed));
    assert!(!slot.is_open());
}

/// Waits up to `within` for `cond`; whether it came.
fn came_within(within: Duration, cond: impl Fn() -> bool) -> bool {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cond()
}

#[test]
fn a_close_apart_returns_at_once_and_says_when_the_device_closed() {
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in_stalling(slot, Duration::from_millis(150));
    let said = Arc::new(Mutex::new(None));
    let started = Instant::now();
    close_apart(capture, Duration::from_secs(2), {
        let (said, closed) = (said.clone(), closed.clone());
        move |in_time| *said.lock().unwrap() = Some((in_time, closed.load(Ordering::Relaxed)))
    });
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "the caller is not held"
    );
    assert!(!closed.load(Ordering::Relaxed));
    assert!(came_within(Duration::from_secs(2), || said
        .lock()
        .unwrap()
        .is_some()));
    assert_eq!(
        *said.lock().unwrap(),
        Some((true, true)),
        "said once the device closed, never before"
    );
}

#[test]
fn a_stalled_device_is_left_behind_after_the_bound_and_still_closes() {
    // A camera driver that does not let go (cam-b review F1): the camera is said off after the
    // bound, and the device closes whenever it can
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in_stalling(slot, Duration::from_millis(400));
    let said = Arc::new(Mutex::new(None));
    let started = Instant::now();
    close_apart(capture, Duration::from_millis(100), {
        let said = said.clone();
        move |in_time| *said.lock().unwrap() = Some((in_time, started.elapsed()))
    });
    assert!(came_within(Duration::from_secs(1), || said
        .lock()
        .unwrap()
        .is_some()));
    let (in_time, at) = said.lock().unwrap().unwrap();
    assert!(!in_time);
    assert!(at < Duration::from_millis(350), "said at the bound: {at:?}");
    assert!(!closed.load(Ordering::Relaxed), "still closing then");
    assert!(came_within(Duration::from_secs(2), || closed.load(Ordering::Relaxed)));
}

#[test]
fn a_capture_drop_unblocks_its_read_before_it_waits() {
    // Windows: the source is shut down from the dropping thread, so a read waiting on a stalled
    // camera returns and the capture thread can end
    let slot = PictureSlot::new();
    let stop = Arc::new(AtomicBool::new(false));
    let unblocked = Arc::new(AtomicBool::new(false));
    let thread = std::thread::spawn({
        let unblocked = unblocked.clone();
        move || {
            // A read that returns only once unblocked
            while !unblocked.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });
    let capture = Capture::new(stop, thread, slot).unblocked_by({
        let unblocked = unblocked.clone();
        move || unblocked.store(true, Ordering::Relaxed)
    });
    let started = Instant::now();
    drop(capture);
    assert!(unblocked.load(Ordering::Relaxed));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_chosen_camera_that_is_gone_is_refused_never_swapped_for_another() {
    let ids = ["usb-cam", "laptop-cam"];
    assert_eq!(choose(ids, Some("laptop-cam")), Ok(1));
    assert_eq!(choose(ids, None), Ok(0), "the system's choice: the first");
    assert_eq!(choose(ids, Some("unplugged")), Err(GONE.to_string()));
    assert_eq!(choose([], None), Err("No camera was found.".to_string()));
}

#[test]
fn a_windows_without_media_foundation_is_not_ready_in_words() {
    let mut asked = Vec::new();
    let all = libraries_ready(
        &MEDIA_FOUNDATION,
        |dll| {
            asked.push(dll.to_string());
            true
        },
        NO_MEDIA_FOUNDATION,
    );
    assert_eq!(all, Ok(()));
    assert_eq!(asked, MEDIA_FOUNDATION, "each of the three is asked for");
    for gone in MEDIA_FOUNDATION {
        assert_eq!(
            libraries_ready(&MEDIA_FOUNDATION, |dll| dll != gone, NO_MEDIA_FOUNDATION),
            Err(NO_MEDIA_FOUNDATION),
            "{gone} missing"
        );
    }
}

#[test]
fn the_exe_delay_loads_what_the_camera_asks_for_and_the_audit_takes_it_as_windows() {
    // A library the camera probes but the exe imports plainly would stop the app on a Windows
    // N edition; one delay-loaded but not probed would end it on the camera's first call
    let build = include_str!("../../build.rs");
    let delayed = build
        .lines()
        .find(|l| l.contains("for dll in [") && l.contains(".dll"))
        .expect("build.rs lists the delay-loaded libraries");
    let listed: Vec<&str> = delayed.split('"').skip(1).step_by(2).collect();
    assert_eq!(listed, MEDIA_FOUNDATION);
    assert!(build.contains("rustc-link-arg-bins=/DELAYLOAD:{dll}"));
    assert!(build.contains("rustc-link-arg-bins=delayimp.lib"));
    // The release build's import audit counts them as part of Windows
    let audit = include_str!("../../../../tools/tasks/windows-cross.mjs");
    let system = audit
        .lines()
        .find(|l| l.starts_with("const SYSTEM_DLLS"))
        .expect("windows-cross.mjs has SYSTEM_DLLS");
    assert!(system.contains("(?:mf|mfplat|mfreadwrite)\\.dll$"));
}

#[test]
fn rows_are_packed_tight_past_their_stride_and_a_short_buffer_is_refused() {
    let src: Vec<u8> = (0..20).collect();
    let mut out = Vec::new();
    // Two rows of 3 bytes, 8 apart, from 2
    assert!(pack_rows(&mut out, &src, 2, 8, 3, 2));
    assert_eq!(out, [2, 3, 4, 10, 11, 12]);
    let mut out = Vec::new();
    assert!(
        !pack_rows(&mut out, &src, 2, 8, 3, 3),
        "the third row is past the end"
    );
    // A stride of 0 (not said) is the row
    let mut out = Vec::new();
    assert!(pack_rows(&mut out, &src, 0, 0, 4, 2));
    assert_eq!(out, [0, 1, 2, 3, 4, 5, 6, 7]);
}

#[test]
fn a_device_list_serializes_as_the_pages() {
    let d = CameraDevice {
        id: "v4l2_input.usb".into(),
        label: "Webcam".into(),
    };
    assert_eq!(
        serde_json::to_value(&d).unwrap(),
        serde_json::json!({"deviceId": "v4l2_input.usb", "label": "Webcam"})
    );
}

fn mode(width: u32, height: u32, fps: f64) -> Mode {
    Mode { width, height, fps }
}

#[test]
fn a_device_is_asked_for_the_smallest_fluid_mode_that_holds_the_top_rung() {
    let modes = [
        mode(1920, 1080, 30.0),
        mode(640, 480, 30.0),
        mode(640, 360, 30.0),
        mode(320, 240, 30.0),
        mode(640, 360, 15.0),
    ];
    assert_eq!(pick_mode(&modes), Some(2));
    // Only slow modes hold it: a fluid smaller one is better than a slow larger one
    let modes = [
        mode(1280, 720, 10.0),
        mode(424, 240, 30.0),
        mode(320, 180, 30.0),
    ];
    assert_eq!(pick_mode(&modes), Some(1));
    // Nothing fluid at all: the smallest that holds it
    let modes = [mode(1920, 1080, 5.0), mode(1280, 720, 10.0)];
    assert_eq!(pick_mode(&modes), Some(1));
    assert_eq!(pick_mode(&[]), None);
}
