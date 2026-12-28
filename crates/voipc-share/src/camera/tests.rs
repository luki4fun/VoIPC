use super::*;

fn on_1_to_12(id: u32) -> bool {
    (1..=12).contains(&id)
}

#[test]
fn the_watched_set_is_the_on_screen_tiles_of_others_whose_camera_is_on_at_most_nine() {
    // As camera-rules.test.ts: ours, a camera off and a second tile of one person are left out
    assert_eq!(cameras_to_watch(&[3, 99, 3, 5, 7], on_1_to_12, 7), [3, 5]);
    let all: Vec<u32> = (1..=12).collect();
    assert_eq!(
        cameras_to_watch(&all, on_1_to_12, 0),
        [1, 2, 3, 4, 5, 6, 7, 8, 9]
    );
    assert!(cameras_to_watch(&[], on_1_to_12, 0).is_empty());
}

/// The page's `export const NAME = <number>;`, as a number.
fn page_number(name: &str) -> f64 {
    let ts = include_str!("../../../../client/src/lib/camera-rules.ts");
    let prefix = format!("export const {name} = ");
    let line = ts
        .lines()
        .find(|l| l.starts_with(&prefix))
        .unwrap_or_else(|| panic!("camera-rules.ts names {name}"));
    line[prefix.len()..]
        .trim()
        .trim_end_matches(';')
        .replace('_', "")
        .parse()
        .unwrap_or_else(|_| panic!("{name} is a number"))
}

#[test]
fn the_rules_numbers_are_the_pages() {
    // One rule, two clients: every constant of camera-rules.ts is the same number here
    assert_eq!(
        page_number("CAMERAS_WATCHED_MAX"),
        CAMERAS_WATCHED_MAX as f64
    );
    assert_eq!(page_number("CAMERA_VIEW_FPS_MAX"), VIEW_FPS_MAX as f64);
    assert_eq!(
        page_number("CAMERA_VIEW_PIXELS_MAX"),
        VIEW_PIXELS_MAX as f64
    );
    assert_eq!(page_number("CAMERA_KEY_NET_MS"), KEY_NET_MS as f64);
    assert_eq!(page_number("CAMERA_KEY_SPACING_MS"), KEY_SPACING_MS as f64);
    assert_eq!(page_number("CAMERA_STEP_HOLD_MS"), STEP_HOLD_MS as f64);
    assert_eq!(page_number("CAMERA_STEP_SETTLE_MS"), STEP_SETTLE_MS as f64);
    assert_eq!(page_number("CAMERA_CLIMB_AFTER_MS"), CLIMB_AFTER_MS as f64);
    assert_eq!(page_number("CAMERA_IN_FLIGHT_MIN"), IN_FLIGHT_MIN as f64);
    assert_eq!(page_number("CAMERA_IN_FLIGHT_MAX"), IN_FLIGHT_MAX as f64);
    assert_eq!(page_number("CAMERA_ACK_MARGIN_MS"), ACK_MARGIN_MS as f64);
    assert_eq!(
        page_number("CAMERA_SHOWN_FLOORS_MAX"),
        SHOWN_FLOORS_MAX as f64
    );
    let sender = include_str!("../../../../client/src/web/backend/camera.ts");
    assert!(
        sender.contains(&format!("const YIELDS_FOR_TROUBLE = {YIELDS_FOR_TROUBLE};")),
        "the browser sender's yields-for-trouble is this one"
    );
}

#[test]
fn the_ladder_is_the_pages() {
    // CAMERA_LEVELS, rung for rung, in the page's order
    let ts = include_str!("../../../../client/src/lib/camera-rules.ts");
    let page: Vec<Rung> = ts
        .lines()
        .filter(|l| l.trim_start().starts_with("{ width:"))
        .map(|l| {
            let num = |key: &str| -> u32 {
                let at = l.find(&format!("{key}: ")).expect(key) + key.len() + 2;
                l[at..]
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|n| n.parse().ok())
                    .expect("a number")
            };
            Rung {
                width: num("width"),
                height: num("height"),
                fps: num("fps"),
                kbps: num("kbps"),
            }
        })
        .collect();
    assert_eq!(page, LEVELS);
}

#[test]
fn a_camera_keeps_its_shape_within_the_rung_in_even_numbers_and_never_grows() {
    // As camera-rules.test.ts cameraSize
    assert_eq!(size((640, 360), 2), (640, 360));
    assert_eq!(size((1280, 720), 2), (640, 360));
    assert_eq!(size((640, 480), 2), (480, 360));
    assert_eq!(size((640, 480), 4), (240, 180));
    assert_eq!(
        size((320, 240), 2),
        (320, 240),
        "never larger than the source"
    );
    // A phone held upright: the box stands too, so a face has the pixels it has lying down
    assert_eq!(size((360, 640), 2), (360, 640));
    assert_eq!(size((480, 640), 2), (360, 480));
    assert_eq!(size((720, 1280), 4), (180, 320));
    assert_eq!(size((480, 480), 2), (360, 360), "square");
    assert_eq!(size((641, 361), 2), (640, 360), "even");
    // The larger qualities, from a device that has the pixels and from one that does not
    assert_eq!(size((1280, 720), 0), (1280, 720));
    assert_eq!(size((1280, 720), 1), (960, 540));
    assert_eq!(size((576, 1024), 1), (540, 960));
    assert_eq!(size((640, 480), 0), (640, 480));
    assert_eq!(size((640, 360), PAUSED), (0, 0));
    assert_eq!(size((0, 0), 2), (0, 0));
}

#[test]
fn trouble_steps_down_one_rung_at_a_time_and_quiet_climbs() {
    // Fresh trouble, held long enough: one rung down
    assert_eq!(next_level(2, 2, Some(100), 3_000), 3);
    // Fresh trouble within the hold: stays
    assert_eq!(next_level(2, 2, Some(100), 1_000), 2);
    // Down to the pause, never past it
    assert_eq!(next_level(5, 2, Some(10), 5_000), PAUSED);
    assert_eq!(next_level(PAUSED, 2, Some(10), 5_000), PAUSED);
    // Trouble older than the last change is not fresh: it does not step again
    assert_eq!(next_level(3, 2, Some(3_000), 2_500), 3);
    // A quiet 8 s climbs one rung, also back from the pause
    assert_eq!(next_level(4, 2, Some(9_000), 8_500), 3);
    assert_eq!(next_level(PAUSED, 2, None, 8_000), 5);
    assert_eq!(next_level(2, 2, None, 60_000), 2);
    // Quiet but not long enough since the change
    assert_eq!(next_level(4, 2, Some(9_000), 7_000), 4);
}

#[test]
fn a_camera_starts_at_the_quality_picked_and_never_climbs_above_it() {
    // As camera-rules.test.ts cameraTop: the three picked by height, 540p for anything else
    assert_eq!([720, 540, 360].map(|h| top(Some(h))), [0, 1, 2]);
    assert_eq!([None, Some(1080), Some(270)].map(top), [DEFAULT_TOP; 3]);
    assert_eq!(LEVELS[DEFAULT_TOP].height, 540);
    assert_eq!(next_level(1, 1, None, 60_000), 1);
    assert_eq!(next_level(1, 0, None, 60_000), 0);
    // Trouble takes the best quality down through the others
    assert_eq!(next_level(0, 0, Some(100), 3_000), 1);
}

#[test]
fn many_cameras_go_out_smaller_and_grow_back_once_there_are_few() {
    // As camera-rules.test.ts cameraTopAmong
    assert_eq!(
        [1, 2, 3, 4, 5, 9].map(|n| top_among(0, n)),
        [0, 0, 1, 1, 2, 2]
    );
    assert_eq!(top_among(2, 1), 2, "a small one picked stays small");
    // Never more pixels for a viewer than nine cameras at 640x360
    for on in 1..=CAMERAS_WATCHED_MAX {
        let r = LEVELS[top_among(0, on)];
        assert!(on as u32 * r.width * r.height <= 9 * 640 * 360, "{on} on");
    }
    // Down at once, without trouble and within the hold; up only after the quiet wait
    assert_eq!(next_level(0, 2, None, 0), 2);
    assert_eq!(next_level(2, 0, None, 7_000), 2);
    assert_eq!(next_level(2, 0, None, 8_000), 1);
}

#[test]
fn the_frames_in_flight_follow_the_round_trip_within_three_and_eight() {
    // As camera-rules.test.ts cameraInFlightCap
    assert_eq!(in_flight_cap(30, None), IN_FLIGHT_MIN);
    assert_eq!(in_flight_cap(30, Some(0)), IN_FLIGHT_MIN);
    assert_eq!(in_flight_cap(30, Some(20)), 3, "ceil(30 x 70 ms) = 3");
    assert_eq!(in_flight_cap(30, Some(100)), 5, "ceil(30 x 150 ms) = 5");
    assert_eq!(in_flight_cap(30, Some(200)), 8, "ceil(30 x 250 ms) = 8");
    assert_eq!(in_flight_cap(30, Some(1_000)), IN_FLIGHT_MAX);
    assert_eq!(in_flight_cap(15, Some(200)), 4);
    assert_eq!(in_flight_cap(0, Some(200)), IN_FLIGHT_MIN);
}

#[test]
fn most_viewers_dropping_or_behind_is_trouble_and_reports_only_beside_the_relays_word() {
    // As camera-rules.test.ts cameraLinkTrouble
    assert!(!link_trouble(0, 1, 1, 1));
    assert!(
        !link_trouble(2, 1, 1, 1),
        "one of two is that viewer's own link"
    );
    assert!(link_trouble(3, 0, 2, 0));
    assert!(link_trouble(3, 0, 0, 2));
    // Reports alone: a lone lost frame, or the echo of a drop counted already
    assert!(!link_trouble(1, 1, 0, 0));
    assert!(!link_trouble(3, 2, 0, 0));
    // Beside the relay's word for some of them: most viewers' links
    assert!(link_trouble(3, 2, 1, 0));
}

/// The quality the cameras of [`Trouble`] are picked at: 640x360.
const TOP: usize = 2;

/// What becomes of a camera's level while each of its viewers has the same trouble (`Trouble` in
/// camera-rules.test.ts).
struct Trouble {
    /// When the relay starts a drop for a viewer or refuses its keyframe (ms): `dropped` for 1 s.
    drops: Vec<u64>,
    /// While the viewer is behind.
    behind: fn(u64) -> bool,
    /// When a frame reaches the viewer after a gap: in its next report, one every 2 s, which the
    /// relay counts for 2 s.
    gaps: Vec<u64>,
}

impl Trouble {
    /// The levels the camera takes over 40 s, (ms, level) each: the relay's word once a second
    /// through `link_trouble`, a frame every 33 ms through `next_level`.
    fn levels(&self, viewers: u32, tick_at: u64, report_at: u64) -> Vec<(u64, usize)> {
        let (mut steps, mut level, mut changed) = (Vec::new(), TOP, 0);
        let (mut trouble, mut reported) = (None, None);
        for t in 0..40_000u64 {
            let since = |at: u64| t.checked_sub(at);
            let lately = |at: u64, ms: u64| since(at).is_some_and(|ago| ago < ms);
            if t % 2000 == report_at && self.gaps.iter().any(|&g| lately(g, 2000)) {
                reported = Some(t);
            }
            if t % 1000 == tick_at {
                let count = |yes: bool| if yes { viewers } else { 0 };
                let reporters = count(reported.is_some_and(|at| lately(at, 2000)));
                let dropped = count(self.drops.iter().any(|&d| lately(d, 1000)));
                if link_trouble(viewers, reporters, dropped, count((self.behind)(t))) {
                    trouble = Some(t);
                }
            }
            if t % 33 != 0 {
                continue;
            }
            let next = next_level(level, TOP, trouble.map(|at| t - at), t - changed);
            if next != level {
                (level, changed) = (next, t);
                steps.push((t, level));
            }
        }
        steps
    }

    /// Every phase of the relay's tick and the viewers' report, for one viewer and for two.
    fn every_phase(&self, check: impl Fn(Vec<(u64, usize)>, String)) {
        for viewers in [1, 2] {
            for tick_at in (0..1000).step_by(100) {
                for report_at in (0..2000).step_by(200) {
                    let what = format!("{viewers} viewers, tick {tick_at}, report {report_at}");
                    check(self.levels(viewers, tick_at, report_at), what);
                }
            }
        }
    }
}

fn levels_of(steps: &[(u64, usize)]) -> Vec<usize> {
    steps.iter().map(|&(_, level)| level).collect()
}

#[test]
fn one_2_s_hold_at_the_relay_costs_at_most_one_step_and_a_lone_lost_frame_none() {
    // The drop, a keyframe refused half a second into it (wifi-jitter's lane), then the gap
    let hold = Trouble {
        drops: vec![10_000, 10_500],
        behind: |_| false,
        gaps: vec![12_100],
    };
    hold.every_phase(|steps, what| assert_eq!(levels_of(&steps), [3, 2], "{what}"));
    let lone = Trouble {
        drops: vec![],
        behind: |_| false,
        gaps: vec![10_000],
    };
    lone.every_phase(|steps, what| assert!(steps.is_empty(), "{what}: {steps:?}"));
}

#[test]
fn a_link_too_small_for_every_rung_still_pauses_the_camera_in_about_8_s() {
    // Alone on its link a camera is dropped for, asked for a keyframe 2 s after the last, behind
    // again
    let drops: Vec<u64> = (0..15).map(|n| 10_000 + 2000 * n).collect();
    let small = Trouble {
        behind: |t| t >= 10_000 && t % 2000 < 700,
        gaps: drops.iter().map(|d| d + 1900).collect(),
        drops,
    };
    small.every_phase(|steps, what| {
        assert_eq!(levels_of(&steps[..4]), [3, 4, 5, PAUSED], "{what}");
        assert!(steps[3].0 <= 18_100, "{what}: paused at {}", steps[3].0);
    });
}

#[test]
fn a_key_on_a_fresh_encoder_on_an_ask_spaced_and_on_the_net() {
    assert!(
        wants_key(false, None, None),
        "a fresh encoder starts on a key"
    );
    assert!(!wants_key(false, Some(1_000), None));
    assert!(wants_key(false, Some(KEY_NET_MS), Some(1)));
    assert!(wants_key(true, Some(1_000), None), "the first ask");
    assert!(!wants_key(true, Some(1_000), Some(100)), "asks are spaced");
    assert!(wants_key(true, Some(1_000), Some(KEY_SPACING_MS)));
}

// The replay floor (cam-e2e-review E2): the same cases as camera-rules.test.ts's

#[test]
fn a_new_tile_drops_what_its_view_showed_of_that_stream_and_nothing_newer() {
    let mut shown = ShownFloors::default();
    for id in 100..=110 {
        shown.handed(7, 0xAB, id);
    }
    let floor = shown.floor_of(7);
    assert!(
        floor.replayed(0xAB, 100) && floor.replayed(0xAB, 110),
        "shown already"
    );
    assert!(floor.replayed(0xAB, 3), "an older run of the same stream");
    assert!(!floor.replayed(0xAB, 111), "the live frames after it");
    // A floor is the highest handed, whatever order they came in
    shown.handed(7, 0xAB, 105);
    assert!(!shown.floor_of(7).replayed(0xAB, 111));
}

#[test]
fn a_restarted_sender_shows_under_its_new_stream_and_others_are_not_held() {
    let mut shown = ShownFloors::default();
    shown.handed(7, 0xAB, 5_000);
    let floor = shown.floor_of(7);
    // A new ring (new app, new connection): a new random stream id, ids from 0
    assert!(!floor.replayed(0xAC, 0));
    // Another sender's camera, the same stream id even, is its own
    assert!(!shown.floor_of(8).replayed(0xAB, 1));
    // A tile keeps the floor it opened with
    shown.handed(7, 0xAB, 6_000);
    assert!(!floor.replayed(0xAB, 5_500), "taken as it opened");
    assert!(shown.floor_of(7).replayed(0xAB, 5_500));
}

#[test]
fn leaving_the_room_forgets_every_floor_and_too_many_start_over() {
    let mut shown = ShownFloors::default();
    shown.handed(7, 0xAB, 50);
    shown.forget();
    assert_eq!(shown.floor_of(7), TileFloor::default());
    // Past the cap a new stream starts its sender's floors over; a known one only moves
    for stream in 0..SHOWN_FLOORS_MAX as u32 {
        shown.handed(9, stream, 10);
    }
    shown.handed(9, 0, 11);
    assert!(
        shown.floor_of(9).replayed(1, 10),
        "a known stream moved, nothing lost"
    );
    shown.handed(9, u32::MAX, 1);
    assert!(!shown.floor_of(9).replayed(1, 10), "started over");
    assert!(shown.floor_of(9).replayed(u32::MAX, 1));
}

/// A sender's stream ids are its own to make up: with enough of them it wiped everybody's floors.
#[test]
fn a_sender_of_many_streams_starts_only_its_own_floors_over() {
    let mut shown = ShownFloors::default();
    shown.handed(7, 0xAB, 50);
    for stream in 0..3 * SHOWN_FLOORS_MAX as u32 {
        shown.handed(9, stream, 10);
    }
    // Nor does the next one to come pay for it
    shown.handed(8, 0xCD, 60);
    assert!(shown.floor_of(7).replayed(0xAB, 50));
    assert!(shown.floor_of(8).replayed(0xCD, 60));
    let kept: usize = shown.highest.values().map(HashMap::len).sum();
    assert!(kept <= SHOWN_FLOORS_MAX, "{kept}");
}

/// The start of a VP8 keyframe of this size.
fn vp8_key(width: u16, height: u16) -> Vec<u8> {
    let mut d = vec![0x10, 0, 0, 0x9d, 0x01, 0x2a];
    d.extend(width.to_le_bytes());
    d.extend(height.to_le_bytes());
    d
}

#[test]
fn every_rung_and_twice_the_best_fits_a_viewer_and_a_shares_picture_does_not() {
    use voipc_protocol::types::VideoCodec::Vp8;
    for r in LEVELS {
        assert!(r.fps as u64 <= VIEW_FPS_MAX);
        // Either way up, as a phone turns
        for (w, h) in [(r.width, r.height), (r.height, r.width)] {
            assert!(!picture_too_large(w, h), "{w}x{h}");
            assert!(!frame_too_large(Vp8, &vp8_key(w as u16, h as u16)));
        }
    }
    assert!(!picture_too_large(1920, 1088));
    assert!(frame_too_large(Vp8, &vp8_key(2048, 2048)));
    assert!(frame_too_large(Vp8, &vp8_key(16_000, 200)));
    // A delta says no size
    assert!(!frame_too_large(Vp8, &[0x11; 40]));
    // Unless it names one, as a VP9 delta may (`picture_size`): the camera's own cap holds there
    use voipc_protocol::types::VideoCodec::Vp9;
    let delta = |size: [u8; 5]| [&[0x86, 0x00, 0x40, 0x00][..], &size].concat();
    assert!(!frame_too_large(
        Vp9,
        &delta([0x03, 0xBF, 0x82, 0x1F, 0x80])
    ));
    assert!(frame_too_large(Vp9, &delta([0x03, 0xFF, 0x82, 0x1F, 0x80])));
}
