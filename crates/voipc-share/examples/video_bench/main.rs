//! Offline picture bench: one scene through the desktop sharer's frame path (`voipc-share`:
//! the encode loop's pacing, the ladder, `FrameProcessor`'s convert, encode, fragment and seal)
//! and a viewer's (`Assembly` over the opened fragments, `Decode`), on a virtual clock.
//!
//! It writes what a viewer shows at every source instant (two views, raw RGB24, for a scorer to
//! read from a pipe), per-frame logs, a few sample frames and a JSON summary. It scores nothing
//! itself: `tools/share-bench/score_picture.py` does, and `run_picture.sh` runs the matrix.
//!
//! ```text
//! cargo run --release -p voipc-share --example video_bench -- \
//!   --src scene.mkv --src-size 1920x1080 --src-fps 30 --preset 720 --fps 30 \
//!   --encoder libx264 --level 0 [--walk 0:1,5:0,9:1,12:2,15:3] [--frames N] [--capture damage|every]
//!   [--out-views PATH] [--frames-csv PATH] [--timeline-csv PATH]
//!   [--summary PATH] [--ppm-dir DIR --ppm-frames 87,237] [--bitstream PATH]
//!   [--rate-scale 0.5] [--drop-every 30] [--wire-cap BYTES]
//! ```
//! The last three are the skeptic's negative controls (tools/share-bench/controls.py), off by
//! default: every level's bitrate times F; one captured frame in N never reaches the encoder (a
//! capture glitch); each encoded frame cut to BYTES before it is sealed, as a smaller wire cap
//! would cut it.
//!
//! The encode loop is the engine's (`voipc_share::pacing::encode_loop`, which the app's
//! `run_encode_loop` runs too), with the scene as its frame source on the virtual clock.
//! What is the bench's own, not the app's: the virtual clock and the scene's arrivals on it,
//! each encode's step (the ladder's plan, fixed levels or a walk, in place of loss reports;
//! then the engine's `encode` and `send_or_owe`, in place of `process`), the encoder opened at
//! the row's start level closing the start level's encoder first, and the viewer's two
//! pictures (`viewer.rs`; the app's JPEG step emits over Tauri). Dev only.

mod logcap;
mod plan;
mod source;
mod stats;
mod viewer;

use ffmpeg_next as ffmpeg;
use l4f_video::encoder::Encoder;
use l4f_video::Codec;
use plan::LevelPlan;
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use voipc_crypto::{MediaKey, MediaKeyRing};
use voipc_protocol::types::VideoCodec;
use voipc_protocol::video::{
    VideoPacket, MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE, MAX_FRAGMENTS_PER_FRAME,
};
use voipc_share::ladder::{level_rate, Change, Content, CLIMB_AFTER_MS, LEVELS, START_LEVEL};
use voipc_share::pacing::{encode_loop, Preview};
use voipc_share::sender::{FrameProcessor, Refused, VideoSink};
use voipc_share::slot::{CapturedFrame, FrameSource, PixFmt};
use voipc_share::viewer::{Assembly, Decode};

/// The largest frame that crosses the wire whole: 255 fragments of 1243 bytes = 316,965 bytes.
/// `fragment_frame` keeps the first 255 fragments of a larger one, which the viewer's assembler
/// then takes for a whole frame.
const WIRE_CAP: usize = MAX_FRAGMENTS_PER_FRAME * MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE;

/// How late the encode thread's sleep may wake and still take a frame that arrived "at" its
/// deadline. The app sleeps until `at` and then takes the newest frame; a real sleep never wakes
/// exactly at `at`, while the virtual clock's whole-ns arrivals land 1 ns either side of a
/// deadline by rounding alone (2/30 s against 1/30 + 2/30 s), which took the older of two frames
/// every other time at a halved fps.
const WAKE_SLACK_NS: u64 = 1_000_000;

/// The channel and the sharer's session the bench seals under (any values: one key, one sharer).
const CHANNEL: u32 = 1;
const SHARER: u32 = 1;

// ── The virtual clock ──
// The engine reads its clock through a `fn() -> Instant`: here a fixed origin plus the bench's
// virtual time, which the loop sets before each call into the engine.
static ORIGIN: OnceLock<Instant> = OnceLock::new();
static VIRTUAL_NS: AtomicU64 = AtomicU64::new(0);

fn origin() -> Instant {
    *ORIGIN.get_or_init(Instant::now)
}

/// The engine's clock: the origin plus the virtual time.
fn virtual_now() -> Instant {
    instant_at(VIRTUAL_NS.load(Ordering::Relaxed))
}

/// Virtual ns as an instant on the engine's clock.
fn instant_at(ns: u64) -> Instant {
    origin() + Duration::from_nanos(ns)
}

/// What the sharer hands its sink: every sealed fragment, in order, for the viewer to open.
#[derive(Clone, Default)]
struct BenchSink(Rc<RefCell<Vec<Vec<u8>>>>);

impl VideoSink for BenchSink {
    fn capacity(&self) -> usize {
        usize::MAX
    }

    fn try_send(&self, packet: Vec<u8>) -> Result<(), Refused> {
        self.0.borrow_mut().push(packet);
        Ok(())
    }
}

struct Args {
    src: String,
    src_w: u32,
    src_h: u32,
    src_fps: u32,
    preset: u32,
    fps: u32,
    encoder: String,
    plan: LevelPlan,
    walk: bool,
    frames: Option<u64>,
    damage: bool,
    /// Raw RGB24 at the preset size, one frame per source instant: `decoded` over `native`
    /// (twice the preset's height), so one pipe carries both and the scorer splits them.
    out_views: Option<String>,
    frames_csv: Option<String>,
    timeline_csv: Option<String>,
    summary: Option<String>,
    ppm_dir: Option<String>,
    ppm_frames: Vec<u64>,
    bitstream: Option<String>,
    /// Controls: bitrate scale, one capture dropped in N, the wire cap.
    rate_scale: f32,
    drop_every: Option<u64>,
    wire_cap: usize,
}

fn parse_args() -> Result<Args, String> {
    let mut kv = std::collections::HashMap::new();
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let key = k
            .strip_prefix("--")
            .ok_or_else(|| format!("unexpected argument {k}"))?
            .to_owned();
        let v = it.next().ok_or_else(|| format!("--{key} needs a value"))?;
        kv.insert(key, v);
    }
    let get = |k: &str| kv.get(k).cloned();
    let need = |k: &str| get(k).ok_or_else(|| format!("--{k} is required"));
    let num =
        |k: &str| -> Result<u32, String> { need(k)?.parse().map_err(|e| format!("--{k}: {e}")) };
    let (sw, sh) = need("src-size")?
        .split_once('x')
        .map(|(a, b)| (a.parse::<u32>(), b.parse::<u32>()))
        .ok_or("--src-size is WxH")?;
    let (plan, walk) = match (get("level"), get("walk")) {
        (Some(l), None) => {
            let l: u8 = l.parse().map_err(|e| format!("--level: {e}"))?;
            if l as usize >= LEVELS.len() {
                return Err(format!("--level {l} is past the ladder"));
            }
            (LevelPlan::fixed(l), false)
        }
        (None, Some(w)) => (LevelPlan::parse(&w)?, true),
        _ => return Err("give one of --level or --walk".into()),
    };
    Ok(Args {
        src: need("src")?,
        src_w: sw.map_err(|e| format!("--src-size: {e}"))?,
        src_h: sh.map_err(|e| format!("--src-size: {e}"))?,
        src_fps: num("src-fps")?,
        preset: num("preset")?,
        // control.rs:343: clamped 1..60
        fps: num("fps")?.clamp(1, 60),
        encoder: need("encoder")?,
        plan,
        walk,
        frames: get("frames")
            .map(|f| f.parse::<u64>())
            .transpose()
            .map_err(|e| format!("--frames: {e}"))?,
        damage: match get("capture").as_deref() {
            None | Some("damage") => true,
            Some("every") => false,
            Some(o) => return Err(format!("--capture {o}: damage or every")),
        },
        out_views: get("out-views"),
        frames_csv: get("frames-csv"),
        timeline_csv: get("timeline-csv"),
        summary: get("summary"),
        ppm_dir: get("ppm-dir"),
        ppm_frames: get("ppm-frames")
            .map(|s| {
                s.split(',')
                    .filter(|x| !x.is_empty())
                    .map(|x| {
                        x.trim()
                            .parse::<u64>()
                            .map_err(|e| format!("--ppm-frames: {e}"))
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .transpose()?
            .unwrap_or_default(),
        bitstream: get("bitstream"),
        rate_scale: get("rate-scale")
            .map(|s| s.parse::<f32>().map_err(|e| format!("--rate-scale: {e}")))
            .transpose()?
            .unwrap_or(1.0),
        drop_every: get("drop-every")
            .map(|s| s.parse::<u64>().map_err(|e| format!("--drop-every: {e}")))
            .transpose()?
            .filter(|n| *n >= 2),
        wire_cap: get("wire-cap")
            .map(|s| s.parse::<usize>().map_err(|e| format!("--wire-cap: {e}")))
            .transpose()?
            .unwrap_or(WIRE_CAP),
    })
}

/// One captured frame as the encode thread holds it.
struct Arrival {
    idx: u64,
    t: u64,
    frame: CapturedFrame,
}

/// The scene as the encode loop's frame source: each captured frame comes at its source
/// instant on the virtual clock, and every wait moves that clock (processing takes no time).
/// With `damage`, a frame identical to the one before is no capture at all (PipeWire
/// screencast and WGC send nothing while nothing changes).
struct Scene {
    src: RefCell<source::Source>,
    src_w: u32,
    src_h: u32,
    src_fps: u32,
    damage: bool,
    drop_every: Option<u64>,
    peeked: RefCell<Option<Arrival>>,
    spare: RefCell<Vec<u8>>,
    previous_src: RefCell<Vec<u8>>,
    /// Source frames read so far (captured or not).
    src_frames: Cell<u64>,
    /// Captured frames the encode loop took, fresh or replaced by a newer one.
    arrivals: Cell<u64>,
    /// The source index of the frame handed out last.
    handed: Cell<u64>,
    /// A source error, which ends the loop.
    error: RefCell<Option<String>>,
    /// The share's `active`: cleared at the scene's end.
    active: Arc<AtomicBool>,
}

impl Scene {
    fn t_of(&self, k: u64) -> u64 {
        k * 1_000_000_000 / self.src_fps as u64
    }

    /// The next captured frame, read from the source.
    fn read(&self) -> Result<Option<Arrival>, String> {
        loop {
            let mut buf = std::mem::take(&mut *self.spare.borrow_mut());
            if !self.src.borrow_mut().next(&mut buf)? {
                return Ok(None);
            }
            let idx = self.src_frames.get();
            self.src_frames.set(idx + 1);
            // Control: a capture glitch, this frame never reaches the encode thread
            if self.drop_every.is_some_and(|n| idx % n == n - 1) {
                *self.spare.borrow_mut() = buf;
                continue;
            }
            let mut previous = self.previous_src.borrow_mut();
            if self.damage && idx > 0 && buf == *previous {
                *self.spare.borrow_mut() = buf;
                continue;
            }
            previous.clear();
            previous.extend_from_slice(&buf);
            let t = self.t_of(idx);
            let frame = CapturedFrame {
                pixels: buf,
                width: self.src_w as usize,
                height: self.src_h as usize,
                stride: self.src_w as usize * 4,
                fmt: PixFmt::Bgra,
                at: instant_at(t),
            };
            return Ok(Some(Arrival { idx, t, frame }));
        }
    }

    /// When the next captured frame comes, if one does. A source error ends the share.
    fn peek(&self) -> Option<u64> {
        if self.peeked.borrow().is_none() {
            match self.read() {
                Ok(next) => *self.peeked.borrow_mut() = next,
                Err(e) => {
                    *self.error.borrow_mut() = Some(e);
                    self.active.store(false, Ordering::Relaxed);
                }
            }
        }
        self.peeked.borrow().as_ref().map(|p| p.t)
    }

    /// The peeked frame, taken by the encode loop.
    fn hand(&self) -> Arrival {
        let a = self.peeked.borrow_mut().take().expect("peeked");
        self.arrivals.set(self.arrivals.get() + 1);
        self.handed.set(a.idx);
        a
    }
}

impl FrameSource for Scene {
    fn take_timeout(&self, timeout: Duration) -> Option<CapturedFrame> {
        let now = VIRTUAL_NS.load(Ordering::Relaxed);
        let until = now + timeout.as_nanos() as u64;
        match self.peek() {
            Some(t) if t <= until => {
                VIRTUAL_NS.store(t.max(now), Ordering::Relaxed);
                Some(self.hand().frame)
            }
            Some(_) => {
                VIRTUAL_NS.store(until, Ordering::Relaxed);
                None
            }
            // The scene's end: idle ticks up to it, then the share stops
            None => {
                if self.error.borrow().is_none() && self.t_of(self.src_frames.get()) > until {
                    VIRTUAL_NS.store(until, Ordering::Relaxed);
                } else {
                    self.active.store(false, Ordering::Relaxed);
                }
                None
            }
        }
    }

    fn newest_after(&self, wait: Duration) -> Option<CapturedFrame> {
        let at = VIRTUAL_NS.load(Ordering::Relaxed) + wait.as_nanos() as u64;
        VIRTUAL_NS.store(at, Ordering::Relaxed);
        // The newest frame by `at` (latest-wins slot)
        let mut newest: Option<Arrival> = None;
        while self.peek().is_some_and(|t| t <= at + WAKE_SLACK_NS) {
            if let Some(older) = newest.replace(self.hand()) {
                self.recycle(older.frame.pixels);
            }
        }
        newest.map(|a| a.frame)
    }

    fn recycle(&self, buf: Vec<u8>) {
        *self.spare.borrow_mut() = buf;
    }
}

/// The sharer's preview: the bench has none.
struct NoPreview;

impl Preview for NoPreview {
    fn drawn(&self) -> bool {
        true
    }

    fn show(&mut self, _: &CapturedFrame) {}
}

/// What the viewer shows now, in both views.
struct Shown {
    decoded: Vec<u8>,
    native: Vec<u8>,
    enc_idx: i64,
    src_idx: i64,
}

/// One encode, as the per-frame log keeps it.
struct EncRow {
    enc_idx: u64,
    src_idx: u64,
    t_ns: u64,
    level: u8,
    forced: bool,
    key: bool,
    bytes: usize,
    wire_bytes: usize,
    truncated: bool,
    packets: usize,
    conv_ms: f64,
    enc_ms: f64,
    dec_ms: f64,
    jpeg_ms: f64,
    decoded: bool,
    idle: bool,
}

/// A ladder step as the walk took it.
struct Step {
    t_ns: u64,
    from: u8,
    to: u8,
    how: &'static str,
}

/// What the bench keeps of the sharer beside the engine's `FrameProcessor`.
struct Sharer {
    encoder_opened: String,
    forced: String,
    steps: Vec<Step>,
    multi_packet_calls: u64,
}

/// Which encoder l4f-video says it opened.
fn opened_encoder(log: &[String]) -> String {
    log.iter()
        .find_map(|l| {
            if l.contains("software encoder") {
                Some("libx264".to_owned())
            } else if l.contains("hardware encoder (") {
                l.rsplit('(')
                    .next()
                    .map(|s| s.trim_end_matches(')').to_owned())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".into())
}

/// `Encoder::new` as the app calls it (forced by name), and which encoder really opened.
fn open_encoder(
    w: u32,
    h: u32,
    kbps: u32,
    fps: u32,
    forced: &str,
) -> Result<(Encoder, String), String> {
    logcap::take();
    let enc = Encoder::new(Codec::H264, w, h, kbps, fps, Some(forced))
        .map_err(|e| format!("encoder {forced}: {e:#}"))?;
    let log = logcap::take();
    let opened = opened_encoder(&log);
    let node = log
        .iter()
        .find(|l| l.contains("VAAPI on"))
        .map(|l| format!(" [{}]", l.split("VAAPI on ").nth(1).unwrap_or("")))
        .unwrap_or_default();
    if opened != forced {
        return Err(format!(
            "forced {forced} but {opened} opened: the row would measure the wrong encoder ({})",
            log.join(" | ")
        ));
    }
    Ok((enc, format!("{opened}{node}")))
}

impl Sharer {
    /// The engine's `set_level` (in place where the encoder can, else a rebuild that owes an
    /// IDR), at virtual time `t_ns`. A rebuild that failed, or opened another encoder than the
    /// forced one, ends the row: it would measure the wrong thing.
    fn set_level(
        &mut self,
        p: &mut FrameProcessor<BenchSink>,
        next: u8,
        t_ns: u64,
    ) -> Result<(), String> {
        let from = p.level;
        let change = if next < from {
            Change::Up
        } else {
            Change::Down
        };
        logcap::take();
        VIRTUAL_NS.store(t_ns, Ordering::Relaxed);
        p.set_level(next, change);
        let log = logcap::take();
        if p.level != next {
            return Err(format!(
                "level {from} -> {next}: the encoder did not rebuild ({})",
                log.join(" | ")
            ));
        }
        let how = if log.iter().any(|l| l.contains("changed in place")) {
            "in place"
        } else {
            let opened = opened_encoder(&log);
            if opened != self.forced {
                return Err(format!(
                    "forced {} but {opened} opened at level {next}: the row would measure the wrong encoder",
                    self.forced
                ));
            }
            "rebuild"
        };
        self.steps.push(Step {
            t_ns,
            from,
            to: next,
            how,
        });
        Ok(())
    }
}

/// The viewer's half: the fragments opened and assembled, decoded, and the two views.
struct Viewer {
    keys: MediaKeyRing,
    assembly: Assembly,
    view: Decode,
    native: viewer::Native,
    rgb: Vec<u8>,
    decode_errors: u64,
    /// The preset's box, which every shown picture fills (`viewer::fit_into`).
    out_size: (u32, u32),
}

impl Viewer {
    /// The whole frames in the fragments the sharer sealed: each opened under the key it names
    /// (as `network::open_media` opens one), then assembled. (data, keyframe) in order.
    fn assemble(&mut self, packets: Vec<Vec<u8>>) -> Result<Vec<(Vec<u8>, bool)>, String> {
        let mut out = Vec::new();
        for bytes in packets {
            let mut packet =
                VideoPacket::from_bytes(&bytes).map_err(|e| format!("fragment: {e}"))?;
            let key = self
                .keys
                .get_for(CHANNEL, packet.session_id, packet.stream_id, packet.key_id)
                .ok_or("no key for a fragment")?;
            let aad = voipc_crypto::build_aad(CHANNEL, bytes[0], packet.session_id);
            packet.payload = voipc_crypto::media_decrypt(
                key,
                packet.stream_id,
                packet.frame_id,
                packet.fragment_index as u32,
                &aad,
                &packet.payload,
            )
            .map_err(|e| format!("open a fragment: {e}"))?;
            // In order and whole: nothing waits, so the clock does not matter
            for frame in self.assembly.add(&packet, 0) {
                if frame.gap_before {
                    return Err(format!(
                        "a frame before {} dropped by the assembler",
                        packet.frame_id
                    ));
                }
                out.push((frame.data, frame.is_keyframe));
            }
        }
        if self.assembly.deadline().is_some() {
            return Err("a whole frame waits for one the sharer did not send".into());
        }
        Ok(out)
    }
}

fn write_ppm(path: &str, w: u32, h: u32, rgb: &[u8]) -> Result<(), String> {
    let mut f = BufWriter::new(File::create(path).map_err(|e| format!("{path}: {e}"))?);
    write!(f, "P6\n{w} {h}\n255\n").map_err(|e| e.to_string())?;
    f.write_all(rgb).map_err(|e| e.to_string())
}

fn open_out(path: &Option<String>) -> Result<Option<BufWriter<File>>, String> {
    path.as_ref()
        .map(|p| {
            File::create(p)
                .map(|f| BufWriter::with_capacity(1 << 20, f))
                .map_err(|e| format!("{p}: {e}"))
        })
        .transpose()
}

fn run(a: Args) -> Result<(), String> {
    logcap::install();
    ffmpeg::init().map_err(|e| e.to_string())?;
    ffmpeg::util::log::set_level(ffmpeg::util::log::Level::Error);
    // The engine's ladder rebuilds open the forced encoder too (voipc_share::codec::forced_encoder)
    std::env::set_var("VOIPC_VIDEO_ENCODER", &a.encoder);
    let _ = origin();

    // control.rs:339-365: the preset's fixed size and bitrate_kbps_at(fps)
    let res = l4f_video::Resolution::from_height(a.preset as u16)
        .ok_or_else(|| format!("no preset {}p", a.preset))?;
    let (w, h) = (res.width(), res.height());
    let base_kbps = (res.bitrate_kbps_at(a.fps) as f32 * a.rate_scale) as u32;
    // linux.rs:391-401: the encoder opens at START_LEVEL's rate
    let (k0, f0) = level_rate(base_kbps, a.fps, START_LEVEL, Content::Text);
    let (mut encoder, mut opened) = open_encoder(w, h, k0, f0, &a.encoder)?;
    // A row that starts at another level: what `set_level` would give before the first frame.
    // libx264 changes in place; the others are rebuilt, the START_LEVEL encoder closed before the
    // new one opens, as `set_level` does: NVENC (driver 620.73.04) crashed the process in
    // libnvcuvid's worker thread 6 of 6 times when a session that never encoded closed right
    // after a second one opened, with a 4K source scaled to 1080p.
    let start = a.plan.at(0);
    let mut start_steps = Vec::new();
    if start != START_LEVEL {
        let (k, f) = level_rate(base_kbps, a.fps, start, Content::Text);
        let how = if encoder.set_rate(k, f) {
            "in place"
        } else {
            drop(encoder);
            (encoder, opened) = open_encoder(w, h, k, f, &a.encoder)?;
            "rebuild"
        };
        start_steps.push(Step {
            t_ns: 0,
            from: START_LEVEL,
            to: start,
            how,
        });
    }
    // One media key, which the sharer seals under and the viewer opens with
    let key = MediaKey::new(CHANNEL, 1, SHARER, [7u8; 32]);
    let mut sharer_keys = MediaKeyRing::default();
    sharer_keys.install(key.clone(), CHANNEL);
    let mut viewer_keys = MediaKeyRing::default();
    viewer_keys.install(key, CHANNEL);
    let sink = BenchSink::default();
    let active = Arc::new(AtomicBool::new(true));
    // As linux.rs and windows.rs build it, watched from the first frame
    let mut p = FrameProcessor {
        encoder: Some(encoder),
        codec: VideoCodec::H264,
        i420_buf: Vec::new(),
        full_res_i420_buf: Vec::new(),
        converter: None,
        keys: Default::default(),
        start_time: virtual_now(),
        target_width: w,
        target_height: h,
        tier: (w, h),
        content: Content::Text,
        start_level: START_LEVEL,
        source: (0, 0),
        resize: None,
        active: active.clone(),
        // The first watched frame is a forced IDR (FrameProcessor::process)
        keyframe_requests: Arc::new(AtomicU32::new(1)),
        loss_ms: Arc::new(AtomicU64::new(0)),
        base_bitrate_kbps: base_kbps,
        base_fps: a.fps,
        level: start,
        level_changed: virtual_now(),
        last_change: Change::Start,
        climb_wait_ms: CLIMB_AFTER_MS,
        sent_since_start: false,
        video_tx: sink.clone(),
        session_id: SHARER,
        media_key: Arc::new(Mutex::new(sharer_keys)),
        channel_id: Arc::new(AtomicU32::new(CHANNEL)),
        frames_sent: Arc::default(),
        bytes_sent: Arc::default(),
        going_out: Arc::default(),
        viewers: Arc::new(AtomicU32::new(1)),
        watched: true,
        clock: virtual_now,
        times: Default::default(),
    };
    let mut sh = Sharer {
        encoder_opened: opened,
        forced: a.encoder.clone(),
        steps: start_steps,
        multi_packet_calls: 0,
    };
    let mut vw = Viewer {
        keys: viewer_keys,
        assembly: Assembly::default(),
        view: Decode::default(),
        native: viewer::Native::new()?,
        rgb: Vec::new(),
        decode_errors: 0,
        out_size: (w, h),
    };
    vw.view
        .open(SHARER, VideoCodec::H264)
        .map_err(|e| e.to_string())?;

    let scene = Scene {
        src: RefCell::new(source::Source::open(&a.src, a.src_w, a.src_h, a.frames)?),
        src_w: a.src_w,
        src_h: a.src_h,
        src_fps: a.src_fps,
        damage: a.damage,
        drop_every: a.drop_every,
        peeked: RefCell::new(None),
        spare: RefCell::new(Vec::new()),
        previous_src: RefCell::new(Vec::new()),
        src_frames: Cell::new(0),
        arrivals: Cell::new(0),
        handed: Cell::new(0),
        error: RefCell::new(None),
        active,
    };
    let mut out_views = open_out(&a.out_views)?;
    let mut bitstream = open_out(&a.bitstream)?;
    let mut hash = stats::Fnv::new();

    let t_of = |k: u64| k * 1_000_000_000 / a.src_fps as u64;
    let frame_rgb = (w * h * 3) as usize;
    let mut shown = Shown {
        decoded: vec![0u8; frame_rgb],
        native: vec![0u8; frame_rgb],
        enc_idx: -1,
        src_idx: -1,
    };
    let mut timeline: Vec<(u64, i64, i64, bool)> = Vec::new();
    let mut next_instant = 0u64;
    let mut rows: Vec<EncRow> = Vec::new();
    let started = Instant::now();

    // Writes what the viewer shows at every source instant before `until` (exclusive).
    macro_rules! flush_until {
        ($until:expr, $limit:expr) => {{
            while next_instant < $limit && t_of(next_instant) < $until {
                let fresh = timeline.last().is_none_or(|l| l.1 != shown.enc_idx);
                timeline.push((next_instant, shown.enc_idx, shown.src_idx, fresh));
                if let Some(o) = out_views.as_mut() {
                    o.write_all(&shown.decoded)
                        .map_err(|e| format!("views out: {e}"))?;
                    o.write_all(&shown.native)
                        .map_err(|e| format!("views out: {e}"))?;
                }
                if let Some(dir) = &a.ppm_dir {
                    if a.ppm_frames.contains(&next_instant) {
                        write_ppm(
                            &format!("{dir}/decoded-{next_instant:05}.ppm"),
                            w,
                            h,
                            &shown.decoded,
                        )?;
                        write_ppm(
                            &format!("{dir}/native-{next_instant:05}.ppm"),
                            w,
                            h,
                            &shown.native,
                        )?;
                    }
                }
                next_instant += 1;
            }
        }};
    }

    // One encode at virtual time `now`: the ladder's plan applied (in place of `adapt`, which
    // steps on loss reports), the engine's `encode` and `send_or_owe` (seal, the sink, a forced
    // IDR that did not go out owed again), then the viewer's half on what came out.
    let mut process = |sh: &mut Sharer,
                       p: &mut FrameProcessor<BenchSink>,
                       vw: &mut Viewer,
                       frame: &CapturedFrame,
                       idx: u64,
                       now: u64,
                       idle: bool,
                       rows: &mut Vec<EncRow>,
                       new_shown: &mut Option<(Vec<u8>, Vec<u8>)>|
     -> Result<(), String> {
        let want = a.plan.at(now);
        if want != p.level {
            sh.set_level(p, want, now)?;
        }
        VIRTUAL_NS.store(now, Ordering::Relaxed);
        let mut encoded = p
            .encode(frame, !idle)
            .ok_or("the engine encoded nothing (no media key, or an unknown pixel format)")?;
        let forced = encoded.forced();
        let frames = match encoded.packets.as_mut() {
            Ok(frames) => frames,
            Err(e) => return Err(format!("encode: {e:#}")),
        };
        let conv_ms = p.times.convert.as_secs_f64() * 1e3;
        let enc_ms = p.times.encode.as_secs_f64() * 1e3;
        if frames.len() > 1 {
            sh.multi_packet_calls += 1;
        }
        let packets = frames.len();
        // (bytes, keyframe) of each packet as the encoder made it
        let made: Vec<(usize, bool)> = frames
            .iter()
            .map(|ef| (ef.data.len(), ef.is_keyframe))
            .collect();
        // Control: a smaller wire cap, which cuts each frame before it is sealed
        if a.wire_cap < WIRE_CAP {
            for ef in frames.iter_mut() {
                ef.data.truncate(a.wire_cap);
            }
        }
        p.send_or_owe(encoded);
        let sealed = std::mem::take(&mut *sink.0.borrow_mut());
        let wire = vw.assemble(sealed)?;
        if wire.len() != made.len() {
            return Err(format!(
                "{} packets encoded, {} came out whole",
                made.len(),
                wire.len()
            ));
        }
        for ((bytes, key), (data, wire_key)) in made.into_iter().zip(wire) {
            if key != wire_key {
                return Err("a packet's keyframe flag changed on the wire".into());
            }
            hash.update(&data);
            if let Some(b) = bitstream.as_mut() {
                b.write_all(&data).map_err(|e| format!("bitstream: {e}"))?;
            }
            // What the desktop viewer's decode task does with a whole frame (no gap in front)
            let t2 = Instant::now();
            let decoded = vw.view.decode(&data);
            let dec_ms = t2.elapsed().as_secs_f64() * 1e3;
            vw.view.judge(false, key, decoded.is_ok());
            let mut jpeg_ms = 0.0;
            let mut ok = false;
            match decoded {
                Ok(frames) if !vw.view.suppressed() => {
                    for f in frames {
                        viewer::decoded_rgb(&f, &mut vw.rgb);
                        let nat = vw.native.view(&f)?;
                        jpeg_ms += nat.jpeg_ms;
                        let (bw, bh) = vw.out_size;
                        *new_shown = Some((
                            viewer::fit_into(vw.rgb.clone(), f.width, f.height, bw, bh)?,
                            viewer::fit_into(nat.rgb, f.width, f.height, bw, bh)?,
                        ));
                        ok = true;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    vw.decode_errors += 1;
                    eprintln!("video_bench: decode error at {idx}: {e:#}");
                }
            }
            rows.push(EncRow {
                enc_idx: rows.len() as u64,
                src_idx: idx,
                t_ns: now,
                level: p.level,
                forced,
                key,
                bytes,
                wire_bytes: data.len(),
                truncated: data.len() < bytes,
                packets,
                conv_ms,
                enc_ms,
                dec_ms,
                jpeg_ms,
                decoded: ok,
                idle,
            });
        }
        Ok(())
    };

    // The engine's encode loop on the scene and the virtual clock. Each encode is `process`
    // above in place of `FrameProcessor::process`; an error ends the share, and nothing after
    // the scene's end is encoded.
    let total_limit = a.frames.unwrap_or(u64::MAX);
    let mut failed: Option<String> = None;
    let mut last_idx = 0u64;
    encode_loop(&scene, &mut p, NoPreview, |p, frame, idle| {
        if failed.is_some() || !p.active.load(Ordering::Relaxed) {
            return;
        }
        if !idle {
            last_idx = scene.handed.get();
        }
        let now = VIRTUAL_NS.load(Ordering::Relaxed);
        let mut step = || -> Result<(), String> {
            let mut ns = None;
            process(
                &mut sh, p, &mut vw, frame, last_idx, now, idle, &mut rows, &mut ns,
            )?;
            if let Some((d, n)) = ns {
                flush_until!(now, total_limit);
                shown = Shown {
                    decoded: d,
                    native: n,
                    enc_idx: rows.len() as i64 - 1,
                    src_idx: last_idx as i64,
                };
            }
            Ok(())
        };
        if let Err(e) = step() {
            failed = Some(e);
            p.active.store(false, Ordering::Relaxed);
        }
    });
    if let Some(e) = failed.or_else(|| scene.error.take()) {
        return Err(e);
    }
    let arrivals = scene.arrivals.get();
    let n_src = scene.src_frames.get();
    flush_until!(u64::MAX, n_src);
    for o in [out_views.as_mut(), bitstream.as_mut()]
        .into_iter()
        .flatten()
    {
        o.flush().map_err(|e| format!("flush: {e}"))?;
    }
    drop(out_views);
    let wall_s = started.elapsed().as_secs_f64();

    if let Some(p) = &a.frames_csv {
        let mut f = BufWriter::new(File::create(p).map_err(|e| format!("{p}: {e}"))?);
        writeln!(f, "enc_idx,src_idx,t_ms,level,forced,key,bytes,wire_bytes,truncated,packets,conv_ms,enc_ms,dec_ms,jpeg_ms,decoded,idle")
            .map_err(|e| e.to_string())?;
        for r in &rows {
            writeln!(
                f,
                "{},{},{:.3},{},{},{},{},{},{},{},{:.3},{:.3},{:.3},{:.3},{},{}",
                r.enc_idx,
                r.src_idx,
                r.t_ns as f64 / 1e6,
                r.level,
                r.forced as u8,
                r.key as u8,
                r.bytes,
                r.wire_bytes,
                r.truncated as u8,
                r.packets,
                r.conv_ms,
                r.enc_ms,
                r.dec_ms,
                r.jpeg_ms,
                r.decoded as u8,
                r.idle as u8
            )
            .map_err(|e| e.to_string())?;
        }
    }
    if let Some(p) = &a.timeline_csv {
        let mut f = BufWriter::new(File::create(p).map_err(|e| format!("{p}: {e}"))?);
        writeln!(f, "src_idx,shown_enc,shown_src,fresh").map_err(|e| e.to_string())?;
        for (k, e, s, fresh) in &timeline {
            writeln!(f, "{k},{e},{s},{}", *fresh as u8).map_err(|e| e.to_string())?;
        }
    }

    // Summary
    let duration_s = n_src as f64 / a.src_fps as f64;
    let target_kbps = {
        // The plan's rate, time-weighted over the run
        let end = (duration_s * 1e9) as u64;
        let mut acc = 0f64;
        for (i, (t, l)) in a.plan.steps.iter().enumerate() {
            let t1 = a.plan.steps.get(i + 1).map(|s| s.0).unwrap_or(end).min(end);
            if t1 > *t {
                acc += level_rate(base_kbps, a.fps, *l, Content::Text).0 as f64 * (t1 - t) as f64;
            }
        }
        acc / end.max(1) as f64
    };
    let bytes: Vec<f64> = rows.iter().map(|r| r.bytes as f64).collect();
    let keys: Vec<f64> = rows
        .iter()
        .filter(|r| r.key)
        .map(|r| r.bytes as f64)
        .collect();
    let deltas: Vec<f64> = rows
        .iter()
        .filter(|r| !r.key)
        .map(|r| r.bytes as f64)
        .collect();
    let wire_total: f64 = rows.iter().map(|r| r.wire_bytes as f64).sum();
    let enc_total: f64 = bytes.iter().sum();
    let col = |f: fn(&EncRow) -> f64| rows.iter().map(f).collect::<Vec<f64>>();
    let mut j = stats::Json::new();
    j.str("src", &a.src)
        .str("src_size", &format!("{}x{}", a.src_w, a.src_h))
        .num("src_fps", a.src_fps as f64)
        .num("preset", a.preset as f64)
        .str("out_size", &format!("{w}x{h}"))
        .num("fps", a.fps as f64)
        .str("encoder", &a.encoder)
        .str("encoder_opened", &sh.encoder_opened)
        .str(
            "plan",
            &a.plan
                .steps
                .iter()
                .map(|(t, l)| format!("{}:{l}", *t as f64 / 1e9))
                .collect::<Vec<_>>()
                .join(","),
        )
        .bool("walk", a.walk)
        .bool("damage_capture", a.damage)
        .str(
            "mirror",
            "none: voipc-share (the app's frame path) on a virtual clock",
        )
        .num("src_frames", n_src as f64)
        .num("arrivals", arrivals as f64)
        .num("encoded", rows.len() as f64)
        .num(
            "idle_encodes",
            rows.iter().filter(|r| r.idle).count() as f64,
        )
        .num("keyframes", keys.len() as f64)
        .num("forced", rows.iter().filter(|r| r.forced).count() as f64)
        .num("duration_s", duration_s)
        .num("base_kbps", base_kbps as f64)
        .num("target_kbps", target_kbps)
        .num(
            "actual_kbps",
            enc_total * 8.0 / 1000.0 / duration_s.max(1e-9),
        )
        .num(
            "wire_kbps",
            wire_total * 8.0 / 1000.0 / duration_s.max(1e-9),
        )
        .num("wire_cap_bytes", a.wire_cap as f64)
        .num("rate_scale", a.rate_scale as f64)
        .num("drop_every", a.drop_every.unwrap_or(0) as f64)
        .num(
            "over_cap",
            rows.iter().filter(|r| r.truncated).count() as f64,
        )
        .num(
            "over_cap_keys",
            rows.iter().filter(|r| r.truncated && r.key).count() as f64,
        )
        .num("multi_packet_calls", sh.multi_packet_calls as f64)
        .num("decode_errors", vw.decode_errors as f64)
        .num(
            "not_decoded",
            rows.iter().filter(|r| !r.decoded).count() as f64,
        )
        .pct("frame_bytes", &bytes)
        .pct("delta_bytes", &deltas)
        .pct("key_bytes", &keys)
        .num(
            "max_fragments",
            rows.iter()
                .map(|r| r.bytes.div_ceil(MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE))
                .max()
                .unwrap_or(0) as f64,
        )
        .pct("conv_ms", &col(|r| r.conv_ms))
        .pct("enc_ms", &col(|r| r.enc_ms))
        .pct("dec_ms", &col(|r| r.dec_ms))
        .pct(
            "jpeg_ms",
            &rows
                .iter()
                .filter(|r| r.decoded)
                .map(|r| r.jpeg_ms)
                .collect::<Vec<_>>(),
        )
        .str("bitstream_fnv64", &format!("{:016x}", hash.finish()))
        .raw(
            "steps",
            &format!(
                "[{}]",
                sh.steps
                    .iter()
                    .map(|s| format!(
                        "{{\"t_s\":{:.3},\"from\":{},\"to\":{},\"how\":\"{}\"}}",
                        s.t_ns as f64 / 1e9,
                        s.from,
                        s.to,
                        s.how
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        )
        .num("wall_s", wall_s);
    let text = j.finish();
    match &a.summary {
        Some(p) => std::fs::write(p, &text).map_err(|e| format!("{p}: {e}"))?,
        None => println!("{text}"),
    }
    Ok(())
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("video_bench: {e}\n(see the header of examples/video_bench/main.rs)");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(args) {
        eprintln!("video_bench: {e}");
        std::process::exit(1);
    }
}
