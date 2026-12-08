use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Mutex;

use ffmpeg_next::util::frame::video::Video;
use l4f_video::convert::Pixel;
use voipc_crypto::{MediaKey, MediaKeyRing};
use voipc_protocol::types::VideoCodec;
use voipc_protocol::video::VideoPacket;

use super::*;
use crate::ladder::START_LEVEL;

const CHANNEL: u32 = 1;
const SHARER: u32 = 7;
const SIZE: u32 = 64;
/// Long enough to take two fragments, so a reused id would repeat fragment indexes too.
const PACKET_BYTES: usize = voipc_protocol::video::MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE + 100;

/// Every sealed fragment the sender hands over, in order.
#[derive(Clone, Default)]
pub(crate) struct Wire(pub(crate) Rc<RefCell<Vec<Vec<u8>>>>);

impl VideoSink for Wire {
    fn capacity(&self) -> usize {
        usize::MAX
    }

    fn try_send(&self, packet: Vec<u8>) -> Result<(), Refused> {
        self.0.borrow_mut().push(packet);
        Ok(())
    }
}

/// An encoder that gives back two packets for every call, as one with a delay or a flush does
/// (l4f-video's encode collects every packet the call yields): a key then a delta when a key
/// is forced, else two deltas.
struct TwoPackets;

fn two_packets(force_keyframe: bool) -> Vec<EncodedFrame> {
    [force_keyframe, false]
        .into_iter()
        .enumerate()
        .map(|(n, is_keyframe)| EncodedFrame {
            data: vec![n as u8 + 1; PACKET_BYTES],
            is_keyframe,
            pts: n as i64,
        })
        .collect()
}

impl ShareEncoder for TwoPackets {
    fn open(_: VideoCodec, _: u32, _: u32, _: u32, _: u32) -> anyhow::Result<Self> {
        Ok(TwoPackets)
    }

    fn pixel_format(&self) -> Pixel {
        Pixel::YUV420P
    }

    fn set_rate(&mut self, _: u32, _: u32) -> bool {
        true
    }

    fn encode_video_frame(
        &mut self,
        _: &mut Video,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        Ok(two_packets(force_keyframe))
    }

    fn encode(
        &mut self,
        _: &[u8],
        _: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        Ok(two_packets(force_keyframe))
    }
}

thread_local! {
    /// Where this test's clock started, and how far it has run.
    static ORIGIN: Instant = Instant::now();
    static ELAPSED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// What the scripted encoders did, in order.
    static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// How many encoders opened so far; how many of the next opens the chain refuses; the
    /// pixel format the next one opens in.
    static OPENED: Cell<u32> = const { Cell::new(0) };
    static REFUSE: Cell<u32> = const { Cell::new(0) };
    static FORMAT: Cell<Pixel> = const { Cell::new(Pixel::YUV420P) };
    /// The size each scripted encoder opened at, in order.
    static OPENED_AT: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
}

/// The sender's clock in these tests: still until `advance` moves it.
pub(crate) fn test_now() -> Instant {
    ORIGIN.with(|origin| *origin) + ELAPSED.get()
}

pub(crate) fn advance(by: Duration) {
    ELAPSED.set(ELAPSED.get() + by);
}

/// What the scripted encoders did since the last look.
fn events() -> Vec<String> {
    EVENTS.take()
}

/// An encoder factory's stand-in for l4f-video's chain: each open gives the next encoder,
/// numbered, in the pixel format `FORMAT` says, or is refused while `REFUSE` counts (the whole
/// chain refused). Each encoder logs when it closes. None takes a new rate in place (as NVENC
/// and VAAPI: a ladder step rebuilds), and each gives back one packet per call, refusing a
/// frame converted for another pixel format or size.
pub(crate) struct Scripted {
    n: u32,
    format: Pixel,
    size: (u32, u32),
}

impl Scripted {
    /// One opened at `level`'s rate, as linux.rs opens a share's first encoder.
    pub(crate) fn at(level: u8) -> Scripted {
        let (kbps, fps) = level_rate(3000, 30, level, Content::Text);
        Scripted::open(VideoCodec::H264, SIZE, SIZE, kbps, fps).expect("the first encoder")
    }
}

impl ShareEncoder for Scripted {
    fn open(_: VideoCodec, w: u32, h: u32, kbps: u32, _: u32) -> anyhow::Result<Self> {
        if REFUSE.get() > 0 {
            REFUSE.set(REFUSE.get() - 1);
            EVENTS.with_borrow_mut(|e| e.push(format!("refused at {kbps}")));
            anyhow::bail!("no encoder in the chain opens");
        }
        let n = OPENED.get() + 1;
        OPENED.set(n);
        EVENTS.with_borrow_mut(|e| e.push(format!("open {n} at {kbps}")));
        OPENED_AT.with_borrow_mut(|o| o.push((w, h)));
        Ok(Scripted {
            n,
            format: FORMAT.get(),
            size: (w, h),
        })
    }

    fn pixel_format(&self) -> Pixel {
        self.format
    }

    fn set_rate(&mut self, _: u32, _: u32) -> bool {
        false
    }

    fn encode_video_frame(
        &mut self,
        frame: &mut Video,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        anyhow::ensure!(
            frame.format() == self.format,
            "a {:?} frame for a {:?} encoder",
            frame.format(),
            self.format
        );
        anyhow::ensure!(
            (frame.width(), frame.height()) == self.size,
            "a {}x{} frame for a {:?} encoder",
            frame.width(),
            frame.height(),
            self.size
        );
        self.encode(&[], 0, force_keyframe)
    }

    fn encode(
        &mut self,
        _: &[u8],
        _: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<EncodedFrame>> {
        Ok(vec![EncodedFrame {
            data: vec![self.n as u8; 100],
            is_keyframe: force_keyframe,
            pts: 0,
        }])
    }
}

impl Drop for Scripted {
    fn drop(&mut self) {
        let n = self.n;
        EVENTS.with_borrow_mut(|e| e.push(format!("close {n}")));
    }
}

/// The packet type of each sealed fragment, in order.
pub(crate) fn types(wire: &Wire) -> Vec<u8> {
    wire.0.take().iter().map(|bytes| bytes[0]).collect()
}

pub(crate) const DELTA: u8 = 0x13;
pub(crate) const KEY: u8 = 0x14;

/// The channel's media key, as the sharer and a viewer both hold it.
fn keys() -> MediaKeyRing {
    let mut ring = MediaKeyRing::default();
    ring.install(MediaKey::new(CHANNEL, 1, SHARER, [7u8; 32]), CHANNEL);
    ring
}

/// A sharer with one viewer and the channel's key, as linux.rs builds one, around `encoder`.
pub(crate) fn processor<E: ShareEncoder>(encoder: E, wire: Wire) -> FrameProcessor<Wire, E> {
    processor_on(encoder, wire)
}

/// [`processor`] sending into any sink.
pub(crate) fn processor_on<S: VideoSink, E: ShareEncoder>(
    encoder: E,
    wire: S,
) -> FrameProcessor<S, E> {
    FrameProcessor {
        encoder: Some(encoder),
        codec: VideoCodec::H264,
        i420_buf: Vec::new(),
        full_res_i420_buf: Vec::new(),
        converter: None,
        keys: Default::default(),
        start_time: test_now(),
        target_width: SIZE,
        target_height: SIZE,
        tier: (SIZE, SIZE),
        content: Content::Text,
        start_level: START_LEVEL,
        source: (0, 0),
        resize: None,
        active: Arc::new(AtomicBool::new(true)),
        keyframe_requests: Arc::default(),
        loss_ms: Arc::default(),
        base_bitrate_kbps: 3000,
        base_fps: 30,
        level: START_LEVEL,
        level_changed: test_now(),
        last_change: Change::Start,
        climb_wait_ms: CLIMB_AFTER_MS,
        sent_since_start: false,
        video_tx: wire,
        session_id: SHARER,
        media_key: Arc::new(Mutex::new(keys())),
        channel_id: Arc::new(AtomicU32::new(CHANNEL)),
        frames_sent: Arc::default(),
        bytes_sent: Arc::default(),
        going_out: Arc::default(),
        viewers: Arc::new(AtomicU32::new(1)),
        watched: false,
        clock: test_now,
        times: EncodeTimes::default(),
    }
}

/// A grey BGRA capture at the share's size.
pub(crate) fn captured() -> CapturedFrame {
    captured_at(SIZE, SIZE)
}

/// A grey BGRA capture of `w` x `h`.
fn captured_at(w: u32, h: u32) -> CapturedFrame {
    CapturedFrame {
        pixels: vec![0x80; (w * h * 4) as usize],
        width: w as usize,
        height: h as usize,
        stride: (w * 4) as usize,
        fmt: PixFmt::Bgra,
        at: test_now(),
    }
}

/// The sizes the scripted encoders opened at since the last look.
fn opened_at() -> Vec<(u32, u32)> {
    OPENED_AT.take()
}

/// FA-2 F9: a source of another shape than the tier's box (a 16:10 screen, a window) goes out in
/// its own shape, never bent into the box: the watch's first frame owes a key anyway, so the
/// encoder opens again at the source's size at once, and every frame is converted to it.
#[test]
fn a_source_of_another_shape_goes_out_in_its_own_shape_from_the_first_frame() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    assert_eq!(opened_at(), [(SIZE, SIZE)], "opened at the tier's box");
    // 64x40 within the 64x64 box's pixels: sent 1:1
    p.process(&captured_at(64, 40), true);
    assert_eq!(opened_at(), [(64, 40)]);
    assert_eq!((p.target_width, p.target_height), (64, 40));
    assert_eq!(
        types(&wire),
        [KEY],
        "one key, from the encoder at the source's size"
    );
    p.process(&captured_at(64, 40), true);
    assert_eq!(types(&wire), [DELTA]);
    assert!(opened_at().is_empty());
}

/// A size change mid-share (a window being dragged changes size on every frame) waits until the
/// source has held the new size for RESIZE_SETTLE: each reopen sends a key. Meanwhile its frames
/// are scaled into the old size; a size that changes again starts the wait over.
#[test]
fn a_size_change_mid_share_waits_until_the_source_holds_it() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.process(&captured(), true);
    assert_eq!(types(&wire), [KEY]);
    opened_at();

    p.process(&captured_at(48, 40), true);
    advance(RESIZE_SETTLE / 2);
    p.process(&captured_at(50, 40), true);
    advance(RESIZE_SETTLE / 2);
    p.process(&captured_at(50, 40), true);
    assert!(opened_at().is_empty(), "still dragging: no reopen");
    assert_eq!(
        types(&wire),
        [DELTA, DELTA, DELTA],
        "scaled into 64x64, no key"
    );

    advance(RESIZE_SETTLE / 2);
    p.process(&captured_at(50, 40), true);
    assert_eq!(
        opened_at(),
        [(50, 40)],
        "held for RESIZE_SETTLE: the encoder follows"
    );
    assert_eq!(types(&wire), [KEY]);
    p.process(&captured_at(50, 40), true);
    assert_eq!(types(&wire), [DELTA]);
}

/// An odd source sent 1:1 is cropped to even (4:2:0), its last column and row left out, rather
/// than every pixel resampled by a hair; a larger one is scaled to the tier's pixels in its shape.
#[test]
fn an_odd_source_is_cropped_to_even_and_a_larger_one_scaled_in_its_shape() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    opened_at();
    p.process(&captured_at(61, 41), true);
    assert_eq!(opened_at(), [(60, 40)]);
    assert_eq!(p.converter.as_ref().map(|c| c.src_dims()), Some((60, 40)));
    assert_eq!(types(&wire), [KEY]);

    // 128x80 is 2.5x the box's pixels: scaled by sqrt(1 / 2.5) to 80x50, after RESIZE_SETTLE
    p.process(&captured_at(128, 80), true);
    advance(RESIZE_SETTLE);
    p.process(&captured_at(128, 80), true);
    assert_eq!(opened_at(), [(80, 50)]);
    assert_eq!(p.converter.as_ref().map(|c| c.src_dims()), Some((128, 80)));
    assert_eq!(types(&wire), [DELTA, KEY]);
}

/// D1: an encoder that gives back two packets for one captured frame. Each packet goes under
/// a frame id of its own, so no two sealed fragments share a nonce (stream ‖ frame id ‖ packet
/// type ‖ fragment index) under the key; all open, and the ids rise in the order sent.
#[test]
fn every_packet_of_one_encode_goes_under_a_frame_id_of_its_own() {
    let wire = Wire::default();
    let mut p = processor(TwoPackets, wire.clone());
    // The first watched frame forces a key (a key and a delta), the second does not (two deltas)
    p.process(&captured(), true);
    p.process(&captured(), true);

    let sealed = wire.0.take();
    assert_eq!(
        sealed.len(),
        8,
        "two frames of two packets of two fragments"
    );
    let mut viewer = keys();
    let mut nonces = HashSet::new();
    let mut ids = Vec::new();
    for bytes in &sealed {
        let packet = VideoPacket::from_bytes(bytes).expect("a sealed fragment");
        let nonce = (
            packet.stream_id,
            packet.frame_id,
            bytes[0],
            packet.fragment_index,
        );
        assert!(
            nonces.insert(nonce),
            "nonce reused: frame {} type {:#04x} fragment {}",
            packet.frame_id,
            bytes[0],
            packet.fragment_index
        );
        let key = viewer
            .get_for(CHANNEL, packet.session_id, packet.stream_id, packet.key_id)
            .expect("the channel's key");
        let aad = voipc_crypto::build_aad(CHANNEL, bytes[0], packet.session_id);
        voipc_crypto::media_decrypt(
            key,
            packet.stream_id,
            packet.frame_id,
            packet.fragment_index as u32,
            &aad,
            &packet.payload,
        )
        .expect("each fragment opens");
        if packet.fragment_index == 0 {
            ids.push(packet.frame_id);
        }
    }
    assert_eq!(ids.len(), 4);
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "one id per packet, rising in send order: {ids:?}"
    );
    assert_eq!(p.frames_sent.load(Ordering::Relaxed), 2);
}

/// A ladder step on an encoder that cannot take a new rate in place (NVENC, VAAPI) closes the
/// old encoder before it opens the new one: with both open for a moment, NVENC (driver
/// 620.73.04) crashed the process in its driver on 8 of 9 ladder runs; closed first, on 0 of 7.
#[test]
fn a_rebuild_closes_the_old_encoder_before_it_opens_the_new_one() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.process(&captured(), true);
    assert_eq!(types(&wire), [KEY]);

    p.set_level(2, Change::Down);
    assert_eq!(events(), ["open 1 at 1800", "close 1", "open 2 at 1200"]);
    assert_eq!(p.level, 2);
    p.process(&captured(), true);
    assert_eq!(types(&wire), [KEY], "a new encoder starts on a key");
    p.process(&captured(), true);
    assert_eq!(types(&wire), [DELTA]);
}

/// Row 4.3: a video share's lower rungs keep its frames and shrink the picture: a step to level 2
/// opens the encoder again at 2/3 of the source's size, level 3 at half; a text share keeps its
/// size and drops frames.
#[test]
fn a_video_share_shrinks_on_its_lower_rungs_and_a_text_share_keeps_its_size() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.content = Content::Video;
    p.process(&captured(), true);
    let _ = (opened_at(), events(), types(&wire));
    p.set_level(2, Change::Down);
    assert_eq!(opened_at(), [(42, 42)], "2/3 of 64, even");
    assert_eq!((p.target_width, p.target_height), (42, 42));
    assert_eq!(
        p.frame_interval(),
        Duration::from_secs(1) / 30,
        "its frames kept"
    );
    p.process(&captured(), true);
    assert_eq!(types(&wire), [KEY], "the smaller picture starts on a key");
    p.set_level(3, Change::Down);
    assert_eq!(opened_at(), [(32, 32)]);
    p.process(&captured(), true);
    assert!(
        opened_at().is_empty(),
        "the source's next frame keeps the rung's size"
    );
    // Back up: the full size again
    p.set_level(1, Change::Up);
    assert_eq!(opened_at(), [(SIZE, SIZE)]);

    let text = Wire::default();
    let mut t = processor(Scripted::at(START_LEVEL), text.clone());
    t.process(&captured(), true);
    let _ = opened_at();
    t.set_level(5, Change::Down);
    assert_eq!(
        (t.target_width, t.target_height),
        (SIZE, SIZE),
        "text keeps its size"
    );
    assert_eq!(
        t.frame_interval(),
        Duration::from_secs(6) / 30,
        "and shows 5 fps"
    );
}

/// The closed encoder need not open again: the chain's next one may (l4f-video's open walks
/// them), in another pixel format (QSV takes NV12). The frame path converts for the encoder it
/// now has, and starts it on a key.
#[test]
fn a_rebuild_onto_another_encoder_converts_for_it_and_starts_on_a_key() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.process(&captured(), true);
    assert_eq!(types(&wire), [KEY]);

    FORMAT.set(Pixel::NV12);
    p.set_level(2, Change::Down);
    assert_eq!(events(), ["open 1 at 1800", "close 1", "open 2 at 1200"]);
    p.process(&captured(), true);
    assert_eq!(
        types(&wire),
        [KEY],
        "encoder 2 took an NV12 frame and sent a key"
    );
}

/// When no encoder in the chain opens, the old one is gone all the same, and the level stays:
/// the share encodes nothing (no frame id spent, an owed key still owed) until a try after
/// [`REOPEN_AFTER`] opens one at its level, whose first frame is a key.
#[test]
fn with_no_encoder_open_nothing_is_encoded_until_a_later_try_opens_one() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.process(&captured(), true);
    assert_eq!(types(&wire), [KEY]);

    REFUSE.set(1);
    p.set_level(2, Change::Down);
    assert_eq!(events(), ["open 1 at 1800", "close 1", "refused at 1200"]);
    assert!(p.encoder.is_none());
    assert_eq!(p.level, START_LEVEL);

    // A viewer asks for a key meanwhile
    p.keyframe_requests.fetch_add(1, Ordering::Relaxed);
    advance(REOPEN_AFTER - Duration::from_millis(1));
    p.process(&captured(), true);
    assert!(types(&wire).is_empty());
    assert!(events().is_empty(), "no try before REOPEN_AFTER");
    // A frame id is taken only with the `Encoded` it goes into
    assert!(
        p.encode(&captured(), true).is_none(),
        "nothing encoded, no frame id spent"
    );
    assert!(
        p.keyframe_requests.load(Ordering::Relaxed) > 0,
        "the key stays owed"
    );

    advance(Duration::from_millis(1));
    p.process(&captured(), true);
    assert_eq!(events(), ["open 2 at 1800"], "again, at the share's level");
    assert_eq!(types(&wire), [KEY]);
    assert_eq!(p.level, START_LEVEL);
}

/// 2.5: a frame is stamped when it was captured, not when it was encoded: the conversion's and
/// the pacing's wait are not in the timestamps, so a viewer's playout clock sees the capture
/// spacing.
#[test]
fn a_frame_is_stamped_at_capture() {
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    advance(Duration::from_millis(100));
    let frame = captured();
    advance(Duration::from_millis(25)); // the slot's wait and the conversion
    p.process(&frame, true);
    let sent = wire.0.take();
    assert!(!sent.is_empty());
    for bytes in &sent {
        let packet = VideoPacket::from_bytes(bytes).unwrap();
        assert_eq!(
            packet.timestamp, 100,
            "captured 100 ms into the share, sent at 125"
        );
    }
}

/// Row 4.4: over the TCP fallback a share's video starts one level lower (`ladder::start_level`),
/// and the start comes back to it when a watch starts again.
#[test]
fn over_the_tunnel_a_share_starts_one_level_lower() {
    use crate::ladder::start_level;
    assert_eq!(start_level(false), START_LEVEL);
    assert_eq!(start_level(true), START_LEVEL + 1);
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.start_level = start_level(true);
    p.process(&captured(), true);
    assert_eq!(
        p.level,
        START_LEVEL + 1,
        "the watch's first frame at the tunnel's start"
    );
    assert_eq!(p.last_change, Change::Start);
}

/// P4b item 1: over the TCP fallback a share on a link with room reaches full quality 7 s in:
/// the tunnel's start climbs once the path showed room (`ladder::ROOM_SHOWN_MS` without loss),
/// and the climb after it comes 5 s later, as the plain start's first; before, that one waited
/// `CLIMB_AFTER_MS` (level 0 at 20 s on the share bench).
#[test]
fn over_the_tunnel_a_share_with_room_reaches_full_quality_seven_seconds_in() {
    use crate::ladder::{start_level, FIRST_CLIMB_MS, ROOM_SHOWN_MS};
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.start_level = start_level(true);
    p.process(&captured(), true);
    assert_eq!(p.level, START_LEVEL + 1);
    advance(Duration::from_millis(ROOM_SHOWN_MS - 1));
    p.process(&captured(), true);
    assert_eq!(p.level, START_LEVEL + 1, "not before the path showed room");
    advance(Duration::from_millis(1));
    p.process(&captured(), true);
    assert_eq!(
        (p.level, p.last_change, p.climb_wait_ms),
        (START_LEVEL, Change::Up, FIRST_CLIMB_MS),
        "2 s without loss: a climb, the next one 5 s after it"
    );
    advance(Duration::from_millis(4_999));
    p.process(&captured(), true);
    assert_eq!(p.level, START_LEVEL);
    advance(Duration::from_millis(1));
    p.process(&captured(), true);
    assert_eq!(
        (p.level, p.last_change),
        (0, Change::Up),
        "full quality 7 s in"
    );
    assert!(!types(&wire).is_empty());
}

/// Review R2: the climb that ends the tunnel's start is a climb. A loss 100 ms after it (a
/// viewer's report, or a delta skipped for want of room, which counts as loss) steps the share
/// back at once, not after the start's 3 s hold, and the next try waits twice the wait after a
/// step down, as before P4b.
#[test]
fn over_the_tunnel_a_loss_right_after_the_first_climb_steps_back_at_once() {
    use crate::ladder::{start_level, CLIMB_AFTER_MS, ROOM_SHOWN_MS};
    let wire = Wire::default();
    let mut p = processor(Scripted::at(START_LEVEL), wire.clone());
    p.start_level = start_level(true);
    p.process(&captured(), true);
    advance(Duration::from_millis(ROOM_SHOWN_MS));
    p.process(&captured(), true);
    assert_eq!(p.level, START_LEVEL);
    advance(Duration::from_millis(100));
    p.loss_ms.store(epoch_ms(), Ordering::Relaxed);
    p.process(&captured(), true);
    assert_eq!(
        (p.level, p.last_change, p.climb_wait_ms),
        (START_LEVEL + 1, Change::Down, 2 * CLIMB_AFTER_MS),
        "back within one adapt"
    );
    assert!(!types(&wire).is_empty());
}

/// A wire whose connection has not taken everything yet while `waiting` says so.
struct Backed {
    wire: Wire,
    waiting: Rc<Cell<bool>>,
}

impl VideoSink for Backed {
    fn capacity(&self) -> usize {
        self.wire.capacity()
    }

    fn try_send(&self, packet: Vec<u8>) -> Result<(), Refused> {
        self.wire.try_send(packet)
    }

    fn waiting(&self) -> bool {
        self.waiting.get()
    }
}

/// Row 4.3: on the bottom rung video yields to voice, as the browser sharer's gate at 0: while
/// fragments of ours still wait to go out, a frame is not encoded (no frame id taken, an owed
/// key stays owed); once none wait it goes. Above the bottom rung frames go as before.
#[test]
fn on_the_bottom_rung_a_frame_waits_until_nothing_of_ours_waits_to_go_out() {
    use crate::ladder::{yields_to_voice, BOTTOM};
    assert!(yields_to_voice(BOTTOM, true));
    assert!(!yields_to_voice(BOTTOM, false));
    assert!(!yields_to_voice(BOTTOM - 1, true));

    let waiting = Rc::new(Cell::new(true));
    let wire = Wire::default();
    let sink = Backed {
        wire: wire.clone(),
        waiting: waiting.clone(),
    };
    let mut p = processor_on(Scripted::at(BOTTOM), sink);
    p.level = BOTTOM;
    p.start_level = START_LEVEL;
    // The watch's first frame owes a key; something of ours still waits: nothing is encoded
    p.process(&captured(), true);
    p.process(&captured(), true);
    assert!(types(&wire).is_empty(), "nothing encoded while ours wait");
    assert_eq!(p.level, BOTTOM);
    // The queue drained: the owed key goes, then deltas
    waiting.set(false);
    p.process(&captured(), true);
    p.process(&captured(), true);
    assert_eq!(types(&wire), vec![KEY, DELTA]);
    // One rung up, a waiting queue does not hold a frame back
    waiting.set(true);
    p.level = BOTTOM - 1;
    p.process(&captured(), true);
    assert_eq!(types(&wire), vec![DELTA]);
}

/// A wire with room for `room` fragments (the connection's video channel filling up).
struct Narrow {
    wire: Wire,
    room: Rc<Cell<usize>>,
}

impl VideoSink for Narrow {
    fn capacity(&self) -> usize {
        self.room.get()
    }

    fn try_send(&self, packet: Vec<u8>) -> Result<(), Refused> {
        self.wire.try_send(packet)
    }
}

/// OP-F7: the sharer's frame rate counts the frames that went out, not a delta skipped for lack
/// of room; its stats say the level, size and frame rate the last one went out at.
#[test]
fn a_delta_skipped_for_lack_of_room_is_not_counted_as_sent() {
    use crate::stats::Out;
    let room = Rc::new(Cell::new(usize::MAX));
    let wire = Wire::default();
    let sink = Narrow {
        wire: wire.clone(),
        room: room.clone(),
    };
    let mut p = processor_on(Scripted::at(START_LEVEL), sink);
    assert_eq!(p.going_out.get(), None, "nothing went out yet");
    p.process(&captured(), true);
    p.process(&captured(), true);
    assert_eq!(types(&wire), vec![KEY, DELTA]);
    assert_eq!(p.frames_sent.load(Ordering::Relaxed), 2);
    let (_, fps) = level_rate(3000, 30, START_LEVEL, Content::Text);
    assert_eq!(
        p.going_out.get(),
        Some(Out {
            level: START_LEVEL,
            width: SIZE as u16,
            height: SIZE as u16,
            fps: fps as u8
        })
    );
    // The channel is full: the next delta is skipped, and owes a key
    room.set(0);
    p.process(&captured(), true);
    assert!(types(&wire).is_empty(), "nothing went out");
    assert_eq!(
        p.frames_sent.load(Ordering::Relaxed),
        2,
        "a skipped delta is not a frame sent"
    );
}
