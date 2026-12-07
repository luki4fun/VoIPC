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
//! camera tile in such a codec has a stream of its own (`CameraFeed`, `/camera`), gone with its
//! tile.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::http::{header, Request, Response, StatusCode};
use tokio::sync::Notify;
use voipc_protocol::types::VideoCodec;

/// The scheme: `voipcframe://localhost/next` on Linux and macOS, `http://voipcframe.localhost/next`
/// on Android and Windows (`convertFileSrc` picks); a camera tile's `/camera`.
pub const SCHEME: &str = "voipcframe";
/// Frames held for a WebView that has not pulled: past it the oldest goes.
const MOST_QUEUED: usize = 8;
/// How long a pull with nothing to take waits for a frame before 204.
const PULL_WAIT: Duration = Duration::from_millis(250);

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
    /// A keyframe whose picture is past the caps (`frame_size`): dropped.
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
        if key
            && voipc_share::codec::codec_of(codec)
                .is_some_and(|c| !l4f_video::frame_size::keyframe_fits(c, &data))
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

    /// Everything queued for watch `gen`, as one body; Err for a watch that is over.
    fn take(&mut self, gen: u64) -> Result<Option<Vec<u8>>, ()> {
        if gen == 0 || gen != self.gen {
            return Err(());
        }
        if self.frames.is_empty() {
            return Ok(None);
        }
        let len = self.frames.iter().map(|f| HEADER + f.data.len()).sum();
        let mut body = Vec::with_capacity(len);
        for f in self.frames.drain(..) {
            body.extend_from_slice(&(f.data.len() as u32).to_le_bytes());
            body.push(f.flags);
            body.extend_from_slice(&f.seq.to_le_bytes());
            body.extend_from_slice(&f.assembled_ms.to_le_bytes());
            body.extend_from_slice(&f.captured_ms.to_le_bytes());
            body.extend_from_slice(&f.data);
        }
        Ok(Some(body))
    }
}

static QUEUE: LazyLock<Mutex<Queue>> = LazyLock::new(Default::default);
static ARRIVED: LazyLock<Notify> = LazyLock::new(Notify::new);

/// The camera tiles watched through the WebView, by the generation their pulls name.
static CAMERAS: LazyLock<Mutex<HashMap<u64, Arc<CameraStream>>>> = LazyLock::new(Default::default);
/// The last generation a camera tile was given (never reused, so an old tile's pull is over).
static CAMERA_GEN: AtomicU64 = AtomicU64::new(0);

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn cameras() -> MutexGuard<'static, HashMap<u64, Arc<CameraStream>>> {
    CAMERAS.lock().unwrap_or_else(PoisonError::into_inner)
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

/// One camera tile's queue and the pull waiting on it (one pull in flight per tile).
struct CameraStream {
    queue: Mutex<Queue>,
    arrived: Notify,
}

impl CameraStream {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One camera tile's frames for the WebView (1.17): pulled under its generation until it is
/// dropped, after which a pull of it is over (410).
pub struct CameraFeed {
    gen: u64,
    stream: Arc<CameraStream>,
}

/// A camera tile in `codec` through the WebView, when the WebView decodes that codec; None
/// for the native decoder.
pub fn camera(codec: VideoCodec) -> Option<CameraFeed> {
    let codecs = queue().codecs;
    camera_of(codecs, codec)
}

fn camera_of(codecs: u8, codec: VideoCodec) -> Option<CameraFeed> {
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
        arrived: Notify::new(),
    });
    cameras().insert(gen, stream.clone());
    Some(CameraFeed { gen, stream })
}

impl CameraFeed {
    /// The generation the WebView's pulls of this tile name.
    pub fn gen(&self) -> u64 {
        self.gen
    }

    /// A frame put together: queued for the WebView (`Native` never: the feed is the tile's).
    pub fn push(&self, frame: Whole) -> Pushed {
        let pushed = self.stream.queue().push(frame, now_ms());
        if pushed == Pushed::Queued {
            self.stream.arrived.notify_one();
        }
        pushed
    }

    /// Whether the WebView's sink waits for a keyframe (its last pull said so).
    pub fn wants_key(&self) -> bool {
        self.stream.queue().want_key
    }
}

impl Drop for CameraFeed {
    /// The tile closed, or went back to the native decoder: its pull is over.
    fn drop(&mut self) {
        cameras().remove(&self.gen);
        self.stream.queue().native();
        self.stream.arrived.notify_one();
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

/// `GET /next?gen=<watch>&key=0|1` (the share) or `GET /camera?gen=<tile>&key=0|1` (a camera
/// tile): every frame queued for it in one body, or, after a short wait for one, 204. 410 for
/// a watch or a tile that is over: the WebView stops pulling.
pub async fn serve(request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let (mut gen, mut key) = (0u64, false);
    for pair in request.uri().query().unwrap_or("").split('&') {
        match pair.split_once('=') {
            Some(("gen", v)) => gen = v.parse().unwrap_or(0),
            Some(("key", v)) => key = v == "1",
            _ => {}
        }
    }
    match request.uri().path() {
        "/next" => {
            {
                let mut q = queue();
                if q.gen == gen && gen != 0 {
                    q.want_key = key;
                }
            }
            pull(|| queue().take(gen), &ARRIVED).await
        }
        "/camera" => {
            let Some(stream) = cameras().get(&gen).cloned() else {
                return reply(StatusCode::GONE, Vec::new());
            };
            {
                let mut q = stream.queue();
                if q.gen == gen {
                    q.want_key = key;
                }
            }
            pull(|| stream.queue().take(gen), &stream.arrived).await
        }
        _ => reply(StatusCode::NOT_FOUND, Vec::new()),
    }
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
        assert_eq!(q.push(whole(huge, true, false), 0), Pushed::TooLarge);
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

    #[test]
    fn a_camera_tile_goes_to_the_webview_only_in_a_codec_it_decodes() {
        assert!(camera_of(1 << VideoCodec::Vp9 as u8, VideoCodec::H264).is_none());
        let a = camera_of(H264, VideoCodec::H264).unwrap();
        let b = camera_of(H264, VideoCodec::H264).unwrap();
        assert_ne!(a.gen(), b.gen(), "each tile a stream of its own");
        assert!(a.gen() > 0 && b.gen() > 0);
    }

    #[tokio::test]
    async fn a_camera_tiles_pull_takes_only_its_own_frames_and_ends_with_its_tile() {
        let a = camera_of(H264, VideoCodec::H264).unwrap();
        let b = camera_of(H264, VideoCodec::H264).unwrap();
        let mut first = whole(vec![1, 1], true, false);
        first.captured_ms = 33;
        assert_eq!(a.push(first), Pushed::Queued);
        assert_eq!(b.push(whole(vec![2], false, true)), Pushed::Queued);
        // The sink waits for a key: its pull says so, and the tile asks the sender
        assert!(!a.wants_key());
        let (status, body) = get(format!("/camera?gen={}&key=1", a.gen())).await;
        assert_eq!(status, StatusCode::OK);
        let got = stamped(&body);
        assert_eq!(got.len(), 1, "b's frame is not a's");
        assert_eq!(
            ((got[0].0).0, (got[0].0).1, &(got[0].0).3, got[0].1),
            (KEY, 1, &vec![1, 1], 33)
        );
        assert!(a.wants_key());
        let (_, body) = get(format!("/camera?gen={}&key=0", b.gen())).await;
        assert_eq!(
            frames(&body)
                .iter()
                .map(|f| (f.0, f.3.clone()))
                .collect::<Vec<_>>(),
            [(GAP, vec![2])]
        );
        // Nothing queued: a short wait, then 204
        let (status, _) = get(format!("/camera?gen={}&key=0", a.gen())).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(!a.wants_key(), "the last pull said its sink has its key");
        // The tile closes: its pull is over, the other's goes on
        let gone = a.gen();
        drop(a);
        assert_eq!(
            get(format!("/camera?gen={gone}&key=0")).await.0,
            StatusCode::GONE
        );
        b.push(whole(vec![3], false, false));
        assert_eq!(
            get(format!("/camera?gen={}&key=0", b.gen())).await.0,
            StatusCode::OK
        );
        // A generation never given, and the share's path for a camera's generation
        assert_eq!(get("/camera?gen=0&key=0".into()).await.0, StatusCode::GONE);
        assert_eq!(
            get(format!("/next?gen={}&key=0", b.gen())).await.0,
            StatusCode::GONE
        );
    }

    #[tokio::test]
    async fn a_frame_wakes_the_pull_waiting_on_its_tile_and_a_closed_tile_ends_it() {
        let a = Arc::new(camera_of(H264, VideoCodec::H264).unwrap());
        let gen = a.gen();
        let started = Instant::now();
        let waiting = tokio::spawn(get(format!("/camera?gen={gen}&key=0")));
        tokio::time::sleep(Duration::from_millis(20)).await;
        a.push(whole(vec![9], false, false));
        let (status, body) = waiting.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(frames(&body)[0].3, vec![9]);
        assert!(started.elapsed() < PULL_WAIT, "woken, not timed out");
        // A pull waiting when its tile closes ends at once with 410
        let waiting = tokio::spawn(get(format!("/camera?gen={gen}&key=0")));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let closed = Instant::now();
        drop(Arc::into_inner(a).unwrap());
        assert_eq!(waiting.await.unwrap().0, StatusCode::GONE);
        assert!(closed.elapsed() < PULL_WAIT);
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
