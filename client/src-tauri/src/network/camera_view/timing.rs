//! What watching cameras costs (1.17): one `camera view:` line every 10 s while camera frames
//! come in, nothing otherwise: frames that came whole, decoded and made pictures for the page
//! (or handed whole to a WebView that decodes them) across all tiles, those that gave way to a
//! watched share (`share_first.rs`), the decode and JPEG times, and what the page said it drew
//! (`report_camera_view`). One connection watches cameras at a time, so one tally serves; a
//! share's own line is `view_timing.rs`.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::info;

use crate::view_timing::Tally;

const WINDOW: Duration = Duration::from_secs(10);

struct Window {
    start: Option<Instant>,
    tiles: usize,
    came: u32,
    decoded: u32,
    emitted: u32,
    gave_way: u32,
    picture_bytes: u64,
    decode: Tally,
    jpeg: Tally,
    page_span: Duration,
    page_drew: u32,
    page_came: u32,
}

impl Window {
    const fn new() -> Self {
        Window {
            start: None,
            tiles: 0,
            came: 0,
            decoded: 0,
            emitted: 0,
            gave_way: 0,
            picture_bytes: 0,
            decode: Tally::new(),
            jpeg: Tally::new(),
            page_span: Duration::ZERO,
            page_drew: 0,
            page_came: 0,
        }
    }
}

static WINDOW_NOW: Mutex<Window> = Mutex::new(Window::new());

/// A stage's numbers go in; a window that is over is logged and starts again. Only a frame
/// starts one: the page's report alone does not.
fn with(starts: bool, f: impl FnOnce(&mut Window)) {
    let mut w = WINDOW_NOW.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    let start = match w.start {
        None if !starts => return,
        None => *w.start.insert(now),
        Some(at) => at,
    };
    f(&mut w);
    if now.duration_since(start) >= WINDOW {
        let w = std::mem::replace(&mut *w, Window::new());
        log(w, now.duration_since(start));
    }
}

/// A camera frame came whole to its tile.
pub(super) fn came() {
    with(true, |w| w.came += 1);
}

/// A tile's decoder took a frame in `d`.
pub(super) fn decoded(d: Duration) {
    with(true, |w| {
        w.decoded += 1;
        w.decode.add(d);
    });
}

/// A tile handed the page a picture of `bytes` (its `data:` URL), made in `d`.
pub(super) fn emitted(d: Duration, bytes: usize) {
    with(true, |w| {
        w.emitted += 1;
        w.picture_bytes += bytes as u64;
        w.jpeg.add(d);
    });
}

/// A tile's picture was not handed to the page: a watched share drawn behind came first.
pub(super) fn gave_way() {
    with(true, |w| w.gave_way += 1);
}

/// A tile handed a whole frame of `bytes` to the WebView, which decodes it (`view_queue.rs`).
pub(super) fn to_webview(bytes: usize) {
    with(true, |w| {
        w.emitted += 1;
        w.picture_bytes += bytes as u64;
    });
}

/// How many tiles are open now.
pub(super) fn tiles(n: usize) {
    with(false, |w| w.tiles = w.tiles.max(n));
}

/// The page's side: over `span_ms`, the pictures that reached it and those it drew.
pub(crate) fn page(span_ms: u32, came: u32, drew: u32) {
    with(false, |w| {
        w.page_span += Duration::from_millis(span_ms as u64);
        w.page_came += came;
        w.page_drew += drew;
    });
}

fn log(mut w: Window, span: Duration) {
    let secs = span.as_secs_f64().max(0.001);
    let fps = |n: u32| n as f64 / secs;
    let page_secs = w.page_span.as_secs_f64().max(0.001);
    let ms = |t: &mut Tally| {
        t.summary()
            .map(|[p50, p95, max]| format!("{p50:.1}/{p95:.1}/{max:.1}"))
            .unwrap_or_else(|| "-".into())
    };
    let (decode, jpeg) = (ms(&mut w.decode), ms(&mut w.jpeg));
    let kb = if w.emitted > 0 {
        w.picture_bytes as f64 / w.emitted as f64 / 1024.0
    } else {
        0.0
    };
    info!(
        "camera view: {secs:.1} s, {} tiles, came {:.1} fps, decoded {:.1}, to the page {:.1} \
         ({kb:.0} KB each); page got {:.1} drew {:.1} fps; decode ms p50/p95/max {decode}, jpeg {jpeg}; \
         gave way to the share {:.1} fps",
        w.tiles,
        fps(w.came),
        fps(w.decoded),
        fps(w.emitted),
        w.page_came as f64 / page_secs,
        w.page_drew as f64 / page_secs,
        fps(w.gave_way),
    );
}
