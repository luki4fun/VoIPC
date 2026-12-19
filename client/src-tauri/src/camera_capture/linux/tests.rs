use std::time::{Duration, Instant};

use crate::camera_capture::{open, PictureSlot, WANT_HEIGHT, WANT_WIDTH};

/// Whether our stream's node is still on the session's PipeWire (`pw-dump`); None without it.
fn our_node_listed() -> Option<bool> {
    let out = std::process::Command::new("pw-dump").output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).contains("\"voipc-camera\""))
}

/// The real camera of this machine, through the same open the app runs: pictures within the
/// first-picture wait, at the top rung's size and at least 10 a second, and our node gone once the
/// capture drops. Needs a camera (and, on a desktop with GNOME's privacy switch, the camera
/// allowed); run by hand: `cargo test -p voipc-client real_camera -- --ignored`.
#[test]
#[ignore = "needs a real camera"]
fn real_camera_sends_pictures_and_closes() {
    // The capture's own lines: the nodes, the mode, the stream's states, the first buffer
    let _ = tracing_subscriber::fmt()
        .with_env_filter("voipc_client_lib::camera_capture=info")
        .with_test_writer()
        .try_init();
    let slot = PictureSlot::new();
    let started = Instant::now();
    let capture = tauri::async_runtime::block_on(open(None, slot.clone()))
        .unwrap_or_else(|e| panic!("the camera did not open: {e}"));
    let opened = started.elapsed();
    let watch = Instant::now();
    let (mut pictures, mut size) = (0u32, (0, 0));
    while watch.elapsed() < Duration::from_secs(3) {
        if let Some(f) = slot.take(Duration::from_millis(500)) {
            assert_eq!(
                f.data.len(),
                f.pixels.len(f.width, f.height),
                "packed tight"
            );
            pictures += 1;
            size = (f.width, f.height);
        }
    }
    assert!(capture.alive(), "{:?}", capture.why_ended());
    drop(capture);
    eprintln!(
        "camera: opened in {} ms, {pictures} pictures in 3 s at {}x{}",
        opened.as_millis(),
        size.0,
        size.1
    );
    // A UVC camera under auto exposure halves its rate in dim light (15 fps here at dusk)
    assert!(pictures >= 30, "{pictures} pictures in 3 s");
    assert!(size.0 >= WANT_WIDTH && size.1 >= WANT_HEIGHT, "{size:?}");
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
