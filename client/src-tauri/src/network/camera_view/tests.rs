use super::*;
use bytes::BytesMut;
use tokio::sync::mpsc;
use voipc_protocol::codec::{decode_client_msg, try_decode_frame, PROTOCOL_VERSION};
use voipc_protocol::video::VideoPacketType;

const ME: u32 = 7;

/// A view on a connection that carries the call, what it sent the relay, what it told the page.
struct Scene {
    view: Arc<CameraView>,
    sent: mpsc::UnboundedReceiver<Vec<u8>>,
    events: Arc<Mutex<Vec<(&'static str, serde_json::Value)>>>,
    is_voice: Arc<AtomicBool>,
}

fn scene() -> Scene {
    let (tx, sent) = mpsc::unbounded_channel();
    let events: Arc<Mutex<Vec<(&'static str, serde_json::Value)>>> = Arc::default();
    let log = events.clone();
    let is_voice = Arc::new(AtomicBool::new(true));
    let view = CameraView::new(
        ME,
        ControlTx::new(tx, PROTOCOL_VERSION),
        is_voice.clone(),
        Arc::new(move |name, data| log.lock().unwrap().push((name, data))),
        Arc::new(|_, _| {}),
    );
    Scene {
        view,
        sent,
        events,
        is_voice,
    }
}

impl Scene {
    /// Every message the view queued for the relay since the last call.
    fn sent(&mut self) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        while let Ok(frame) = self.sent.try_recv() {
            let mut buf = BytesMut::from(&frame[..]);
            let payload = try_decode_frame(&mut buf).unwrap().unwrap();
            out.push(decode_client_msg(&payload).unwrap());
        }
        out
    }

    /// The watched sets told, in order.
    fn told(&mut self) -> Vec<Vec<u32>> {
        self.sent()
            .into_iter()
            .filter_map(|m| match m {
                ClientMessage::WatchCameras { user_ids, decodes } => {
                    assert_eq!(decodes, 0, "nothing said of our decoders");
                    Some(user_ids)
                }
                _ => None,
            })
            .collect()
    }

    /// A tick once the last change settled.
    fn settle(&self) {
        self.view.tick(Instant::now() + WATCH_SETTLE);
    }

    fn event_names(&self) -> Vec<&'static str> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(n, _)| *n)
            .collect()
    }

    fn tiles(&self) -> Vec<u32> {
        let mut t: Vec<u32> = self.view.inner().tiles.keys().copied().collect();
        t.sort_unstable();
        t
    }
}

/// An opened camera fragment: one whole frame of one fragment.
fn camera_frame(sender: u32, frame_id: u32, key: bool) -> VideoPacket {
    camera_frame_on(sender, 0, frame_id, key)
}

/// An opened camera fragment of the sender's `stream` (its ring's nonce prefix).
fn camera_frame_on(sender: u32, stream: u32, frame_id: u32, key: bool) -> VideoPacket {
    VideoPacket {
        packet_type: if key {
            VideoPacketType::EncryptedCameraKeyframeFragment
        } else {
            VideoPacketType::EncryptedCameraFragment
        },
        session_id: sender,
        frame_id,
        fragment_index: 0,
        fragment_count: 1,
        timestamp: frame_id * 33,
        payload: vec![0; 64],
        key_id: 0,
        stream_id: stream,
    }
}

#[test]
fn the_on_screen_tiles_of_cameras_on_are_watched_once_settled_and_each_gets_a_tile() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.started(5, VideoCodec::H264, 640, 360);
    s.view.started(ME, VideoCodec::H264, 640, 360);
    assert_eq!(
        s.event_names(),
        ["camera-started", "camera-started", "camera-started"]
    );
    // Our own tile, a tile without a camera and one off screen (9 not shown) are not asked for
    s.view.watch(vec![ME, 4, 5, 3]);
    // Nothing before it settles
    s.view.tick(Instant::now());
    assert!(s.told().is_empty());
    s.settle();
    assert_eq!(s.told(), [vec![5, 3]]);
    assert_eq!(s.tiles(), [3, 5]);
    // The same set again is not told again
    s.view.watch(vec![ME, 4, 5, 3]);
    s.settle();
    assert!(s.told().is_empty());
    // A tile scrolled away: its camera is no longer asked for, its tile closes
    s.view.watch(vec![3]);
    s.settle();
    assert_eq!(s.told(), [vec![3]]);
    assert_eq!(s.tiles(), [3]);
    assert!(s.view.watches(3) && !s.view.watches(5));
}

#[test]
fn changes_inside_the_settle_wait_are_told_as_one() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.view.started(5, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3, 5]);
    s.settle();
    assert_eq!(s.told(), [vec![3, 5]]);
}

#[test]
fn a_camera_turned_off_leaves_the_set_and_its_tile_closes() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.started(5, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3, 5]);
    s.settle();
    assert_eq!(s.told(), [vec![3, 5]]);
    s.view.stopped(5);
    assert_eq!(s.event_names().last(), Some(&"camera-stopped"));
    s.settle();
    // The relay took it out of our set itself: nothing to tell it
    assert!(s.told().is_empty());
    assert_eq!(s.tiles(), [3]);
    assert_eq!(s.view.cameras_on(), [3]);
}

#[test]
fn a_camera_back_on_after_the_relay_dropped_it_is_asked_for_again() {
    // The relay drops a stopped camera from our set: the same set must be told again (F6)
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    assert_eq!(s.told(), [vec![3]]);
    s.view.stopped(3);
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.settle();
    assert_eq!(s.told(), [vec![3]]);
}

#[test]
fn a_connection_without_the_call_watches_nothing() {
    let mut s = scene();
    s.is_voice.store(false, Ordering::Relaxed);
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    assert!(s.told().is_empty(), "nothing was told, so nothing to undo");
    assert!(s.tiles().is_empty());
}

#[test]
fn a_move_forgets_every_camera_and_closes_every_tile() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    assert_eq!(s.told(), [vec![3]]);
    s.view.forget();
    assert!(s.tiles().is_empty());
    assert!(s.view.cameras_on().is_empty());
    // The page's tiles are still on screen; the new room's camera of the same person is asked
    // for anew
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.settle();
    assert_eq!(s.told(), [vec![3]]);
}

#[test]
fn a_closed_tiles_decoder_hands_the_page_nothing_more() {
    // EB E5: a late picture of a tile that is gone would land on whoever has that tile next
    let tile = Tile::open(
        3,
        VideoCodec::H264,
        Arc::new(|_, _| {}),
        Instant::now(),
        voipc_share::camera::TileFloor::default(),
    );
    let counts = tile.counts.clone();
    let mut shown = 0;
    assert!(counts.show(|| shown += 1));
    drop(tile);
    assert!(!counts.show(|| shown += 1), "nothing once the tile closed");
    assert_eq!(shown, 1);
}

#[test]
fn a_camera_started_again_in_another_codec_gets_a_new_tile() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    assert_eq!(s.view.inner().tiles[&3].codec, VideoCodec::H264);
    s.view.started(3, VideoCodec::Vp9, 640, 360);
    s.settle();
    assert_eq!(s.view.inner().tiles[&3].codec, VideoCodec::Vp9);
    // The relay already has it in our set
    assert!(s.told().iter().all(|t| t == &[3]));
}

/// ivy, 2026-12-22: a viewer without the room's keys watched a camera. Its tile got no
/// picture, so it asked the camera for a keyframe every second for the whole call, and the
/// camera of someone everyone else could see went to a keyframe a second for all of them.
/// A tile whose frames do not open here (`key_health.rs`) asks its sender nothing.
#[test]
fn a_tile_whose_frames_do_not_open_asks_its_camera_for_no_keyframe() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    s.sent();
    let asks = |s: &mut Scene| {
        s.sent()
            .into_iter()
            .filter(|m| matches!(m, ClientMessage::RequestCameraKeyframe { user_id: 3 }))
            .count()
    };
    // No fragment of it opened: the tile waits, with nothing in it
    s.view.sealed(&[3]);
    s.view
        .tick(Instant::now() + WATCH_SETTLE + KEYFRAME_REASK_FOR_TESTS);
    assert_eq!(
        asks(&mut s),
        0,
        "nothing is asked while its frames do not open"
    );
    // They open again: the tile asks as any tile waiting for its first keyframe
    s.view.sealed(&[]);
    s.view
        .tick(Instant::now() + WATCH_SETTLE + KEYFRAME_REASK_FOR_TESTS);
    assert_eq!(asks(&mut s), 1);
}

#[test]
fn a_tile_waiting_for_a_keyframe_asks_on_a_delta_at_most_once_a_second() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    s.sent();
    let asks = |s: &mut Scene| {
        s.sent()
            .into_iter()
            .filter(|m| matches!(m, ClientMessage::RequestCameraKeyframe { user_id: 3 }))
            .count()
    };
    // A camera already running: its deltas come first, the first of them asks
    s.view.packet(&camera_frame(3, 10, false), 100, 0);
    s.view.packet(&camera_frame(3, 11, false), 100, 33);
    assert_eq!(asks(&mut s), 1);
    // ...and the tick asks again a second later while none came
    s.view
        .tick(Instant::now() + WATCH_SETTLE + KEYFRAME_REASK_FOR_TESTS);
    assert_eq!(asks(&mut s), 1);
    // Another sender's fragment never reaches this tile
    s.view.packet(&camera_frame(4, 1, true), 100, 66);
    let stats = s.view.stats();
    assert_eq!(stats.len(), 1);
    assert_eq!((stats[0].user_id, stats[0].bytes_recv), (3, 200));
}

#[test]
fn a_lost_frame_is_reported_to_its_sender_as_counts_after_the_window() {
    let mut s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    s.view.packet(&camera_frame(3, 1, true), 100, 0);
    // Frame 2 never comes: 3 waits for it past the reorder wait, then goes on with the gap
    s.view.packet(&camera_frame(3, 3, false), 100, 66);
    let deadline = s.view.deadline().expect("frame 3 waits for frame 2");
    s.view.poll(deadline);
    s.sent();
    s.view
        .tick(Instant::now() + WATCH_SETTLE + LOSS_WINDOW_FOR_TESTS);
    let reports: Vec<_> = s
        .sent()
        .into_iter()
        .filter_map(|m| match m {
            ClientMessage::CameraLossReport {
                user_id,
                frames_dropped,
                frames_received,
            } => Some((user_id, frames_dropped, frames_received)),
            _ => None,
        })
        .collect();
    assert_eq!(reports, [(3, 1, 2)]);
    // A quiet window says nothing
    s.view
        .tick(Instant::now() + WATCH_SETTLE + LOSS_WINDOW_FOR_TESTS + LOSS_WINDOW_FOR_TESTS);
    assert!(!s
        .sent()
        .iter()
        .any(|m| matches!(m, ClientMessage::CameraLossReport { .. })));
}

#[test]
fn a_camera_no_decoder_here_opens_for_is_said_once_and_not_asked_for_again() {
    let mut s = scene();
    s.view.started(3, VideoCodec::Av1, 640, 360);
    s.view.started(5, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3, 5]);
    s.settle();
    assert_eq!(s.told(), [vec![3, 5]]);
    // The tile's decoder thread finds no AV1 decoder in this build; a tick sees it (the settle's
    // own tick may have, when the thread was that quick)
    let until = Instant::now() + Duration::from_secs(5);
    while !s.event_names().contains(&"camera-error") {
        assert!(Instant::now() < until, "the decoder thread never said");
        std::thread::sleep(Duration::from_millis(5));
        s.view.tick(Instant::now());
    }
    s.view.tick(Instant::now());
    let errors = s
        .event_names()
        .iter()
        .filter(|n| **n == "camera-error")
        .count();
    assert_eq!(errors, 1, "said once");
    s.settle();
    assert_eq!(s.told(), [vec![5]]);
    assert_eq!(s.tiles(), [5]);
}

/// What the one camera pull (`view_queue::serve`, `/cameras`) answered of the WebView tile it
/// named alone.
#[derive(Debug, PartialEq)]
enum Pulled {
    /// Its frames' flags and bytes.
    Frames(Vec<(u8, Vec<u8>)>),
    /// Nothing came within the wait (204).
    Nothing,
    /// The tile is over: the WebView ends it.
    Over,
}

fn pull(gen: u64, key: bool) -> Pulled {
    let request = tauri::http::Request::builder()
        .uri(format!(
            "http://voipcframe.localhost/cameras?t={gen}.{}",
            key as u8
        ))
        .body(Vec::new())
        .unwrap();
    let r = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(crate::view_queue::serve(request));
    if r.status().as_u16() == 204 {
        return Pulled::Nothing;
    }
    assert_eq!(r.status().as_u16(), 200);
    let sections = crate::view_queue::sections(r.body());
    let [(of, state, body)] = &sections[..] else {
        panic!("one section, the tile's: {sections:?}");
    };
    assert_eq!(*of, gen);
    if *state == crate::view_queue::TILE_GONE {
        return Pulled::Over;
    }
    let mut frames = Vec::new();
    let mut p = 0;
    while p + crate::view_queue::HEADER <= body.len() {
        let len = u32::from_le_bytes(body[p..p + 4].try_into().unwrap()) as usize;
        let at = p + crate::view_queue::HEADER;
        frames.push((body[p + 4], body[at..at + len].to_vec()));
        p = at + len;
    }
    Pulled::Frames(frames)
}

/// The frames of a pull that has them.
fn pulled_frames(gen: u64) -> Vec<(u8, Vec<u8>)> {
    match pull(gen, false) {
        Pulled::Frames(frames) => frames,
        other => panic!("frames, not {other:?}"),
    }
}

/// The WebView's pulls the view announced: (user, gen, codec).
fn pulls(s: &Scene) -> Vec<(u32, u64, String)> {
    s.events
        .lock()
        .unwrap()
        .iter()
        .filter(|(n, _)| *n == "camera-pull")
        .map(|(_, d)| {
            (
                d["user_id"].as_u64().unwrap() as u32,
                d["gen"].as_u64().unwrap(),
                d["codec"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn a_camera_the_webview_decodes_is_pulled_there_and_goes_back_to_the_native_decoder_on_its_word() {
    // The Android app's WebView offers VP8 here (no other test watches a VP8 camera, so the
    // global offer touches none of theirs)
    crate::view_queue::set_codecs(&["Vp8".to_string()]);
    let mut s = scene();
    s.view.started(3, VideoCodec::Vp8, 640, 360);
    s.view.started(5, VideoCodec::H264, 640, 360);
    s.view.watch(vec![3, 5]);
    s.settle();
    assert_eq!(s.told(), [vec![3, 5]]);
    // Only the tile in a codec the WebView decodes is announced, with its own generation
    let gen = s.view.inner().tiles[&3]
        .webview()
        .expect("3 goes to the WebView");
    assert_eq!(pulls(&s), [(3, gen, "Vp8".to_string())]);
    assert_eq!(
        s.view.inner().tiles[&5].webview(),
        None,
        "5 to the native decoder"
    );
    // 3's frames reach its stream whole, the keyframe marked
    s.view.packet(&camera_frame(3, 1, true), 100, 0);
    s.view.packet(&camera_frame(3, 2, false), 100, 33);
    let frames = pulled_frames(gen);
    let flags: Vec<u8> = frames.iter().map(|f| f.0).collect();
    assert_eq!(flags, [crate::view_queue::KEY, 0]);
    assert_eq!(frames[0].1.len(), 64);
    assert_eq!(s.view.stats()[0].frames_recv, 2);
    s.sent();
    // Its sink waits for a key (its pull says so): the tick asks the sender for one
    assert_eq!(pull(gen, true), Pulled::Nothing);
    s.view
        .tick(Instant::now() + WATCH_SETTLE + KEYFRAME_REASK_FOR_TESTS);
    assert!(s
        .sent()
        .iter()
        .any(|m| matches!(m, ClientMessage::RequestCameraKeyframe { user_id: 3 })));
    // A word about an older pull of 3 changes nothing
    s.view.fallback(3, gen + 1_000);
    assert_eq!(s.view.inner().tiles[&3].webview(), Some(gen));
    // The WebView gave up on it: the native decoder takes it, the pull is over
    s.view.fallback(3, gen);
    assert_eq!(s.view.inner().tiles[&3].webview(), None);
    assert_eq!(pull(gen, false), Pulled::Over);
    assert_eq!(pulls(&s).len(), 1, "not announced again");
}

#[test]
fn a_webview_tile_scrolled_away_ends_its_pull() {
    crate::view_queue::set_codecs(&["Vp8".to_string()]);
    let mut s = scene();
    s.view.started(3, VideoCodec::Vp8, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    let (_, gen, _) = pulls(&s)[0].clone();
    s.view.watch(vec![]);
    s.settle();
    assert_eq!(s.told(), [vec![3], vec![]]);
    assert!(s.tiles().is_empty());
    assert_eq!(
        pull(gen, false),
        Pulled::Over,
        "the WebView stops pulling it"
    );
    // On screen again: a new tile, a new pull
    s.view.watch(vec![3]);
    s.settle();
    let again = pulls(&s);
    assert_eq!(again.len(), 2);
    assert_ne!(again[1].1, gen);
}

#[test]
fn a_webview_tiles_stats_are_what_the_page_drew_of_it() {
    crate::view_queue::set_codecs(&["Vp8".to_string()]);
    let s = scene();
    s.view.started(3, VideoCodec::Vp8, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    let (_, gen, _) = pulls(&s)[0].clone();
    s.view.packet(&camera_frame(3, 1, true), 100, 0);
    let drawn = |s: &Scene| {
        let st = &s.view.stats()[0];
        (st.frames_recv, st.frames_drawn, st.width, st.height)
    };
    assert_eq!(drawn(&s), (1, 0, 0, 0), "nothing drawn yet");
    let size = (640 << 16) | 360;
    for drew in [28, 30] {
        s.view.page_drew(&[PageTile {
            user_id: 3,
            gen,
            drew,
            resolution: size,
        }]);
    }
    // A report of an earlier pull of 3 is not this tile's
    s.view.page_drew(&[PageTile {
        user_id: 3,
        gen: gen + 1_000,
        drew: 99,
        resolution: 1,
    }]);
    assert_eq!(drawn(&s), (1, 58, 640, 360));
}

const KEYFRAME_REASK_FOR_TESTS: Duration = tile::KEYFRAME_REASK;
const LOSS_WINDOW_FOR_TESTS: Duration = tile::LOSS_WINDOW;

// ── The replay floor (cam-e2e-review E2): what this view showed, a tile made later drops ──

/// Hands `user`'s tile the frames `ids` of `stream` (the first a keyframe); how many it took.
fn hand(s: &Scene, user: u32, stream: u32, ids: std::ops::RangeInclusive<u32>) -> u32 {
    let before = s.received(user);
    let first = *ids.start();
    for id in ids {
        s.view
            .packet(&camera_frame_on(user, stream, id, id == first), 100, 0);
    }
    s.received(user) - before
}

impl Scene {
    /// Whole frames `user`'s tile took.
    fn received(&self, user: u32) -> u32 {
        self.view.inner().tiles[&user]
            .counts
            .received
            .load(Ordering::Relaxed)
    }

    fn watch_settled(&self, users: Vec<u32>) {
        self.view.watch(users);
        self.settle();
    }
}

const STREAM: u32 = 0x5eed_0001;

#[test]
fn a_run_this_view_showed_is_dropped_by_a_tile_made_after_it() {
    let s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.watch_settled(vec![3]);
    assert_eq!(hand(&s, 3, STREAM, 1..=10), 10);
    // Scrolled away and back: a new tile
    s.watch_settled(vec![]);
    s.watch_settled(vec![3]);
    // The relay plays the same run again, keyframe first: none of it reaches the tile
    assert_eq!(hand(&s, 3, STREAM, 1..=10), 0, "a replay of what was shown");
    assert_eq!(hand(&s, 3, STREAM, 5..=10), 0);
    // Also after the relay says the camera stopped and, later, started again
    s.view.stopped(3);
    s.settle();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.settle();
    assert_eq!(hand(&s, 3, STREAM, 1..=10), 0);
}

#[test]
fn a_tile_made_again_after_scrolling_shows_the_live_frames() {
    let s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.watch_settled(vec![3]);
    assert_eq!(hand(&s, 3, STREAM, 1..=20), 20);
    s.watch_settled(vec![]);
    // Frames 21..=30 went on while no tile watched (none came here); back on screen, the
    // camera goes on from its next keyframe
    s.watch_settled(vec![3]);
    assert_eq!(hand(&s, 3, STREAM, 31..=40), 10, "live frames show");
}

#[test]
fn a_restarted_sender_under_its_new_stream_shows() {
    let s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.watch_settled(vec![3]);
    assert_eq!(hand(&s, 3, STREAM, 1..=500), 500);
    // Its app restarted (or reconnected): a new media key ring, so a new random stream id, and
    // its frame ids start over at 0. The relay may even give it the same session id. Seconds
    // apart: the tile closes at the stop, a new one is made at the start
    s.view.stopped(3);
    s.settle();
    assert!(s.tiles().is_empty());
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.settle();
    assert_eq!(
        hand(&s, 3, STREAM + 1, 0..=9),
        10,
        "never held under the old stream's floor"
    );
    assert_eq!(
        hand(&s, 3, STREAM, 1..=500),
        0,
        "the old stream's run stays dropped"
    );
    // Another sender's floor is not this one's
    s.view.started(4, VideoCodec::H264, 640, 360);
    s.watch_settled(vec![3, 4]);
    assert_eq!(hand(&s, 4, STREAM, 1..=10), 10);
}

#[test]
fn a_room_left_forgets_what_it_showed() {
    let s = scene();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.watch_settled(vec![3]);
    assert_eq!(hand(&s, 3, STREAM, 1..=10), 10);
    s.view.forget();
    s.view.started(3, VideoCodec::H264, 640, 360);
    s.watch_settled(vec![3]);
    assert_eq!(
        hand(&s, 3, STREAM, 1..=10),
        10,
        "a new room starts with no floor"
    );
}

#[test]
fn a_webview_tile_gives_way_to_a_share_drawn_behind_every_frame_decoded_every_nth_drawn() {
    crate::view_queue::set_codecs(&["Vp8".to_string()]);
    let hidden = |frames: &[(u8, Vec<u8>)]| -> Vec<bool> {
        frames
            .iter()
            .map(|f| f.0 & crate::view_queue::HIDE != 0)
            .collect()
    };
    // The share is drawn behind: every 4th picture
    share_first::every_for_tests(Some(4));
    let s = scene();
    s.view.started(3, VideoCodec::Vp8, 640, 360);
    s.view.watch(vec![3]);
    s.settle();
    let (_, gen, _) = pulls(&s)[0].clone();
    for id in 1..=8 {
        s.view
            .packet(&camera_frame(3, id, id == 1), 100, u64::from(id) * 33);
    }
    let frames = pulled_frames(gen);
    assert_eq!(
        frames.len(),
        8,
        "every frame goes to the WebView: it decodes them all"
    );
    assert_eq!(
        hidden(&frames),
        [false, true, true, true, false, true, true, true],
        "the first drawn, then every 4th"
    );
    // The share keeps up again: every picture drawn
    share_first::every_for_tests(Some(1));
    for id in 9..=11 {
        s.view
            .packet(&camera_frame(3, id, false), 100, u64::from(id) * 33);
    }
    let frames = pulled_frames(gen);
    assert_eq!(hidden(&frames), [false, false, false]);
    share_first::every_for_tests(None);
}

// ── What a camera may cost its viewers (up to nine tiles, shown without a click) ──

/// A VP8 frame that says it holds a picture of this size; its fragment marked a delta, as a
/// changed client would.
fn sized(sender: u32, frame_id: u32, width: u16, height: u16) -> VideoPacket {
    let mut payload = vec![0x10, 0, 0, 0x9d, 0x01, 0x2a];
    payload.extend(width.to_le_bytes());
    payload.extend(height.to_le_bytes());
    payload.resize(64, 0);
    VideoPacket {
        payload,
        ..camera_frame(sender, frame_id, false)
    }
}

#[test]
fn a_camera_larger_than_any_camera_sends_is_said_and_closed_before_it_is_decoded() {
    crate::view_queue::set_codecs(&["Vp8".to_string()]);
    let mut s = scene();
    s.view.started(3, VideoCodec::Vp8, 640, 360);
    s.view.started(5, VideoCodec::Vp8, 640, 360);
    s.watch_settled(vec![3, 5]);
    let gens = pulls(&s);
    for user in [3, 5] {
        s.view.packet(&camera_frame(user, 1, true), 100, 0);
        assert_eq!(
            pulled_frames(gens.iter().find(|p| p.0 == user).unwrap().1).len(),
            1
        );
    }
    // A share's largest picture for the one, a turned phone's for the other
    s.view.packet(&sized(3, 2, 2048, 2048), 100, 33);
    s.view.packet(&sized(5, 2, 720, 1280), 100, 33);
    s.view.packet(&camera_frame(3, 3, false), 100, 66);
    assert_eq!(s.received(3), 1, "neither it nor what follows is taken");
    s.view.tick(Instant::now());
    s.settle();
    assert_eq!(s.tiles(), [5]);
    assert_eq!(s.told().last(), Some(&vec![5]), "no longer asked for");
    let events = s.events.lock().unwrap();
    let said = events.iter().find(|(n, _)| *n == "camera-error").unwrap();
    assert_eq!(said.1["user_id"], 3);
    assert_eq!(
        said.1["reason"],
        "This camera's picture is larger than VoIPC shows"
    );
}

#[test]
fn a_camera_that_floods_frames_is_held_to_a_cameras_rate() {
    crate::view_queue::set_codecs(&["Vp8".to_string()]);
    let s = scene();
    s.view.started(3, VideoCodec::Vp8, 640, 360);
    s.watch_settled(vec![3]);
    let started = Instant::now();
    assert_eq!(hand(&s, 3, STREAM, 1..=400), 400);
    let most = 46 + (started.elapsed().as_secs_f64() * 45.0) as u32;
    let held = s.view.stats()[0].frames_dropped;
    assert!(held >= 400 - most, "{held} of 400 held, {most} may pass");
}
