use super::*;
use pipewire::spa::param::video::VideoFormat;
use pipewire::spa::utils::Fraction;
use voipc_share::camera::LEVELS;

/// The three qualities, as the face ladder has them.
const HD: Want = LEVELS[0];
const HIGH: Want = LEVELS[1];
const SMALL: Want = LEVELS[2];

fn mode(format: VideoFormat, width: u32, height: u32, fps: u32) -> NodeMode {
    node_mode(Layout::Raw(format), width, height, fps)
}

fn jpeg(width: u32, height: u32, fps: u32) -> NodeMode {
    node_mode(Layout::Jpeg, width, height, fps)
}

fn node_mode(layout: Layout, width: u32, height: u32, fps: u32) -> NodeMode {
    NodeMode {
        layout,
        width,
        height,
        rate: Fraction { num: fps, denom: 1 },
    }
}

fn camera(name: &str, priority: i64, modes: Vec<NodeMode>) -> Camera {
    Camera {
        id: 1,
        name: name.into(),
        label: format!("{name} (V4L2)"),
        serial: Some("38087".into()),
        priority,
        modes,
        unparsed: false,
    }
}

/// A camera that sends nothing we read (an IR camera's GREY), and is the most preferred.
fn unreadable(name: &str) -> Camera {
    let mut c = camera(name, 1000, vec![]);
    c.add(Listed::Other);
    c
}

/// This machine's icspring camera as its node lists it: YUYV at four sizes (each twice), fluid at
/// the small ones only, and MJPEG fluid at all.
fn icspring() -> Camera {
    let mut c = camera("v4l2_input.usb", 1000, vec![]);
    for _ in 0..2 {
        c.add(Listed::Modes(vec![mode(VideoFormat::YUY2, 1920, 1080, 5)]));
        c.add(Listed::Modes(vec![mode(VideoFormat::YUY2, 1280, 720, 10)]));
        c.add(Listed::Modes(vec![mode(VideoFormat::YUY2, 640, 480, 30)]));
        c.add(Listed::Modes(vec![mode(VideoFormat::YUY2, 640, 360, 30)]));
    }
    for (w, h) in [
        (1920, 1080),
        (1280, 720),
        (800, 600),
        (640, 480),
        (640, 360),
    ] {
        c.add(Listed::Modes(vec![jpeg(w, h, 30)]));
    }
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
fn the_camera_here_is_opened_at_the_size_of_each_quality_and_fluid() {
    let cams = [icspring()];
    let at = |want| choose(&cams, None, want).unwrap().mode;
    // Raw where it is fluid, which costs no decode; JPEG where raw is 10 pictures a second
    assert_eq!(at(SMALL), Some(mode(VideoFormat::YUY2, 640, 360, 30)));
    assert_eq!(at(HIGH), Some(jpeg(1280, 720, 30)));
    assert_eq!(at(HD), Some(jpeg(1280, 720, 30)));
    // One with no JPEG: its largest fluid one, not a slow larger one
    let mut raw = icspring();
    raw.modes.retain(|m| m.layout != Layout::Jpeg);
    assert_eq!(
        choose(&[raw], None, HD).unwrap().mode,
        Some(mode(VideoFormat::YUY2, 640, 480, 30))
    );
}

#[test]
fn the_most_preferred_camera_we_read_is_the_systems_choice() {
    let cams = [
        camera("a", 500, vec![mode(VideoFormat::YUY2, 640, 360, 30)]),
        unreadable("b"),
        camera("c", 900, vec![mode(VideoFormat::NV12, 640, 360, 30)]),
        camera("d", 900, vec![mode(VideoFormat::NV12, 640, 360, 30)]),
    ];
    // b ranks highest but sends no layout we read; c and d tie, and the first listed wins
    assert_eq!(choose(&cams, None, SMALL).unwrap().index, 2);
    let names: Vec<String> = devices(&cams).into_iter().map(|d| d.id).collect();
    assert_eq!(names, ["a", "c", "d"], "b cannot be chosen");
}

#[test]
fn a_camera_asked_for_is_opened_or_refused_in_words() {
    let cams = [icspring(), unreadable("ir")];
    assert_eq!(
        choose(&cams, Some("v4l2_input.usb"), SMALL).unwrap().index,
        0
    );
    assert_eq!(choose(&cams, Some("gone"), SMALL), Err(GONE.to_string()));
    assert_eq!(choose(&cams, Some("ir"), SMALL), Err(NO_LAYOUT.to_string()));
}

#[test]
fn no_camera_we_read_is_said_as_why() {
    assert_eq!(choose(&[], None, SMALL), Err(NONE_FOUND.to_string()));
    assert_eq!(
        choose(&[unreadable("ir")], None, SMALL),
        Err(NO_LAYOUT.to_string())
    );
}

#[test]
fn a_camera_that_sends_only_mjpeg_is_read() {
    let cams = [camera(
        "mj",
        0,
        vec![jpeg(640, 480, 30), jpeg(320, 240, 30)],
    )];
    assert_eq!(
        choose(&cams, Some("mj"), SMALL).unwrap().mode,
        Some(jpeg(640, 480, 30))
    );
    assert_eq!(devices(&cams).len(), 1);
}

#[test]
fn a_camera_whose_list_was_not_read_is_asked_a_range() {
    let mut c = camera("range", 0, vec![]);
    c.add(Listed::Unparsed);
    let choice = choose(&[c], None, SMALL).unwrap();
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
        jpeg(640, 360, 30),
    ];
    assert_eq!(
        best_mode(&modes, SMALL),
        Some(mode(VideoFormat::NV12, 640, 360, 30))
    );
    assert_eq!(best_mode(&[], SMALL), None);
}
