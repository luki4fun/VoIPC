use super::*;
use crate::perf_check::clips::ClipFrame;
use std::sync::atomic::AtomicBool;
use voipc_protocol::types::VideoCodec;

/// A clip of `n` one-byte frames (the byte is the frame's index), the first a keyframe.
fn clip(n: u8, fps: u32) -> Arc<Clip> {
    Arc::new(Clip {
        frames: (0..n)
            .map(|i| ClipFrame {
                data: vec![i],
                key: i == 0,
            })
            .collect(),
        fps,
    })
}

/// What a sink got: (frame index, key, captured_ms, hide).
type Got = Arc<Mutex<Vec<(u8, bool, u32, bool)>>>;

/// A sink that keeps what it got, waits for a key while told so, and is over once told so.
struct Rec {
    got: Got,
    wants_key: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
}

impl Out for Rec {
    fn push(&mut self, f: Whole) -> Pushed {
        if self.over.load(Ordering::Relaxed) {
            return Pushed::Native(f.data);
        }
        self.got
            .lock()
            .unwrap()
            .push((f.data[0], f.key, f.captured_ms, f.hide));
        Pushed::Queued
    }
    fn wants_key(&self) -> bool {
        self.wants_key.load(Ordering::Relaxed)
    }
}

struct Sink {
    got: Got,
    wants_key: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
}

fn sink() -> (Sink, Box<dyn Out>) {
    let s = Sink {
        got: Got::default(),
        wants_key: Arc::default(),
        over: Arc::default(),
    };
    let out = Box::new(Rec {
        got: s.got.clone(),
        wants_key: s.wants_key.clone(),
        over: s.over.clone(),
    });
    (s, out)
}

const MS: Duration = Duration::from_millis(1);

/// Runs `s` on a virtual clock from `from` to `to` ms, a step a ms, the tiles handing every
/// `every`-th picture on.
fn run(s: &mut Schedule, from: u64, to: u64, every: u32) -> Result<(), End> {
    for t in from..=to {
        s.send_due(MS * t as u32, every)?;
    }
    Ok(())
}

#[test]
fn the_share_loops_its_clip_and_its_stamps_keep_rising_across_loops() {
    let (share, out) = sink();
    let mut s = Schedule::new(clip(3, 10), out, Duration::ZERO).unwrap();
    run(&mut s, 0, 700, 1).unwrap();
    let got = share.got.lock().unwrap().clone();
    // A frame every 100 ms, the clip over and over, each loop starting on its keyframe
    assert_eq!(
        got.iter().map(|g| g.0).collect::<Vec<_>>(),
        [0, 1, 2, 0, 1, 2, 0, 1]
    );
    assert!(got.iter().all(|g| g.1 == (g.0 == 0)));
    assert_eq!(
        got.iter().map(|g| g.2).collect::<Vec<_>>(),
        [0, 100, 200, 300, 400, 500, 600, 700],
        "stamped when due, never back at a loop"
    );
    assert!(got.iter().all(|g| !g.3), "the share is never hidden");
    assert_eq!(s.share_pushed, 8);
    assert_eq!(s.next_due(), MS * 800);
}

#[test]
fn a_sink_that_waits_for_a_key_gets_the_first_frame_again_at_most_once_a_second() {
    let (share, out) = sink();
    // Two seconds of clip: its own loop never comes within the test
    let mut s = Schedule::new(clip(20, 10), out, Duration::ZERO).unwrap();
    run(&mut s, 0, 150, 1).unwrap();
    // From here its sink waits for a keyframe the whole time
    share.wants_key.store(true, Ordering::Relaxed);
    run(&mut s, 151, 2_500, 1).unwrap();
    let got = share.got.lock().unwrap().clone();
    let firsts: Vec<u32> = got.iter().filter(|g| g.0 == 0).map(|g| g.2).collect();
    // 0 (the start), then a restart at its next frame, and again only a second after the last
    assert_eq!(firsts, [0, 200, 1200, 2200]);
    assert_eq!(s.restarts, 3);
    assert!(
        got.iter().all(|g| g.1 == (g.0 == 0)),
        "a restart starts on the keyframe"
    );
    // A sink that no longer waits: the clip plays through
    share.wants_key.store(false, Ordering::Relaxed);
    run(&mut s, 2_501, 4_000, 1).unwrap();
    assert_eq!(s.restarts, 3);
}

#[test]
fn the_tiles_start_staggered_and_hide_what_the_share_first_rule_says() {
    let (share, out) = sink();
    let mut s = Schedule::new(clip(6, 60), out, Duration::ZERO).unwrap();
    let tiles: Vec<(Sink, Box<dyn Out>)> = (0..4).map(|_| sink()).collect();
    let (tiles, outs): (Vec<Sink>, Vec<Box<dyn Out>>) = tiles.into_iter().unzip();
    s.set_tiles(clip(4, 30), outs, MS * 100);
    run(&mut s, 0, 400, 2).unwrap();
    for (k, t) in tiles.iter().enumerate() {
        let got = t.got.lock().unwrap().clone();
        assert_eq!(
            got[0].2,
            100 + 8 * k as u32,
            "tile {k} starts 8 ms after the last"
        );
        // Every other picture hidden, the first shown, as a real tile with `every` 2
        assert_eq!(
            got.iter().map(|g| g.3).take(4).collect::<Vec<_>>(),
            [false, true, false, true]
        );
    }
    assert!(share.got.lock().unwrap().iter().all(|g| !g.3));
    // Every picture handed on again: none hidden from here
    let before = tiles[0].got.lock().unwrap().len();
    run(&mut s, 401, 600, 1).unwrap();
    assert!(tiles[0].got.lock().unwrap()[before..].iter().all(|g| !g.3));
    // The tiles go: the share goes on alone
    s.set_tiles(clip(4, 30), Vec::new(), MS * 600);
    let (share_n, tile_n) = (s.share_pushed, s.tile_pushed);
    run(&mut s, 601, 700, 1).unwrap();
    assert_eq!(s.tile_pushed, tile_n);
    assert!(s.share_pushed > share_n);
}

#[test]
fn the_replay_ends_once_its_share_watch_is_over() {
    let (share, out) = sink();
    let mut s = Schedule::new(clip(3, 10), out, Duration::ZERO).unwrap();
    run(&mut s, 0, 150, 1).unwrap();
    share.over.store(true, Ordering::Relaxed);
    assert_eq!(run(&mut s, 151, 300, 1), Err(End::ShareGone));
}

#[test]
fn a_held_thread_goes_on_from_now_instead_of_in_a_burst() {
    let (share, out) = sink();
    let mut s = Schedule::new(clip(3, 10), out, Duration::ZERO).unwrap();
    run(&mut s, 0, 100, 1).unwrap();
    // Two seconds with no turn
    s.send_due(MS * 2_100, 1).unwrap();
    let got = share.got.lock().unwrap().clone();
    assert_eq!(got.len(), 3, "one frame, not twenty");
    assert_eq!(got[2].2, 2_100);
    assert!(s.next_due() > MS * 2_100);
}

#[test]
fn replayed_tiles_reach_the_page_through_the_one_camera_pull() {
    // The pull tests' codec (network/camera_view/tests.rs offers VP8 the same way)
    view_queue::set_codecs(&["Vp8".to_string()]);
    // A VP8 keyframe header the caps let through, then deltas
    let key = vec![
        0x50, 0x2f, 0x02, 0x9d, 0x01, 0x2a, 0x56, 0x05, 0x00, 0x03, 0, 0,
    ];
    let camera = Arc::new(Clip {
        frames: vec![
            ClipFrame {
                data: key.clone(),
                key: true,
            },
            ClipFrame {
                data: vec![1, 2],
                key: false,
            },
            ClipFrame {
                data: vec![3, 4],
                key: false,
            },
        ],
        fps: 30,
    });
    let (_share, out) = sink();
    let mut s = Schedule::new(clip(2, 60), out, Duration::ZERO).unwrap();
    let feeds: Vec<CameraFeed> = (0..2)
        .map(|_| view_queue::camera(VideoCodec::Vp8).unwrap())
        .collect();
    let gens: Vec<u64> = feeds.iter().map(CameraFeed::gen).collect();
    s.set_tiles(
        camera,
        feeds
            .into_iter()
            .map(|f| Box::new(f) as Box<dyn Out>)
            .collect(),
        Duration::ZERO,
    );
    run(&mut s, 0, 110, 1).unwrap();
    let request = tauri::http::Request::builder()
        .uri(format!(
            "http://voipcframe.localhost/cameras?t={}.0,{}.0",
            gens[0], gens[1]
        ))
        .body(Vec::new())
        .unwrap();
    let r = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(view_queue::serve(request));
    assert_eq!(r.status().as_u16(), 200);
    let sections = view_queue::sections(r.body());
    assert_eq!(sections.len(), 2, "both tiles in one answer");
    for ((gen, state, body), want) in sections.iter().zip(&gens) {
        assert_eq!((*gen, *state), (*want, view_queue::TILE_FRAMES));
        // (flags, captured_ms, bytes) of each record
        let mut got = Vec::new();
        let mut p = 0;
        while p + view_queue::HEADER <= body.len() {
            let len = u32::from_le_bytes(body[p..p + 4].try_into().unwrap()) as usize;
            let captured = u32::from_le_bytes(body[p + 17..p + 21].try_into().unwrap());
            let at = p + view_queue::HEADER;
            got.push((body[p + 4], captured, body[at..at + len].to_vec()));
            p = at + len;
        }
        // 0, 33, 66, 100 ms (the second tile 8 ms later): the clip looped, its key marked
        assert_eq!(got[0], (view_queue::KEY, got[0].1, key.clone()));
        assert_eq!(got[1].0 & view_queue::KEY, 0);
        assert_eq!(
            got[3].0,
            view_queue::KEY,
            "the loop starts on its keyframe again"
        );
        assert!(got.windows(2).all(|w| w[1].1 > w[0].1), "stamps rise");
    }
    // The tiles go: the next pull says they are over
    s.set_tiles(
        Arc::new(Clip {
            frames: Vec::new(),
            fps: 30,
        }),
        Vec::new(),
        MS * 100,
    );
    let request = tauri::http::Request::builder()
        .uri(format!(
            "http://voipcframe.localhost/cameras?t={}.0",
            gens[0]
        ))
        .body(Vec::new())
        .unwrap();
    let r = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(view_queue::serve(request));
    let sections = view_queue::sections(r.body());
    assert_eq!(sections[0].1, view_queue::TILE_GONE);
}

/// What a camera pull says of the tile `gen` now: None for nothing yet (a live tile with no
/// frame waits out the pull).
fn tile_state(gen: u64) -> Option<u8> {
    let request = tauri::http::Request::builder()
        .uri(format!("http://voipcframe.localhost/cameras?t={gen}.0"))
        .body(Vec::new())
        .unwrap();
    let r = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(view_queue::serve(request));
    view_queue::sections(r.body()).first().map(|s| s.1)
}

#[test]
fn tiles_not_taken_yet_go_when_the_replay_ends_however_it_ends() {
    view_queue::set_codecs(&["Vp8".to_string()]);
    let shared = Shared::default();
    let waiting = view_queue::camera(VideoCodec::Vp8).unwrap();
    let gen = waiting.gen();
    // Set just before the thread's end: it never takes them
    shared.set_tiles(vec![waiting]);
    assert_eq!(tile_state(gen), None, "the tile lives, nothing sent yet");
    shared.finish(End::TimeUp);
    assert_eq!(shared.ended(), Some(End::TimeUp));
    assert_eq!(
        tile_state(gen),
        Some(view_queue::TILE_GONE),
        "gone with the replay"
    );
    // Tiles set after the end are not kept either
    let late = view_queue::camera(VideoCodec::Vp8).unwrap();
    let gen = late.gen();
    shared.set_tiles(vec![late]);
    assert_eq!(tile_state(gen), Some(view_queue::TILE_GONE));
}
