use std::time::{Duration, Instant};

use voipc_share::camera::{size, top, LEVELS};

use crate::camera_capture::{open, PictureSlot};

mod webcam;

/// Whether our stream's node is still on the session's PipeWire (`pw-dump`); None without it.
fn our_node_listed() -> Option<bool> {
    let out = std::process::Command::new("pw-dump").output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).contains("\"voipc-camera\""))
}

/// The real camera of this machine, through the same open the app runs, at each quality: pictures
/// within the first-picture wait, at least 10 a second and as large as asked, and our node gone
/// once the capture drops. Needs a camera that has 1280x720 (and, on a desktop with GNOME's privacy switch, the camera
/// allowed); run by hand: `cargo test -p voipc-client real_camera -- --ignored`.
#[test]
#[ignore = "needs a real camera"]
fn real_camera_sends_pictures_and_closes() {
    // The capture's own lines: the nodes, the mode, the stream's states, the first buffer
    let _ = tracing_subscriber::fmt()
        .with_env_filter("voipc_client_lib::camera_capture=info")
        .with_test_writer()
        .try_init();
    for height in [360, 540, 720] {
        sends_and_closes(None, top(Some(height)));
    }
}

/// The app's own open on a webcam of ours on the session's PipeWire (`webcam.rs`), which sends
/// MJPEG and raw at several rates each, as most USB cameras do: every quality comes as it should, up
/// and down, and one that is open sends no second size, which is why the camera closes before it
/// opens again at another quality (`OwnCamera::open_preview`).
#[test]
#[ignore = "puts a camera on the session's PipeWire"]
fn a_webcam_of_ours_sends_each_quality_and_one_size_at_a_time() {
    let _webcam = webcam::Webcam::plug_in();
    let name = || Some(webcam::NAME.to_string());
    for height in [360, 720, 540, 360] {
        sends_and_closes(name(), top(Some(height)));
    }
    let opens = |height| {
        let slot = PictureSlot::new();
        let open = open(name(), top(Some(height)), slot.clone());
        let capture = tauri::async_runtime::block_on(open)?;
        let f = slot.take(Duration::from_secs(1)).expect("a picture");
        Ok::<_, String>((capture, (f.width, f.height)))
    };
    let (on, _) = opens(720).unwrap();
    let beside = opens(360).map(|(_, size)| size);
    assert_ne!(beside, Ok((640, 360)), "refused, or the open one's size");
    // Closed, it opens at the other at once
    drop(on);
    assert_eq!(opens(360).map(|(_, size)| size), Ok((640, 360)));
}

fn sends_and_closes(device: Option<String>, top: usize) {
    let slot = PictureSlot::new();
    let started = Instant::now();
    let capture = tauri::async_runtime::block_on(open(device, top, slot.clone()))
        .unwrap_or_else(|e| panic!("the camera did not open: {e}"));
    let opened = started.elapsed();
    let watch = Instant::now();
    let (mut pictures, mut came) = (0u32, (0, 0));
    while watch.elapsed() < Duration::from_secs(3) {
        if let Some(f) = slot.take(Duration::from_millis(500)) {
            assert_eq!(
                f.data.len(),
                f.pixels.len(f.width, f.height),
                "packed tight"
            );
            pictures += 1;
            came = (f.width, f.height);
        }
    }
    assert!(capture.alive(), "{:?}", capture.why_ended());
    drop(capture);
    eprintln!(
        "camera: opened in {} ms, {pictures} pictures in 3 s at {}x{}",
        opened.as_millis(),
        came.0,
        came.1
    );
    // A UVC camera under auto exposure halves its rate in dim light (15 fps here at dusk)
    assert!(pictures >= 30, "{pictures} pictures in 3 s");
    let want = LEVELS[top];
    assert_eq!(size(came, top), (want.width, want.height), "{came:?}");
    let until = Instant::now() + Duration::from_secs(2);
    while our_node_listed() == Some(true) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_ne!(
        our_node_listed(),
        Some(true),
        "our stream is still on PipeWire"
    );
}

/// A camera asked for by a name the session's PipeWire does not have: refused in words at once
/// (no wait meant for the portal's late grant), never another camera opened in its place.
#[test]
#[ignore = "reads the session's PipeWire"]
fn real_session_refuses_a_gone_camera_at_once() {
    let started = Instant::now();
    let err = tauri::async_runtime::block_on(open(
        Some("voipc-no-such-camera".into()),
        top(None),
        PictureSlot::new(),
    ))
    .err()
    .expect("no such camera");
    assert_eq!(err, crate::camera_capture::GONE);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}
