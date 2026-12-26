use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use ffmpeg_next::util::frame::video::Video;
use l4f_video::convert::Pixel;
use voipc_crypto::{MediaKey, MediaKeyRing};

use super::*;

const CHANNEL: u32 = 1;
const SENDER: u32 = 7;
/// The quality these cameras are picked at: 640x360.
const TOP: usize = 2;

thread_local! {
    /// Each stand-in encoder's open (width, height, kbps, fps), in order, and how many frames
    /// were encoded.
    static OPENS: RefCell<Vec<(u32, u32, u32, u32)>> = const { RefCell::new(Vec::new()) };
    static ENCODES: Cell<u32> = const { Cell::new(0) };
}

/// A stand-in for the software encoder: one packet per frame, a key when forced, refusing a
/// picture of another size than it opened at.
struct Stand {
    size: (u32, u32),
}

impl ShareEncoder for Stand {
    fn open(_: VideoCodec, w: u32, h: u32, kbps: u32, fps: u32) -> anyhow::Result<Self> {
        OPENS.with_borrow_mut(|o| o.push((w, h, kbps, fps)));
        Ok(Stand { size: (w, h) })
    }

    fn pixel_format(&self) -> Pixel {
        Pixel::YUV420P
    }

    fn set_rate(&mut self, _: u32, _: u32) -> bool {
        false
    }

    fn encode_video_frame(
        &mut self,
        frame: &mut Video,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        anyhow::ensure!((frame.width(), frame.height()) == self.size, "wrong size");
        ENCODES.set(ENCODES.get() + 1);
        Ok(vec![EncodedFrame {
            data: vec![0x42; 3000],
            is_keyframe: force_keyframe,
            pts: 0,
        }])
    }

    fn encode(&mut self, _: &[u8], _: i64, _: bool) -> anyhow::Result<Vec<EncodedFrame>> {
        unreachable!("the camera converts with sws only")
    }
}

impl CameraEncoder for Stand {}

/// The camera's lane: room as `room` says, every frame it took.
#[derive(Clone, Default)]
struct Lane {
    full: Rc<Cell<bool>>,
    refuse: Rc<Cell<bool>>,
    caps: Rc<RefCell<Vec<usize>>>,
    rtt: Rc<Cell<Option<u64>>>,
    frames: Rc<RefCell<Vec<Vec<Vec<u8>>>>>,
}

impl CameraSink for Lane {
    fn room(&self, cap: usize) -> bool {
        self.caps.borrow_mut().push(cap);
        !self.full.get()
    }

    fn least_rtt_ms(&self) -> Option<u64> {
        self.rtt.get()
    }

    fn send(&self, fragments: Vec<Vec<u8>>) -> bool {
        if self.refuse.get() {
            return false;
        }
        self.frames.borrow_mut().push(fragments);
        true
    }
}

impl Lane {
    /// The packet type of each frame's first fragment, since the last look.
    fn types(&self) -> Vec<u8> {
        self.frames.take().iter().map(|f| f[0][0]).collect()
    }
}

fn keys() -> MediaKeyRing {
    let mut ring = MediaKeyRing::default();
    ring.install(MediaKey::new(CHANNEL, 1, SENDER, [7u8; 32]), CHANNEL);
    ring
}

fn sender(
    lane: Lane,
) -> (
    CameraSender<Lane, Stand>,
    Arc<CameraSignals>,
    Arc<CameraCounts>,
) {
    sender_on(lane)
}

fn sender_on<E: CameraEncoder>(
    lane: Lane,
) -> (CameraSender<Lane, E>, Arc<CameraSignals>, Arc<CameraCounts>) {
    OPENS.take();
    ENCODES.set(0);
    let signals = Arc::new(CameraSignals::default());
    let counts = Arc::new(CameraCounts::default());
    let s = CameraSender::new(
        lane,
        VideoCodec::H264,
        TOP,
        SENDER,
        Arc::new(Mutex::new(keys())),
        Arc::new(AtomicU32::new(CHANNEL)),
        signals.clone(),
        counts.clone(),
        0,
    );
    (s, signals, counts)
}

/// A grey limited-range YUY2 picture of `w` x `h`, captured `ms` after `origin`.
fn yuyv(origin: Instant, ms: u64, w: u32, h: u32) -> CameraFrame {
    CameraFrame {
        data: [0x80u8, 0x80].repeat(CameraPixels::Yuyv.len(w, h) / 2),
        width: w,
        height: h,
        pixels: CameraPixels::Yuyv,
        full_range: false,
        at: origin + Duration::from_millis(ms),
    }
}

/// A phone's encoder that gives each picture's frame with the next one's call, and two at once
/// after it missed a turn.
struct Late {
    inner: Stand,
    waiting: Vec<(i64, bool)>,
    calls: u32,
}

impl ShareEncoder for Late {
    fn open(c: VideoCodec, w: u32, h: u32, kbps: u32, fps: u32) -> anyhow::Result<Self> {
        Ok(Late {
            inner: Stand::open(c, w, h, kbps, fps)?,
            waiting: Vec::new(),
            calls: 0,
        })
    }

    fn pixel_format(&self) -> Pixel {
        self.inner.pixel_format()
    }

    fn set_rate(&mut self, _: u32, _: u32) -> bool {
        false
    }

    fn encode_video_frame(&mut self, _: &mut Video, _: bool) -> anyhow::Result<Vec<EncodedFrame>> {
        unreachable!("the camera says when each picture was taken")
    }

    fn encode(&mut self, _: &[u8], _: i64, _: bool) -> anyhow::Result<Vec<EncodedFrame>> {
        unreachable!("the camera converts with sws only")
    }
}

impl CameraEncoder for Late {
    fn encode_camera(
        &mut self,
        _: &mut Video,
        ts_us: i64,
        key: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        self.calls += 1;
        let out = match self.calls {
            2 => Vec::new(),
            _ => self.waiting.split_off(0),
        };
        self.waiting.push((ts_us, key));
        Ok(out
            .into_iter()
            .map(|(pts, is_keyframe)| EncodedFrame {
                data: vec![0x42; 300],
                is_keyframe,
                pts,
            })
            .collect())
    }
}

const DELTA: u8 = 0x16;
const KEY: u8 = 0x17;

#[test]
fn a_watched_camera_starts_on_a_camera_key_then_deltas_sealed_on_its_own_types() {
    let lane = Lane::default();
    let (mut s, _, counts) = sender(lane.clone());
    let t0 = Instant::now();
    for n in 0..3u64 {
        s.process(&yuyv(t0, n * 33, 640, 480), 1_000 + n * 33);
    }
    assert_eq!(
        OPENS.take(),
        [(480, 360, 600, 30)],
        "the rung picked, in the source's shape"
    );
    assert_eq!(lane.types(), [KEY, DELTA, DELTA]);
    assert_eq!(counts.frames_sent.load(Ordering::Relaxed), 3);
    assert_eq!(counts.size.load(Ordering::Relaxed), 480 << 16 | 360);
}

#[test]
fn a_viewer_opens_a_camera_fragment_under_the_cameras_type_and_never_as_the_shares() {
    let lane = Lane::default();
    let (mut s, _, _) = sender(lane.clone());
    s.process(&yuyv(Instant::now(), 0, 640, 360), 1_000);
    let frames = lane.frames.take();
    let bytes = &frames[0][0];
    let packet = VideoPacket::from_bytes(bytes).expect("a video packet");
    assert_eq!(
        packet.packet_type,
        VideoPacketType::EncryptedCameraKeyframeFragment
    );
    let ring = keys();
    let key = ring.current().expect("a key");
    let open = |ty: VideoPacketType| {
        let aad = voipc_crypto::media_keys::build_aad(CHANNEL, ty as u8, SENDER);
        voipc_crypto::media_decrypt(
            key,
            packet.stream_id,
            packet.frame_id,
            u32::from(packet.fragment_index),
            &aad,
            &packet.payload,
        )
    };
    assert!(open(VideoPacketType::EncryptedCameraKeyframeFragment).is_ok());
    assert!(
        open(VideoPacketType::EncryptedVideoKeyframeFragment).is_err(),
        "the type byte is in the AAD: a camera fragment never opens as a share's"
    );
}

#[test]
fn a_frame_that_comes_late_says_when_its_own_picture_was_taken() {
    let lane = Lane::default();
    let (mut s, _, _) = sender_on::<Late>(lane.clone());
    let t0 = Instant::now();
    let stamps = |frames: Vec<Vec<Vec<u8>>>| -> Vec<u32> {
        frames
            .iter()
            .map(|f| VideoPacket::from_bytes(&f[0]).unwrap().timestamp)
            .collect()
    };
    let mut came = Vec::new();
    for n in 0..5u64 {
        s.process(&yuyv(t0, n * 40, 640, 360), 1_000 + n * 40);
        came.push(stamps(lane.frames.take()));
    }
    let from = came[2][0];
    let after: Vec<Vec<u32>> = came
        .iter()
        .map(|c| c.iter().map(|t| t - from).collect())
        .collect();
    assert_eq!(after, [vec![], vec![], vec![0, 40], vec![80], vec![120]]);
}

#[test]
fn the_camera_frame_ids_never_restart_while_the_process_runs() {
    let lane = Lane::default();
    let (mut s, _, _) = sender(lane.clone());
    let t0 = Instant::now();
    s.process(&yuyv(t0, 0, 640, 360), 1_000);
    let first = VideoPacket::from_bytes(&lane.frames.take()[0][0])
        .unwrap()
        .frame_id;
    // Turned off and on: a new sender, the same counter
    let (mut again, _, _) = sender(lane.clone());
    again.process(&yuyv(t0, 0, 640, 360), 2_000);
    let second = VideoPacket::from_bytes(&lane.frames.take()[0][0])
        .unwrap()
        .frame_id;
    assert!(second > first, "{second} after {first}");
}

#[test]
fn with_no_room_nothing_is_encoded_and_five_yields_in_a_second_step_the_face_down() {
    let lane = Lane::default();
    lane.full.set(true);
    let (mut s, _, counts) = sender(lane.clone());
    let t0 = Instant::now();
    // The level last changed at 0: past the hold by 3 s
    for n in 0..5u64 {
        s.process(&yuyv(t0, n * 34, 640, 360), 3_000 + n * 34);
    }
    assert_eq!(
        ENCODES.get(),
        0,
        "a camera with no room encodes nothing (no delta lost)"
    );
    assert_eq!(counts.yields.load(Ordering::Relaxed), 5);
    assert!(lane.frames.borrow().is_empty());
    assert_eq!(s.level(), TOP);
    // The next frame finds the trouble fresh: one rung down, at its size
    lane.full.set(false);
    assert!(s.process(&yuyv(t0, 200, 640, 360), 3_200));
    assert_eq!(s.level(), TOP + 1);
    assert_eq!(OPENS.take().last(), Some(&(480, 270, 350, 30)));
}

#[test]
fn the_cap_asked_of_the_sink_follows_the_rungs_rate_and_the_round_trip() {
    let lane = Lane::default();
    lane.rtt.set(Some(200));
    let (mut s, _, _) = sender(lane.clone());
    s.process(&yuyv(Instant::now(), 0, 640, 360), 1_000);
    assert_eq!(lane.caps.take(), [camera::in_flight_cap(30, Some(200))]);
    assert_eq!(camera::in_flight_cap(30, Some(200)), 8);
}

#[test]
fn trouble_from_outside_steps_down_and_a_quiet_eight_seconds_climbs_back() {
    let lane = Lane::default();
    let (mut s, signals, counts) = sender(lane.clone());
    let t0 = Instant::now();
    signals.trouble(2_500, String::new());
    assert!(s.process(&yuyv(t0, 0, 640, 360), 2_600));
    assert_eq!(s.level(), TOP + 1);
    assert_eq!(counts.level.load(Ordering::Relaxed), TOP as u32 + 1);
    // Quiet since 2 500: at 10 600 it climbs
    assert!(!s.process(&yuyv(t0, 33, 640, 360), 9_000));
    assert!(s.process(&yuyv(t0, 66, 640, 360), 10_600));
    assert_eq!(s.level(), TOP);
}

#[test]
fn a_new_devices_sender_reports_its_own_level_not_the_last_ones() {
    // The sender is the one writer of the level the stats show (cam-b review F10)
    let counts = Arc::new(CameraCounts::default());
    counts.level.store(3, Ordering::Relaxed);
    let s: CameraSender<Lane, Stand> = CameraSender::new(
        Lane::default(),
        VideoCodec::H264,
        TOP,
        SENDER,
        Arc::new(Mutex::new(keys())),
        Arc::new(AtomicU32::new(CHANNEL)),
        Arc::new(CameraSignals::default()),
        counts.clone(),
        0,
    );
    assert_eq!(s.level(), TOP);
    assert_eq!(counts.level.load(Ordering::Relaxed), TOP as u32);
}

#[test]
fn a_camera_goes_out_at_the_quality_picked_and_smaller_while_many_are_on() {
    OPENS.take();
    let signals = Arc::new(CameraSignals::default());
    let mut s: CameraSender<Lane, Stand> = CameraSender::new(
        Lane::default(),
        VideoCodec::H264,
        camera::top(Some(720)),
        SENDER,
        Arc::new(Mutex::new(keys())),
        Arc::new(AtomicU32::new(CHANNEL)),
        signals.clone(),
        Arc::new(CameraCounts::default()),
        0,
    );
    let t0 = Instant::now();
    s.process(&yuyv(t0, 0, 1280, 720), 1_000);
    // A fifth camera comes on: down at once; back up a rung at a time once they left
    signals.cameras_on.store(5, Ordering::Relaxed);
    assert!(s.process(&yuyv(t0, 33, 1280, 720), 1_033));
    signals.cameras_on.store(2, Ordering::Relaxed);
    s.process(&yuyv(t0, 66, 1280, 720), 1_066);
    assert!(s.process(&yuyv(t0, 9_000, 1280, 720), 10_000));
    let sizes: Vec<_> = OPENS.take().iter().map(|o| (o.0, o.1, o.2)).collect();
    assert_eq!(sizes, [(1280, 720, 1100), (640, 360, 600), (960, 540, 850)]);
}

#[test]
fn a_paused_camera_encodes_nothing_and_closes_its_encoder() {
    let lane = Lane::default();
    let (mut s, signals, counts) = sender(lane.clone());
    let t0 = Instant::now();
    let mut now = 0;
    for _ in 0..=PAUSED {
        now += 2_100;
        signals.trouble(now - 1, String::new());
        s.process(&yuyv(t0, now, 640, 360), now);
    }
    assert_eq!(s.level(), PAUSED);
    let before = ENCODES.get();
    s.process(&yuyv(t0, now + 50, 640, 360), now + 50);
    assert_eq!(ENCODES.get(), before);
    assert_eq!(counts.size.load(Ordering::Relaxed), 0, "no encoder open");
}

#[test]
fn at_fifteen_frames_a_second_every_other_picture_of_thirty_goes() {
    let lane = Lane::default();
    let (mut s, signals, _) = sender(lane.clone());
    let t0 = Instant::now();
    // Down to the 15 fps rung
    let mut now = 0;
    for _ in 0..3 {
        now += 2_100;
        signals.trouble(now - 1, String::new());
        s.process(&yuyv(t0, 0, 640, 360), now);
    }
    assert_eq!(s.level(), TOP + 3);
    lane.frames.take();
    let before = ENCODES.get();
    for n in 1..=10u64 {
        s.process(&yuyv(t0, 1_000 + n * 33, 640, 360), now + 1 + n * 33 / 10);
    }
    // After the gap the first picture sets the clock and the next is due a 30th later (as
    // paceFrame); from then on every other one: 6 of 10
    assert_eq!(ENCODES.get() - before, 6);
    let before = ENCODES.get();
    for n in 11..=30u64 {
        s.process(&yuyv(t0, 1_000 + n * 33, 640, 360), now + 1 + n * 33 / 10);
    }
    assert_eq!(ENCODES.get() - before, 10, "15 of 30");
}

#[test]
fn a_frame_that_did_not_go_holds_the_deltas_until_a_key() {
    let lane = Lane::default();
    let (mut s, _, _) = sender(lane.clone());
    let t0 = Instant::now();
    s.process(&yuyv(t0, 0, 640, 360), 1_000);
    lane.refuse.set(true);
    s.process(&yuyv(t0, 33, 640, 360), 1_033);
    lane.refuse.set(false);
    // Spaced 500 ms from the last forced key (the first, at 1 000): deltas are held till then
    s.process(&yuyv(t0, 66, 640, 360), 1_066);
    s.process(&yuyv(t0, 600, 640, 360), 1_600);
    assert_eq!(lane.types(), [KEY, KEY]);
}

#[test]
fn a_viewers_ask_is_a_key_spaced_from_the_last_one() {
    let lane = Lane::default();
    let (mut s, signals, _) = sender(lane.clone());
    let t0 = Instant::now();
    s.process(&yuyv(t0, 0, 640, 360), 1_000);
    signals.key_asked.store(true, Ordering::Relaxed);
    s.process(&yuyv(t0, 33, 640, 360), 1_033);
    s.process(&yuyv(t0, 533, 640, 360), 1_533);
    s.process(&yuyv(t0, 566, 640, 360), 1_566);
    assert_eq!(lane.types(), [KEY, DELTA, KEY, DELTA]);
    assert!(!signals.key_asked.load(Ordering::Relaxed));
}

#[test]
fn without_a_media_key_nothing_is_encoded() {
    let lane = Lane::default();
    let (mut s, _, _) = sender(lane.clone());
    s.media_key = Arc::new(Mutex::new(MediaKeyRing::default()));
    s.process(&yuyv(Instant::now(), 0, 640, 360), 1_000);
    assert_eq!(ENCODES.get(), 0);
    assert!(lane.frames.borrow().is_empty());
}

#[test]
fn a_watch_that_starts_again_starts_on_a_key() {
    let lane = Lane::default();
    let (mut s, _, _) = sender(lane.clone());
    let t0 = Instant::now();
    s.process(&yuyv(t0, 0, 640, 360), 1_000);
    s.process(&yuyv(t0, 33, 640, 360), 1_033);
    s.watch_ended();
    s.watch_started();
    s.process(&yuyv(t0, 3_000, 640, 360), 4_000);
    assert_eq!(lane.types(), [KEY, DELTA, KEY]);
}

/// Whether `got` is `want` within one step (the scaler rounds a mid chroma to 129).
fn near(got: (u8, u8, u8), want: (u8, u8, u8)) -> bool {
    let close = |a: u8, b: u8| a.abs_diff(b) <= 1;
    close(got.0, want.0) && close(got.1, want.1) && close(got.2, want.2)
}

/// The scaler's output's first byte of each plane, for one `pixels` picture of constant values.
fn converted(pixels: CameraPixels, full_range: bool, y: u8, c: u8) -> (u8, u8, u8) {
    let (w, h) = (64, 36);
    let data = match pixels {
        CameraPixels::Yuyv => [y, c].repeat(CameraPixels::Yuyv.len(w, h) / 2),
        CameraPixels::Nv12 | CameraPixels::I420 => {
            let mut d = vec![y; (w * h) as usize];
            d.resize(pixels.len(w, h), c);
            d
        }
        CameraPixels::Bgrx | CameraPixels::Rgbx => vec![y; pixels.len(w, h)],
    };
    let frame = CameraFrame {
        data,
        width: w,
        height: h,
        pixels,
        full_range,
        at: Instant::now(),
    };
    let mut conv =
        CameraConverter::new(pixels, full_range, (w, h), (32, 18), Pixel::YUV420P).unwrap();
    let out = conv.convert(&frame).unwrap();
    (out.data(0)[0], out.data(1)[0], out.data(2)[0])
}

#[test]
fn a_full_range_camera_is_compressed_to_the_limited_range_the_stream_is_tagged_with() {
    // Limited range passes as it is
    let cases = [
        (CameraPixels::Yuyv, false, 16, 128, (16, 128, 128)),
        (CameraPixels::Yuyv, false, 235, 240, (235, 240, 240)),
        (CameraPixels::Yuyv, false, 0, 0, (0, 0, 0)),
        // Full range: black 0 -> 16, white 255 -> 235, chroma's swing into 16..240
        (CameraPixels::Yuyv, true, 0, 0, (16, 16, 16)),
        (CameraPixels::Yuyv, true, 255, 255, (235, 240, 240)),
        (CameraPixels::Nv12, true, 0, 128, (16, 128, 128)),
        (CameraPixels::I420, true, 255, 128, (235, 128, 128)),
    ];
    for (pixels, full, y, c, want) in cases {
        let got = converted(pixels, full, y, c);
        assert!(
            near(got, want),
            "{pixels:?} full {full} {y}/{c}: {got:?}, not {want:?}"
        );
    }
}

#[test]
fn every_device_layout_converts_straight_to_the_encoders_yuv() {
    // Mid grey in each layout comes out mid grey (an RGB source through BT.601 limited)
    assert!(near(
        converted(CameraPixels::Nv12, false, 128, 128),
        (128, 128, 128)
    ));
    assert!(near(
        converted(CameraPixels::I420, false, 128, 128),
        (128, 128, 128)
    ));
    let (y, u, v) = converted(CameraPixels::Bgrx, false, 128, 0);
    assert!((120..=132).contains(&y), "{y}");
    assert!(near((y, u, v), (y, 128, 128)));
    let (y, u, v) = converted(CameraPixels::Rgbx, false, 128, 0);
    assert!(near((y, u, v), (y, 128, 128)));
}

#[test]
fn a_short_picture_is_refused_not_read_past() {
    let mut conv = CameraConverter::new(
        CameraPixels::Nv12,
        false,
        (64, 36),
        (64, 36),
        Pixel::YUV420P,
    )
    .unwrap();
    let frame = CameraFrame {
        data: vec![0; 100],
        width: 64,
        height: 36,
        pixels: CameraPixels::Nv12,
        full_range: false,
        at: Instant::now(),
    };
    assert!(conv.convert(&frame).is_err());
}

#[test]
fn a_phones_encoder_gets_whole_blocks_never_more_than_the_camera_gave() {
    // Upright and lying down, 16:9 and 4:3, down the ladder
    for (size, source, want) in [
        ((360, 640), (360, 640), (352, 640)),
        ((640, 360), (640, 360), (640, 352)),
        ((360, 480), (480, 640), (352, 480)),
        ((270, 480), (360, 640), (272, 480)),
        ((180, 320), (360, 640), (176, 320)),
        ((540, 960), (576, 1024), (544, 960)),
        ((720, 1280), (720, 1280), (720, 1280)),
        ((8, 8), (8, 8), (16, 16)),
    ] {
        assert_eq!(in_blocks(size, source), want, "{size:?} of {source:?}");
    }
}

#[test]
fn pacing_is_the_pages() {
    // As share-rules.test.ts paceFrame: the first goes; a quarter early goes; earlier skips
    assert_eq!(pace(None, 0, 33_333), Some(0));
    assert_eq!(pace(Some(33_333), 33_000, 33_333), Some(66_666));
    assert_eq!(pace(Some(66_666), 40_000, 33_333), None);
    // A clock jump back over a second starts again
    assert_eq!(pace(Some(3_000_000), 1_000, 33_333), Some(1_000));
}

#[test]
fn the_real_camera_encoder_is_the_software_one_and_makes_a_key_a_viewer_can_take() {
    // l4f-video's chain, opened as the camera opens it: libx264, whatever hardware is here
    let lane = Lane::default();
    let signals = Arc::new(CameraSignals::default());
    let counts = Arc::new(CameraCounts::default());
    let mut s: CameraSender<Lane> = CameraSender::new(
        lane.clone(),
        VideoCodec::H264,
        TOP,
        SENDER,
        Arc::new(Mutex::new(keys())),
        Arc::new(AtomicU32::new(CHANNEL)),
        signals,
        counts.clone(),
        0,
    );
    let t0 = Instant::now();
    for n in 0..3u64 {
        s.process(&yuyv(t0, n * 33, 640, 360), 1_000 + n * 33);
    }
    let types = lane.types();
    assert_eq!(types.first(), Some(&KEY), "{types:?}");
    assert!(!types.is_empty());
    assert_eq!(counts.size.load(Ordering::Relaxed), 640 << 16 | 360);
}

#[test]
fn our_preview_of_a_full_range_camera_keeps_its_black_and_white() {
    // RGB for the preview: the scaler is told the range, so 0 is black and 255 white
    let rgb = |full: bool, y: u8| {
        let (w, h) = (64, 36);
        let frame = CameraFrame {
            data: [y, 128].repeat(CameraPixels::Yuyv.len(w, h) / 2),
            width: w,
            height: h,
            pixels: CameraPixels::Yuyv,
            full_range: full,
            at: Instant::now(),
        };
        let mut conv =
            CameraConverter::new(CameraPixels::Yuyv, full, (w, h), (32, 18), Pixel::RGB24).unwrap();
        conv.convert(&frame).unwrap().data(0)[0]
    };
    assert!(rgb(true, 0) <= 1, "{}", rgb(true, 0));
    assert!(rgb(true, 255) >= 254, "{}", rgb(true, 255));
    assert!(rgb(false, 16) <= 3, "{}", rgb(false, 16));
    assert!(rgb(false, 235) >= 250, "{}", rgb(false, 235));
    // Limited range read as full would be grey, not black
    assert!(rgb(true, 16) > 10);
}
