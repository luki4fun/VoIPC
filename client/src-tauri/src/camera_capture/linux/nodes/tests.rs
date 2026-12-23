use super::*;
use pipewire::spa::param::video::VideoFormat;
use pipewire::spa::utils::Fraction;

fn mode(format: VideoFormat, width: u32, height: u32, fps: u32) -> RawMode {
    RawMode {
        format,
        width,
        height,
        rate: Fraction { num: fps, denom: 1 },
    }
}

fn camera(name: &str, priority: i64, modes: Vec<RawMode>) -> Camera {
    Camera {
        id: 1,
        name: name.into(),
        label: format!("{name} (V4L2)"),
        serial: Some("38087".into()),
        priority,
        modes,
        mjpeg: false,
        unparsed: false,
    }
}

fn mjpeg_only(name: &str) -> Camera {
    Camera {
        mjpeg: true,
        ..camera(name, 1000, vec![])
    }
}

/// This machine's icspring camera as its node lists it: YUYV at four sizes (each twice), MJPEG.
fn icspring() -> Camera {
    let mut c = camera("v4l2_input.usb", 1000, vec![]);
    for _ in 0..2 {
        c.add(Listed::Raw(mode(VideoFormat::YUY2, 1920, 1080, 5)));
        c.add(Listed::Raw(mode(VideoFormat::YUY2, 1280, 720, 10)));
        c.add(Listed::Raw(mode(VideoFormat::YUY2, 640, 480, 30)));
        c.add(Listed::Raw(mode(VideoFormat::YUY2, 640, 360, 30)));
    }
    c.add(Listed::Mjpeg);
    c
}

#[test]
fn only_camera_sources_are_cameras() {
    let cam = "v4l2_input.pci-0000_00_14.0-usb-0_10_1.0";
    assert!(is_camera(&ObjectType::Node, "Video/Source", "Camera", cam));
    // A screen cast, our own stream, another app's: never the camera
    assert!(!is_camera(
        &ObjectType::Node,
        "Video/Source",
        "",
        "kwin_wayland"
    ));
    assert!(!is_camera(
        &ObjectType::Node,
        "Video/Source",
        "",
        "voipc-camera"
    ));
    assert!(!is_camera(&ObjectType::Node, "Video/Source", "Screen", cam));
    assert!(!is_camera(
        &ObjectType::Node,
        "Stream/Input/Video",
        "Camera",
        cam
    ));
    assert!(!is_camera(&ObjectType::Node, "Audio/Source", "Camera", cam));
    assert!(!is_camera(&ObjectType::Port, "Video/Source", "Camera", cam));
}

/// A PipeWire that shows a camera's node with no role on the registry (the role is the
/// node's own property; not every version copies it there): the session manager's name for a
/// camera device's node says it, v4l2's or libcamera's, and nothing else's does.
#[test]
fn a_video_source_with_no_role_is_a_camera_by_its_device_node_name() {
    assert!(is_camera(
        &ObjectType::Node,
        "Video/Source",
        "",
        "v4l2_input.pci-0000_00_14.0-usb-0_10_1.0"
    ));
    assert!(is_camera(
        &ObjectType::Node,
        "Video/Source",
        "",
        "libcamera_input.__SB_.PC00.XHCI.RHUB.HS06-6.1.0-0c45_6a14"
    ));
    assert!(!is_camera(
        &ObjectType::Node,
        "Video/Source",
        "",
        "gnome-shell"
    ));
    assert!(!is_camera(&ObjectType::Node, "Video/Source", "", ""));
}

#[test]
fn the_camera_here_is_opened_at_640x360_30() {
    let cams = [icspring()];
    let choice = choose(&cams, None).unwrap();
    assert_eq!(choice.index, 0);
    assert_eq!(
        choice.mode,
        Some(mode(VideoFormat::YUY2, 640, 360, 30)),
        "not the driver's first size (1080p at 5 fps)"
    );
}

#[test]
fn the_most_preferred_camera_we_read_is_the_systems_choice() {
    let cams = [
        camera("a", 500, vec![mode(VideoFormat::YUY2, 640, 360, 30)]),
        mjpeg_only("b"),
        camera("c", 900, vec![mode(VideoFormat::NV12, 640, 360, 30)]),
        camera("d", 900, vec![mode(VideoFormat::NV12, 640, 360, 30)]),
    ];
    // b ranks highest but only sends MJPEG; c and d tie, and the first listed wins
    assert_eq!(choose(&cams, None).unwrap().index, 2);
    let names: Vec<String> = devices(&cams).into_iter().map(|d| d.id).collect();
    assert_eq!(names, ["a", "c", "d"], "b cannot be chosen");
}

#[test]
fn a_camera_asked_for_is_opened_or_refused_in_words() {
    let cams = [icspring(), mjpeg_only("mj")];
    assert_eq!(choose(&cams, Some("v4l2_input.usb")).unwrap().index, 0);
    assert_eq!(choose(&cams, Some("gone")), Err(GONE.to_string()));
    assert_eq!(choose(&cams, Some("mj")), Err(MJPEG_ONLY.to_string()));
}

#[test]
fn no_camera_we_read_is_said_as_why() {
    assert_eq!(choose(&[], None), Err(NONE_FOUND.to_string()));
    assert_eq!(
        choose(&[mjpeg_only("mj")], None),
        Err(MJPEG_ONLY.to_string())
    );
    let mut ir = camera("ir", 0, vec![]);
    ir.add(Listed::Other);
    assert_eq!(choose(&[ir], None), Err(NO_LAYOUT.to_string()));
}

#[test]
fn a_camera_whose_list_was_not_read_is_asked_a_range() {
    let mut c = camera("range", 0, vec![]);
    c.add(Listed::Unparsed);
    let choice = choose(&[c], None).unwrap();
    assert_eq!(
        choice,
        Choice {
            index: 0,
            mode: None
        }
    );
}

#[test]
fn of_one_size_and_rate_the_layout_we_prefer_is_asked() {
    let modes = [
        mode(VideoFormat::YUY2, 640, 360, 30),
        mode(VideoFormat::NV12, 640, 360, 30),
        mode(VideoFormat::BGRx, 640, 360, 30),
    ];
    assert_eq!(
        best_mode(&modes),
        Some(mode(VideoFormat::NV12, 640, 360, 30))
    );
    assert_eq!(best_mode(&[]), None);
}
