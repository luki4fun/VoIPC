//! A watched stream's frames for a WebView that decodes them itself (the share's, 1.13; each
//! camera tile's, 1.17): put together, decrypted and size-checked here, pulled by the WebView
//! over a URI scheme of the app's own, decoded there with WebCodecs. Tauri's IPC carries no
//! binary on Android (events are JSON in an eval, a raw response a number array), so a scheme
//! is the one way in for bytes.
//!
//! Which hosts take this path is one rule (`host_decodes`, measured per host). There the
//! WebView says once which codecs it decodes (`set_view_decoder`). Each watch of one of
//! them takes this path from its first frame, under a generation its pulls name; any other
//! watch, or one the WebView gave up on (`view_fallback`), goes to the native decoder.
//! One share is watched at a time, so one queue serves it (`/next`), pulled by the one window
//! that draws it (the share's pop-out takes it over under a new generation, `handover`); each
//! camera tile in such a codec has a queue of its own (`CameraFeed`), gone with its tile, and one
//! pull takes every tile's frames at once (`/cameras`, `Cameras::pull`): a request per tile and
//! frame went through the WebView's browser process beside the share's.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::http::{header, Request, Response, StatusCode};
use tokio::sync::Notify;
use voipc_protocol::types::VideoCodec;

/// The scheme: `voipcframe://localhost/next` on Linux and macOS, `http://voipcframe.localhost/next`
/// on Android and Windows (`convertFileSrc` picks); the camera tiles' `/cameras`.
pub const SCHEME: &str = "voipcframe";
/// Frames held for a WebView that has not pulled: past it the oldest goes.
const MOST_QUEUED: usize = 8;
/// How long a pull with nothing to take waits for a frame before 204.
const PULL_WAIT: Duration = Duration::from_millis(250);
/// The most camera tiles one pull names: far past the nine cameras a view watches.
const MOST_ASKED: usize = 32;
/// Once a camera pull has a tile's frames (or a tile's end) to answer, how long it waits for the
/// other tiles it names, so that their frames ride the same answer: four cameras at 30 fps,
/// unsynchronised, queue a frame about every 8 ms, so an answer at once carries about one frame
/// and the requests barely drop below one per frame. A frame waits at most this much longer, which
/// the tile's playout clock takes up; a pull whose every live tile has frames answers at once.
/// Not measured yet: compare 0, 4, 8 and 16 ms with four WebView tiles beside a watched share.
const GATHER: Duration = Duration::from_millis(8);

/// A keyframe.
pub const KEY: u8 = 1;
/// A frame went missing just before this one: the decoder's chain is broken.
pub const GAP: u8 = 2;
/// Decode it, draw nothing of it: a camera tile giving way to a watched share drawn behind
/// (`share_first.rs`); the frames after it need it decoded.
pub const HIDE: u8 = 4;
/// `[u32 len][u8 flags][u32 seq][u64 assembled_ms][u32 captured_ms]`, little-endian, then `len`
/// bytes. `captured_ms` is the sharer's timestamp (ms since its share started; a hint, not
/// authenticated), which the WebView's playout clock draws frames by (playout-rules.ts).
pub const HEADER: usize = 21;
/// A camera pull's answer is a section per tile it named that has frames or is over, in the order
/// it named them: `[u64 gen][u8 state][u32 len]`, little-endian, then `len` bytes, the tile's
/// records as `HEADER` says (none for a tile that is over). frame-records.ts `tileSections`.
pub(crate) const SECTION: usize = 13;
/// A section's state: the tile's frames follow.
pub(crate) const TILE_FRAMES: u8 = 0;
/// A section's state: the tile is over (closed, or back to the native decoder), or was never
/// given: the WebView ends it.
pub(crate) const TILE_GONE: u8 = 1;

struct Frame {
    flags: u8,
    seq: u32,
    assembled_ms: u64,
    captured_ms: u32,
    data: Vec<u8>,
}

/// What `push` did with a frame.
#[derive(Debug, PartialEq)]
pub enum Pushed {
    Queued,
    /// A frame that names a picture past the caps (`voipc_share::picture_size`): dropped.
    TooLarge,
    /// Not watched through the WebView: the frame back, for the native decoder.
    Native(Vec<u8>),
}

/// A watched share as a window that pulls and draws it needs it: whose, in which codec, and
/// whether its sharer stamps sound and picture on one clock (the picture held to its sound).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Watch {
    pub sharer: u32,
    pub codec: VideoCodec,
    pub same_clock: bool,
}

#[derive(Default)]
struct Queue {
    /// The watch the queue belongs to; 0 while frames go to the native decoder.
    gen: u64,
    last_gen: u64,
    codec: Option<VideoCodec>,
    /// The share's sharer and its one clock (`Watch`); 0 and false for a camera tile's queue.
    sharer: u32,
    same_clock: bool,
    frames: VecDeque<Frame>,
    /// The next frame queued follows one that went missing.
    gap: bool,
    seq: u32,
    /// The WebView's last pull asked for a keyframe.
    want_key: bool,
    /// Codecs the WebView decodes, a bit per `VideoCodec as u8`.
    codecs: u8,
}

impl Queue {
    fn watch(&mut self, w: Watch) -> Option<u64> {
        self.frames.clear();
        self.gap = false;
        self.want_key = false;
        if self.codecs & (1 << w.codec as u8) == 0 {
            self.gen = 0;
            return None;
        }
        self.last_gen += 1;
        self.gen = self.last_gen;
        self.codec = Some(w.codec);
        self.sharer = w.sharer;
        self.same_clock = w.same_clock;
        Some(self.gen)
    }

    /// The watch on, pulled from now on under a new generation, which ends the last one's pulls;
    /// None while frames go to the native decoder.
    fn handover(&mut self) -> Option<(u64, Watch)> {
        let codec = self.codec.filter(|_| self.gen != 0)?;
        // What was queued was the last window's: the next window's decoder starts on a keyframe
        self.frames.clear();
        self.gap = true;
        self.want_key = false;
        self.last_gen += 1;
        self.gen = self.last_gen;
        Some((
            self.gen,
            Watch {
                sharer: self.sharer,
                codec,
                same_clock: self.same_clock,
            },
        ))
    }

    fn native(&mut self) {
        self.gen = 0;
        self.frames.clear();
        self.want_key = false;
    }

    fn push(&mut self, f: Whole, assembled_ms: u64) -> Pushed {
        let Whole {
            data,
            key,
            gap,
            captured_ms,
            hide,
        } = f;
        let Some(codec) = self.codec.filter(|_| self.gen != 0) else {
            return Pushed::Native(data);
        };
        // A codec this build has no coder for (AV1) is not measured: its decoder refuses it
        // Any frame is, whatever its sender calls it: the decoder goes by what is in it
        let past_caps = |w, h| !l4f_video::frame_size::fits(w, h);
        if voipc_share::codec::codec_of(codec)
            .is_some_and(|c| voipc_share::picture_size::any(c, &data, past_caps))
        {
            self.gap = true;
            return Pushed::TooLarge;
        }
        if self.frames.len() >= MOST_QUEUED {
            self.frames.pop_front();
            if let Some(next) = self.frames.front_mut() {
                next.flags |= GAP;
            } else {
                self.gap = true;
            }
        }
        let flags = if key { KEY } else { 0 }
            | if gap || self.gap { GAP } else { 0 }
            | if hide { HIDE } else { 0 };
        self.gap = false;
        self.seq = self.seq.wrapping_add(1);
        self.frames.push_back(Frame {
            flags,
            seq: self.seq,
            assembled_ms,
            captured_ms,
            data,
        });
        Pushed::Queued
    }

    /// A frame for watch `gen` only: handed back (`Native`) once that watch is no longer the one
    /// on, so a feeder of its own (the performance check's replay) never reaches another watch.
    fn push_to(&mut self, gen: u64, f: Whole, assembled_ms: u64) -> Pushed {
        if gen == 0 || gen != self.gen {
            return Pushed::Native(f.data);
        }
        self.push(f, assembled_ms)
    }

    /// Watch `gen` ends, if it is still the one on: a later watch is left alone.
    fn end(&mut self, gen: u64) {
        if gen != 0 && gen == self.gen {
            self.native();
        }
    }

    /// Everything queued for watch `gen`, as one body; Err for a watch that is over.
    fn take(&mut self, gen: u64) -> Result<Option<Vec<u8>>, ()> {
        if gen == 0 || gen != self.gen {
            return Err(());
        }
        if self.frames.is_empty() {
            return Ok(None);
        }
        let mut body = Vec::with_capacity(self.queued_len());
        self.drain_into(&mut body);
        Ok(Some(body))
    }

    /// The bytes `drain_into` writes.
    fn queued_len(&self) -> usize {
        self.frames.iter().map(|f| HEADER + f.data.len()).sum()
    }

    /// Every frame queued, oldest first, onto `body` as records (`HEADER`).
    fn drain_into(&mut self, body: &mut Vec<u8>) {
        for f in self.frames.drain(..) {
            body.extend_from_slice(&(f.data.len() as u32).to_le_bytes());
            body.push(f.flags);
            body.extend_from_slice(&f.seq.to_le_bytes());
            body.extend_from_slice(&f.assembled_ms.to_le_bytes());
            body.extend_from_slice(&f.captured_ms.to_le_bytes());
            body.extend_from_slice(&f.data);
        }
    }
}

static QUEUE: LazyLock<Mutex<Queue>> = LazyLock::new(Default::default);
static ARRIVED: LazyLock<Notify> = LazyLock::new(Notify::new);

/// The camera tiles watched through the WebView.
static CAMERAS: LazyLock<Cameras> = LazyLock::new(Default::default);
/// The last generation a camera tile was given (never reused, so an old tile's pull is over).
static CAMERA_GEN: AtomicU64 = AtomicU64::new(0);

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wall-clock ms: when a frame was whole.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The host the app runs on, as far as its WebView goes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Host {
    Android,
    Windows,
    Linux,
    Other,
}

const HOST: Host = if cfg!(target_os = "android") {
    Host::Android
} else if cfg!(target_os = "windows") {
    Host::Windows
} else if cfg!(target_os = "linux") {
    Host::Linux
} else {
    Host::Other
};

/// Whether this host's WebView decodes the streams watched (WebCodecs), or the native decoder
/// and its JPEG pictures show them. The page asks first (`view_decoder_wanted`) and probes no
/// decoder where this says no. Measured per host (1.17 row 2.6, `share view:` drawn fps of a
/// 1080p60 share, 10 s windows):
/// - Android (emulator, WebView 109): 56.5-57.8 drawn where the JPEG path drew 15.5-29.7 (1.13).
/// - Windows (WebView2 158, the test VM: 2 CPUs, no GPU, H.264/VP8/VP9 in software): median 54.6
///   (53.7-55.9) where the JPEG path drew 48.3 (47.2-49.0), three runs a side alternated in one
///   session, for 89-95 % of one core instead of 111-116, a frame on screen 20-21 ms after it was
///   whole instead of ~31.
/// - Linux (WebKitGTK 2.54.3, GStreamer 1.28): not while WebKit's DMA-BUF renderer is off, as
///   `lib.rs` turns it off on every start unless told otherwise (the NVIDIA Wayland workaround):
///   creating a WebCodecs decoder then aborts WebKit's web process, and the page goes with it, so
///   the JPEG path draws there (56 of 59 arriving on the test rig). With the renderer on
///   (`WEBKIT_DISABLE_DMABUF_RENDERER=0`) a probe decodes every codec, but the test rig paints no
///   window that way: not measured against the JPEG path yet.
pub fn host_decodes() -> bool {
    decodes_on(
        HOST,
        dmabuf_renderer_off(std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").as_deref()),
    )
}

fn decodes_on(host: Host, dmabuf_renderer_off: bool) -> bool {
    match host {
        Host::Android | Host::Windows => true,
        Host::Linux => !dmabuf_renderer_off,
        Host::Other => false,
    }
}

/// WebKit's DMA-BUF renderer is off: `WEBKIT_DISABLE_DMABUF_RENDERER` set to anything but `0`.
fn dmabuf_renderer_off(var: Option<&std::ffi::OsStr>) -> bool {
    var.is_some_and(|v| v != "0")
}

/// The codecs the page says its WebView decodes, taken only where this host's WebView decodes
/// (`host_decodes`).
pub fn offer(names: &[String]) {
    set_codecs(if host_decodes() { names } else { &[] });
}

/// The codecs the WebView decodes, by `VideoCodec` name; unknown names are left out.
pub fn set_codecs(names: &[String]) {
    let mut bits = 0u8;
    for name in names {
        let c = match name.as_str() {
            "H264" => VideoCodec::H264,
            "H265" => VideoCodec::H265,
            "Vp8" => VideoCodec::Vp8,
            "Vp9" => VideoCodec::Vp9,
            _ => continue,
        };
        bits |= 1 << c as u8;
    }
    queue().codecs = bits;
}

/// A watch starts: the generation its pulls name when the WebView decodes its codec.
pub fn watch(w: Watch) -> Option<u64> {
    queue().watch(w)
}

/// Another window draws the share now (its pop-out): the generation its pulls name and the
/// watch, after which the last window's pulls are over (410). None while the native decoder
/// shows the share, whose pictures go to the window that draws it.
pub fn handover() -> Option<(u64, Watch)> {
    let taken = queue().handover();
    // A pull waiting under the old generation ends now
    ARRIVED.notify_one();
    taken
}

/// The watch ended, or the WebView gave up on it: frames go to the native decoder.
pub fn native() {
    queue().native();
}

/// Whether frames go to the WebView now.
pub fn active() -> bool {
    queue().gen != 0
}

/// Whether the WebView waits for a keyframe (the receiver asks the sharer for one).
pub fn wants_key() -> bool {
    let q = queue();
    q.gen != 0 && q.want_key
}

/// A whole frame for the WebView: its bytes, whether it is a keyframe, whether one went
/// missing before it, the sharer's timestamp, and whether the WebView decodes it without
/// drawing it (`HIDE`).
pub struct Whole {
    pub data: Vec<u8>,
    pub key: bool,
    pub gap: bool,
    pub captured_ms: u32,
    pub hide: bool,
}

/// A frame put together: queued for the WebView, or handed back for the native decoder.
pub fn push(frame: Whole) -> Pushed {
    let pushed = queue().push(frame, now_ms());
    if pushed == Pushed::Queued {
        ARRIVED.notify_one();
    }
    pushed
}

/// A frame for watch `gen` only (the performance check's own watch): `Native` once that watch is
/// over or another began, and it never reaches the other.
pub fn push_to(gen: u64, frame: Whole) -> Pushed {
    let pushed = queue().push_to(gen, frame, now_ms());
    if pushed == Pushed::Queued {
        ARRIVED.notify_one();
    }
    pushed
}

/// Watch `gen` ends, if it is still the one on (the performance check's, at its end): a watch
/// that began since is left alone.
pub fn end(gen: u64) {
    queue().end(gen);
    // A pull waiting under it ends now
    ARRIVED.notify_one();
}

/// One camera tile's queue, and when frames last came for it (`Cameras::pushes`).
struct CameraStream {
    queue: Mutex<Queue>,
    pushed: AtomicU64,
}

impl CameraStream {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The camera tiles watched through the WebView, by the generation the WebView names each by,
/// and what a pull of them waits on: frames for any tile, a tile gone. Each tile keeps a queue,
/// a gap and a keyframe ask of its own; the WebView pulls them all with one request (`pull`).
#[derive(Default)]
struct Cameras {
    streams: Mutex<HashMap<u64, Arc<CameraStream>>>,
    news: Notify,
    /// Frames queued for any tile, counted: a pull tells what came after it began.
    pushes: AtomicU64,
}

/// One tile a camera pull names: its generation, and whether its sink waits for a keyframe.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ask {
    gen: u64,
    key: bool,
}

/// A tile a camera pull names, as the pull found it when it began (None: not watched).
struct Named {
    gen: u64,
    stream: Option<Arc<CameraStream>>,
}

impl Named {
    /// The tile's queue; None once the tile is over.
    fn queue(&self) -> Option<MutexGuard<'_, Queue>> {
        let q = self.stream.as_ref()?.queue();
        (q.gen == self.gen).then_some(q)
    }
}

/// The tiles a camera pull names, `t=<gen>.<0|1>,<gen>.<0|1>,...` (1: the tile's sink waits for
/// a keyframe), at most `MOST_ASKED`; an entry that does not parse is left out.
fn asked(query: &str) -> Vec<Ask> {
    let Some(tiles) = query.split('&').find_map(|p| p.strip_prefix("t=")) else {
        return Vec::new();
    };
    tiles
        .split(',')
        .filter_map(|t| {
            let (gen, key) = t.split_once('.')?;
            Some(Ask {
                gen: gen.parse().ok()?,
                key: key == "1",
            })
        })
        .take(MOST_ASKED)
        .collect()
}

/// One tile's section onto `body` (`SECTION`): what `records` writes, its length put in after.
fn section(body: &mut Vec<u8>, gen: u64, state: u8, records: impl FnOnce(&mut Vec<u8>)) {
    body.extend_from_slice(&gen.to_le_bytes());
    body.push(state);
    let len_at = body.len();
    body.extend_from_slice(&0u32.to_le_bytes());
    records(body);
    let len = (body.len() - len_at - 4) as u32;
    body[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
}

impl Cameras {
    fn streams(&self) -> MutexGuard<'_, HashMap<u64, Arc<CameraStream>>> {
        self.streams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A tile in `codec` through the WebView, when it decodes that codec (`codecs`); None for
    /// the native decoder.
    fn feed(&'static self, codecs: u8, codec: VideoCodec) -> Option<CameraFeed> {
        if codecs & (1 << codec as u8) == 0 {
            return None;
        }
        let gen = CAMERA_GEN.fetch_add(1, Ordering::Relaxed) + 1;
        let stream = Arc::new(CameraStream {
            queue: Mutex::new(Queue {
                gen,
                last_gen: gen,
                codec: Some(codec),
                codecs,
                ..Default::default()
            }),
            pushed: AtomicU64::new(0),
        });
        self.streams().insert(gen, stream.clone());
        Some(CameraFeed {
            gen,
            stream,
            cameras: self,
        })
    }

    /// Frames were queued for `stream`: a pull waiting wakes.
    fn came(&self, stream: &CameraStream) {
        let n = self.pushes.fetch_add(1, Ordering::SeqCst) + 1;
        stream.pushed.fetch_max(n, Ordering::SeqCst);
        self.news.notify_waiters();
    }

    /// `GET /cameras?t=<gen>.<0|1>,...`, every camera tile the WebView decodes in one request:
    /// each tile's want of a keyframe taken, then a section per named tile that has frames or is
    /// over (`SECTION`), at once, or as soon as one has within `PULL_WAIT`, gathering the other
    /// tiles' frames for up to `GATHER`; else 204. 204 at once too when frames came for a tile it
    /// does not name: the page names a new tile only after its `camera-pull` and its codec probe,
    /// so its next pull takes it (a tile the page never pulls costs an empty answer per frame at
    /// most). 410 for a pull that names no tile.
    async fn pull(&self, asked: &[Ask]) -> Response<Vec<u8>> {
        if asked.is_empty() {
            return reply(StatusCode::GONE, Vec::new());
        }
        let named: Vec<Named> = {
            let streams = self.streams();
            asked
                .iter()
                .map(|a| Named {
                    gen: a.gen,
                    stream: streams.get(&a.gen).cloned(),
                })
                .collect()
        };
        for (a, n) in asked.iter().zip(&named) {
            if let Some(mut q) = n.queue() {
                q.want_key = a.key;
            }
        }
        let since = self.pushes.load(Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + PULL_WAIT;
        let mut answer_at = None;
        loop {
            // Made before looking: news from here on wakes it
            let woken = self.news.notified();
            let now = tokio::time::Instant::now();
            let (mut ready, mut waiting) = (0, 0);
            for n in &named {
                match n.queue().map(|q| q.frames.is_empty()) {
                    Some(true) => waiting += 1,
                    _ => ready += 1,
                }
            }
            let until = if ready > 0 {
                let at = *answer_at.get_or_insert(now + GATHER);
                if waiting == 0 || at <= now {
                    return Self::answer(&named);
                }
                at
            } else {
                if now >= deadline || self.came_unnamed(&named, since) {
                    return reply(StatusCode::NO_CONTENT, Vec::new());
                }
                deadline
            };
            let _ = tokio::time::timeout(until.saturating_duration_since(now), woken).await;
        }
    }

    /// Frames came, after `since`, for a tile the pull does not name.
    fn came_unnamed(&self, named: &[Named], since: u64) -> bool {
        self.streams().iter().any(|(gen, s)| {
            s.pushed.load(Ordering::SeqCst) > since && !named.iter().any(|n| n.gen == *gen)
        })
    }

    /// A section per named tile with frames or over; 204 when none has (another pull took them).
    fn answer(named: &[Named]) -> Response<Vec<u8>> {
        let mut body = Vec::new();
        for n in named {
            match n.queue() {
                None => section(&mut body, n.gen, TILE_GONE, |_| {}),
                Some(mut q) if !q.frames.is_empty() => {
                    body.reserve(SECTION + q.queued_len());
                    section(&mut body, n.gen, TILE_FRAMES, |b| q.drain_into(b));
                }
                Some(_) => {}
            }
        }
        if body.is_empty() {
            return reply(StatusCode::NO_CONTENT, body);
        }
        reply(StatusCode::OK, body)
    }
}

/// One camera tile's frames for the WebView (1.17): pulled under its generation until it is
/// dropped, after which a pull names it over (`TILE_GONE`).
pub struct CameraFeed {
    gen: u64,
    stream: Arc<CameraStream>,
    cameras: &'static Cameras,
}

/// A camera tile in `codec` through the WebView, when the WebView decodes that codec; None
/// for the native decoder.
pub fn camera(codec: VideoCodec) -> Option<CameraFeed> {
    let codecs = queue().codecs;
    CAMERAS.feed(codecs, codec)
}

impl CameraFeed {
    /// The generation the WebView's pulls name this tile by.
    pub fn gen(&self) -> u64 {
        self.gen
    }

    /// A frame put together: queued for the WebView (`Native` never: the feed is the tile's).
    pub fn push(&self, frame: Whole) -> Pushed {
        let pushed = self.stream.queue().push(frame, now_ms());
        if pushed == Pushed::Queued {
            self.cameras.came(&self.stream);
        }
        pushed
    }

    /// Whether the WebView's sink waits for a keyframe (its last pull said so).
    pub fn wants_key(&self) -> bool {
        self.stream.queue().want_key
    }
}

impl Drop for CameraFeed {
    /// The tile closed, or went back to the native decoder: a pull naming it says it is over.
    fn drop(&mut self) {
        self.cameras.streams().remove(&self.gen);
        self.stream.queue().native();
        self.cameras.news.notify_waiters();
    }
}

fn reply(status: StatusCode, body: Vec<u8>) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CACHE_CONTROL, "no-store")
        // The page is http://tauri.localhost or tauri://localhost: another origin
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(body)
        .unwrap_or_default()
}

/// `GET /next?gen=<watch>&key=0|1` (the share, `next`) or `GET /cameras?t=<gen>.<0|1>,...`
/// (every camera tile the WebView decodes, `Cameras::pull`).
pub async fn serve(request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let query = request.uri().query().unwrap_or("");
    match request.uri().path() {
        "/next" => next(query).await,
        "/cameras" => CAMERAS.pull(&asked(query)).await,
        _ => reply(StatusCode::NOT_FOUND, Vec::new()),
    }
}

/// The share's pull: every frame queued for the watch in one body, or, after a short wait for
/// one, 204. 410 for a watch that is over: the WebView stops pulling.
async fn next(query: &str) -> Response<Vec<u8>> {
    let (mut gen, mut key) = (0u64, false);
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("gen", v)) => gen = v.parse().unwrap_or(0),
            Some(("key", v)) => key = v == "1",
            _ => {}
        }
    }
    {
        let mut q = queue();
        if q.gen == gen && gen != 0 {
            q.want_key = key;
        }
    }
    pull(|| queue().take(gen), &ARRIVED).await
}

/// What `take` finds, or what it finds once `arrived` wakes it within the pull's wait.
async fn pull(
    mut take: impl FnMut() -> Result<Option<Vec<u8>>, ()>,
    arrived: &Notify,
) -> Response<Vec<u8>> {
    let deadline = Instant::now() + PULL_WAIT;
    loop {
        match take() {
            Err(()) => return reply(StatusCode::GONE, Vec::new()),
            Ok(Some(body)) => return reply(StatusCode::OK, body),
            Ok(None) => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return reply(StatusCode::NO_CONTENT, Vec::new());
        }
        let _ = tokio::time::timeout(left, arrived.notified()).await;
    }
}

/// A camera pull's answer as (gen, state, the tile's records) per section (`SECTION`).
#[cfg(test)]
pub(crate) type Sections = Vec<(u64, u8, Vec<u8>)>;

/// The sections of a camera pull's answer.
#[cfg(test)]
pub(crate) fn sections(body: &[u8]) -> Sections {
    let mut out = Vec::new();
    let mut p = 0;
    while p + SECTION <= body.len() {
        let gen = u64::from_le_bytes(body[p..p + 8].try_into().unwrap());
        let len = u32::from_le_bytes(body[p + 9..p + 13].try_into().unwrap()) as usize;
        out.push((
            gen,
            body[p + 8],
            body[p + SECTION..p + SECTION + len].to_vec(),
        ));
        p += SECTION + len;
    }
    assert_eq!(p, body.len(), "the sections fill the body");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A share of user 7 in `codec`, sound and picture on one clock.
    fn share(codec: VideoCodec) -> Watch {
        Watch {
            sharer: 7,
            codec,
            same_clock: true,
        }
    }

    fn watching(codecs: &[VideoCodec]) -> (Queue, u64) {
        let mut q = Queue::default();
        for c in codecs {
            q.codecs |= 1 << *c as u8;
        }
        let gen = q.watch(share(codecs[0])).unwrap();
        (q, gen)
    }

    /// (flags, seq, assembled_ms, data) of one frame.
    type Record = (u8, u32, u64, Vec<u8>);

    /// The body as records.
    fn frames(body: &[u8]) -> Vec<Record> {
        stamped(body).into_iter().map(|(f, _)| f).collect()
    }

    /// The same, each with its captured_ms.
    fn stamped(body: &[u8]) -> Vec<(Record, u32)> {
        let mut out = Vec::new();
        let mut p = 0;
        while p < body.len() {
            let len = u32::from_le_bytes(body[p..p + 4].try_into().unwrap()) as usize;
            let seq = u32::from_le_bytes(body[p + 5..p + 9].try_into().unwrap());
            let at = u64::from_le_bytes(body[p + 9..p + 17].try_into().unwrap());
            let captured = u32::from_le_bytes(body[p + 17..p + 21].try_into().unwrap());
            out.push((
                (
                    body[p + 4],
                    seq,
                    at,
                    body[p + HEADER..p + HEADER + len].to_vec(),
                ),
                captured,
            ));
            p += HEADER + len;
        }
        out
    }

    /// A frame of `data`, stamped 0.
    fn whole(data: Vec<u8>, key: bool, gap: bool) -> Whole {
        Whole {
            data,
            key,
            gap,
            captured_ms: 0,
            hide: false,
        }
    }

    #[test]
    fn a_codec_the_webview_does_not_decode_stays_native() {
        let mut q = Queue {
            codecs: 1 << VideoCodec::Vp9 as u8,
            ..Default::default()
        };
        assert_eq!(q.watch(share(VideoCodec::H264)), None);
        assert_eq!(
            q.push(whole(vec![1], false, false), 0),
            Pushed::Native(vec![1])
        );
        assert!(q.take(0).is_err());
        assert!(q.watch(share(VideoCodec::Vp9)).is_some());
    }

    #[test]
    fn a_pull_takes_everything_queued_in_order() {
        let (mut q, gen) = watching(&[VideoCodec::Vp8]);
        assert_eq!(q.take(gen), Ok(None));
        let mut first = whole(vec![1, 2], false, false);
        first.captured_ms = 1033;
        assert_eq!(q.push(first, 7), Pushed::Queued);
        assert_eq!(q.push(whole(vec![3], false, true), 8), Pushed::Queued);
        let got = stamped(&q.take(gen).unwrap().unwrap());
        assert_eq!(
            got,
            vec![((0, 1, 7, vec![1, 2]), 1033), ((GAP, 2, 8, vec![3]), 0)]
        );
        assert_eq!(q.take(gen), Ok(None), "taken once");
    }

    #[test]
    fn an_overflow_drops_the_oldest_and_marks_the_gap() {
        let (mut q, gen) = watching(&[VideoCodec::Vp8]);
        for i in 0..MOST_QUEUED as u8 + 2 {
            q.push(whole(vec![i], false, false), 0);
        }
        let got = frames(&q.take(gen).unwrap().unwrap());
        assert_eq!(got.len(), MOST_QUEUED);
        assert_eq!(got[0].3, vec![2], "the two oldest went");
        assert_eq!(got[0].0, GAP, "and the first left says so");
        assert!(got[1..].iter().all(|f| f.0 == 0));
    }

    #[test]
    fn a_keyframe_past_the_caps_never_reaches_the_webview() {
        let (mut q, gen) = watching(&[VideoCodec::Vp8]);
        // A VP8 keyframe claiming 4096x2304
        let huge = vec![
            0x50, 0x2f, 0x02, 0x9d, 0x01, 0x2a, 0x00, 0x10, 0x00, 0x09, 0, 0,
        ];
        assert_eq!(
            q.push(whole(huge.clone(), true, false), 0),
            Pushed::TooLarge
        );
        // Nor one its sender calls a delta
        assert_eq!(q.push(whole(huge, false, false), 0), Pushed::TooLarge);
        let ok = vec![
            0x50, 0x2f, 0x02, 0x9d, 0x01, 0x2a, 0x56, 0x05, 0x00, 0x03, 0, 0,
        ];
        assert_eq!(q.push(whole(ok.clone(), true, false), 0), Pushed::Queued);
        assert_eq!(
            frames(&q.take(gen).unwrap().unwrap()),
            vec![(KEY | GAP, 1, 0, ok)]
        );
    }

    /// `GET path` on the scheme: its status and body.
    async fn get(path: String) -> (StatusCode, Vec<u8>) {
        let request = Request::builder()
            .uri(format!("http://voipcframe.localhost{path}"))
            .body(Vec::new())
            .unwrap();
        let r = serve(request).await;
        (r.status(), r.body().clone())
    }

    const H264: u8 = 1 << VideoCodec::H264 as u8;

    /// Camera tiles of the test's own: no other test's frames or tiles wake its pulls.
    fn tiles() -> &'static Cameras {
        Box::leak(Box::default())
    }

    /// A tile of `set` in H.264.
    fn tile(set: &'static Cameras) -> CameraFeed {
        set.feed(H264, VideoCodec::H264).unwrap()
    }

    /// `set`'s pull of the tiles `asked` names (gen, its sink waits for a key): its status and
    /// its sections.
    async fn pull_of(set: &'static Cameras, asked: Vec<(u64, bool)>) -> (StatusCode, Sections) {
        let asked: Vec<Ask> = asked
            .into_iter()
            .map(|(gen, key)| Ask { gen, key })
            .collect();
        let r = set.pull(&asked).await;
        (r.status(), sections(r.body()))
    }

    /// Each section's tile, state and its frames' bytes.
    fn tile_frames(got: &[(u64, u8, Vec<u8>)]) -> Vec<(u64, u8, Vec<Vec<u8>>)> {
        got.iter()
            .map(|(gen, state, records)| {
                let data = frames(records).into_iter().map(|f| f.3).collect();
                (*gen, *state, data)
            })
            .collect()
    }

    #[test]
    fn a_camera_tile_goes_to_the_webview_only_in_a_codec_it_decodes() {
        let set = tiles();
        assert!(set
            .feed(1 << VideoCodec::Vp9 as u8, VideoCodec::H264)
            .is_none());
        let a = tile(set);
        let b = tile(set);
        assert_ne!(a.gen(), b.gen(), "each tile a queue of its own");
        assert!(a.gen() > 0 && b.gen() > 0);
    }

    #[test]
    fn a_camera_pull_names_each_tile_and_whether_its_sink_waits_for_a_key() {
        assert_eq!(
            asked("t=12.1,13.0,x.1,14,15.2&v=1"),
            [
                Ask { gen: 12, key: true },
                Ask {
                    gen: 13,
                    key: false
                },
                Ask {
                    gen: 15,
                    key: false
                }
            ],
            "what does not parse is left out"
        );
        assert!(asked("gen=12&key=1").is_empty());
        let many: Vec<String> = (1..=40).map(|g| format!("{g}.0")).collect();
        assert_eq!(asked(&format!("t={}", many.join(","))).len(), MOST_ASKED);
    }

    #[tokio::test(start_paused = true)]
    async fn one_pull_answers_each_tile_it_names_in_a_section_of_its_own() {
        let set = tiles();
        let (a, b, c) = (tile(set), tile(set), tile(set));
        let mut first = whole(vec![1, 1], true, false);
        first.captured_ms = 33;
        assert_eq!(a.push(first), Pushed::Queued);
        assert_eq!(b.push(whole(vec![2], false, true)), Pushed::Queued);
        assert_eq!(c.push(whole(vec![3], false, false)), Pushed::Queued);
        // a's sink waits for a key and b's does not: the pull says so for each alone
        let (status, got) = pull_of(set, vec![(a.gen(), true), (b.gen(), false)]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            tile_frames(&got),
            [
                (a.gen(), TILE_FRAMES, vec![vec![1, 1]]),
                (b.gen(), TILE_FRAMES, vec![vec![2]])
            ],
            "c's frame is in no section: the pull does not name c"
        );
        let a_got = stamped(&got[0].2);
        assert_eq!(
            ((a_got[0].0).0, (a_got[0].0).1, a_got[0].1),
            (KEY, 1, 33),
            "a's record as the share's"
        );
        assert_eq!(frames(&got[1].2)[0].0, GAP);
        assert!(a.wants_key() && !b.wants_key());
        // c's frame waits for a pull that names c
        let (_, got) = pull_of(set, vec![(c.gen(), false)]).await;
        assert_eq!(tile_frames(&got), [(c.gen(), TILE_FRAMES, vec![vec![3]])]);
        // Nothing queued: the wait runs out, and the pull said what each sink waits for now
        let (status, got) = pull_of(set, vec![(a.gen(), false), (b.gen(), true)]).await;
        assert_eq!((status, got.len()), (StatusCode::NO_CONTENT, 0));
        assert!(!a.wants_key() && b.wants_key());
    }

    #[tokio::test(start_paused = true)]
    async fn a_tile_that_is_over_is_said_and_the_others_it_names_still_served() {
        let set = tiles();
        let (a, b) = (tile(set), tile(set));
        a.push(whole(vec![1], true, false));
        b.push(whole(vec![2], true, false));
        let gone = a.gen();
        drop(a);
        let (status, got) = pull_of(
            set,
            vec![(gone, false), (u64::MAX, false), (b.gen(), false)],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            tile_frames(&got),
            [
                (gone, TILE_GONE, vec![]),
                (u64::MAX, TILE_GONE, vec![]),
                (b.gen(), TILE_FRAMES, vec![vec![2]])
            ],
            "a closed and a never given tile are over, their frames gone with them; b's come"
        );
    }

    #[tokio::test]
    async fn the_scheme_serves_the_one_camera_pull_and_nothing_per_tile() {
        // The app's own tiles (no wait here: the frame is queued before the pull)
        let a = CAMERAS.feed(H264, VideoCodec::H264).unwrap();
        a.push(whole(vec![4], true, false));
        let (status, body) = get(format!("/cameras?t={}.1", a.gen())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            tile_frames(&sections(&body)),
            [(a.gen(), TILE_FRAMES, vec![vec![4]])]
        );
        assert!(a.wants_key());
        // A pull that names no tile, the per-tile path of before, and the share's path for a
        // camera's generation
        assert_eq!(get("/cameras".into()).await.0, StatusCode::GONE);
        assert_eq!(get("/cameras?t=x".into()).await.0, StatusCode::GONE);
        assert_eq!(
            get(format!("/camera?gen={}&key=0", a.gen())).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(format!("/next?gen={}&key=0", a.gen())).await.0,
            StatusCode::GONE
        );
    }

    /// `pull_of` on a task of its own: its answer, and how long it took on the test's clock.
    fn spawn_pull(
        set: &'static Cameras,
        asked: Vec<(u64, bool)>,
    ) -> tokio::task::JoinHandle<(StatusCode, Sections, Duration)> {
        let started = tokio::time::Instant::now();
        tokio::spawn(async move {
            let (status, got) = pull_of(set, asked).await;
            (status, got, started.elapsed())
        })
    }

    const MS_20: Duration = Duration::from_millis(20);

    #[tokio::test(start_paused = true)]
    async fn one_wait_is_woken_by_a_frame_of_any_tile_it_names() {
        let set = tiles();
        let (a, b) = (tile(set), tile(set));
        let waiting = spawn_pull(set, vec![(a.gen(), false), (b.gen(), false)]);
        tokio::time::sleep(MS_20).await;
        b.push(whole(vec![2], false, false));
        let (status, got, took) = waiting.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(tile_frames(&got), [(b.gen(), TILE_FRAMES, vec![vec![2]])]);
        assert!(
            took >= MS_20 && took < PULL_WAIT,
            "woken by b's frame, not timed out ({took:?})"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_other_named_tiles_frames_ride_the_same_answer() {
        let set = tiles();
        let (a, b, c) = (tile(set), tile(set), tile(set));
        let waiting = spawn_pull(
            set,
            vec![(a.gen(), false), (b.gen(), false), (c.gen(), false)],
        );
        tokio::time::sleep(MS_20).await;
        a.push(whole(vec![1], false, false));
        tokio::time::sleep(GATHER / 2).await;
        b.push(whole(vec![2], false, false));
        let (_, got, took) = waiting.await.unwrap();
        assert_eq!(
            tile_frames(&got),
            [
                (a.gen(), TILE_FRAMES, vec![vec![1]]),
                (b.gen(), TILE_FRAMES, vec![vec![2]])
            ],
            "b's frame came within the gather: one answer"
        );
        assert!(
            took >= MS_20 + GATHER && took < PULL_WAIT,
            "c's was gathered for until the gather ran out ({took:?})"
        );
        // A pull whose every tile has frames has nothing to gather for
        let waiting = spawn_pull(set, vec![(c.gen(), false)]);
        tokio::time::sleep(MS_20).await;
        c.push(whole(vec![3], false, false));
        let (_, got, took) = waiting.await.unwrap();
        assert_eq!(got.len(), 1);
        assert!(
            took >= MS_20 && took < MS_20 + GATHER,
            "answered at once ({took:?})"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_tile_closing_ends_the_wait_with_its_end() {
        let set = tiles();
        let a = tile(set);
        let gone = a.gen();
        let waiting = spawn_pull(set, vec![(gone, false)]);
        tokio::time::sleep(MS_20).await;
        drop(a);
        let (status, got, took) = waiting.await.unwrap();
        assert_eq!(
            (status, got),
            (StatusCode::OK, vec![(gone, TILE_GONE, vec![])])
        );
        assert!(
            took >= MS_20 && took < PULL_WAIT,
            "woken by the close, not timed out ({took:?})"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_tiles_frame_ends_a_wait_that_does_not_name_it_yet() {
        let set = tiles();
        let (a, old) = (tile(set), tile(set));
        // Frames that came before the pull began, for a tile it does not name: not news to it
        old.push(whole(vec![9], false, false));
        let waiting = spawn_pull(set, vec![(a.gen(), false)]);
        tokio::time::sleep(MS_20).await;
        // A tile made while the pull waits, which the page names only after its event and probe
        let new = tile(set);
        tokio::time::sleep(MS_20).await;
        new.push(whole(vec![5], true, false));
        let (status, got, took) = waiting.await.unwrap();
        assert_eq!(
            (status, got.len()),
            (StatusCode::NO_CONTENT, 0),
            "nothing of a's"
        );
        assert!(
            took >= MS_20 * 2 && took < PULL_WAIT,
            "ended by the new tile's frame, not by old's or by the new tile alone ({took:?})"
        );
        // The page's next pull names it, and takes its frame
        let (_, got) = pull_of(set, vec![(a.gen(), false), (new.gen(), true)]).await;
        assert_eq!(tile_frames(&got), [(new.gen(), TILE_FRAMES, vec![vec![5]])]);
    }

    #[test]
    fn a_pull_of_an_earlier_watch_is_over() {
        let (mut q, gen) = watching(&[VideoCodec::Vp8]);
        q.push(whole(vec![1], false, false), 0);
        let next = q.watch(share(VideoCodec::Vp8)).unwrap();
        assert_ne!(next, gen);
        assert!(q.take(gen).is_err(), "the old watch");
        assert_eq!(q.take(next), Ok(None), "its frames went with it");
        q.native();
        assert!(q.take(next).is_err());
        assert_eq!(
            q.push(whole(vec![1], false, false), 0),
            Pushed::Native(vec![1])
        );
    }

    #[test]
    fn the_pop_out_takes_the_share_over_and_the_main_window_pull_is_over() {
        let (mut q, main) = watching(&[VideoCodec::Vp8]);
        q.push(whole(vec![1], true, false), 0);
        q.push(whole(vec![2], false, false), 0);
        let (popout, watch) = q.handover().unwrap();
        assert_ne!(popout, main);
        assert_eq!(
            watch,
            share(VideoCodec::Vp8),
            "whose, which codec, one clock"
        );
        assert!(q.take(main).is_err(), "the main window's pull ends (410)");
        assert_eq!(
            q.take(popout),
            Ok(None),
            "the main window's frames are not the pop-out's"
        );
        // The pop-out's decoder starts over: the next frame says its chain broke before it
        q.push(whole(vec![3], false, false), 0);
        let got = frames(&q.take(popout).unwrap().unwrap());
        assert_eq!((got[0].0, &got[0].3), (GAP, &vec![3]));
        // Shown by the native decoder: nothing to take over, its pictures go to the pop-out
        q.native();
        assert_eq!(q.handover(), None);
    }

    #[test]
    fn a_push_for_one_watch_never_reaches_another() {
        let (mut q, gen) = watching(&[VideoCodec::Vp8]);
        assert_eq!(
            q.push_to(gen, whole(vec![1], true, false), 0),
            Pushed::Queued
        );
        // Another watch began: the old one's frames come back, and the new one has none of them
        let next = q.watch(share(VideoCodec::Vp8)).unwrap();
        assert_eq!(
            q.push_to(gen, whole(vec![2], false, false), 0),
            Pushed::Native(vec![2])
        );
        assert_eq!(q.take(next), Ok(None));
        assert_eq!(
            q.push_to(0, whole(vec![3], false, false), 0),
            Pushed::Native(vec![3]),
            "never the native decoder's frames either"
        );
        // The old watch's end leaves the new one on; its own end ends it
        q.end(gen);
        assert_eq!(q.take(next), Ok(None), "still on");
        q.end(next);
        assert!(q.take(next).is_err(), "over");
        assert_eq!(
            q.push_to(next, whole(vec![4], false, false), 0),
            Pushed::Native(vec![4])
        );
    }

    #[test]
    fn a_host_decodes_in_its_webview_only_where_measured_and_safe() {
        assert!(decodes_on(Host::Android, false));
        assert!(decodes_on(Host::Windows, false));
        assert!(!decodes_on(Host::Other, false));
        // WebKitGTK with its DMA-BUF renderer off aborts on a WebCodecs decoder: no probe there
        assert!(!decodes_on(Host::Linux, true));
        assert!(dmabuf_renderer_off(Some("1".as_ref())));
        assert!(!dmabuf_renderer_off(Some("0".as_ref())));
        assert!(!dmabuf_renderer_off(None));
    }
}
