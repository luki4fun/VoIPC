//! The microphone's per-frame chain, from the capture ring to an Opus packet.
//!
//! The app's capture thread (`spawn_capture_encode_task`, client/src-tauri
//! network.rs) and the voice bench (`examples/voice_bench`) both run this
//! code, so what the bench measures is what ships. Per 20 ms frame, in this
//! order:
//! 1. [`FrameAssembler`] collects a whole frame out of the capture ring;
//! 2. [`CaptureChain::process`]: the echo canceller (desktop), RNNoise, the
//!    voice detector and the level meter, then our own lane (effect, muffle,
//!    room), which runs on every frame so its filters never step;
//! 3. [`on_air`] decides whether this frame goes out — push-to-talk, voice
//!    activation, always-on, and mute over all of them. Nothing here sends
//!    anything; the app reads the verdict;
//! 4. off the air, [`CaptureChain::hold`] closes the lane's transmission;
//!    on the air, [`CaptureChain::limit`] then [`CaptureChain::encode`].
//!
//! Push-to-talk on desktop (1.15) keeps this chain open between presses and
//! gates by capture time instead: [`CaptureChain::process_gated`] with a
//! [`PttGate`], which lets out only what was captured between the press and
//! the release ([`KeyLog`] stamps the key, [`CaptureStamp`]s say when the
//! device captured each sample).
//!
//! What stays in the app: the device and its rebuilds, the gate's state
//! (transmitting, mode, mute), the sequence counter, media encryption and
//! sending, the SDK's talk events, the UI.
//!
//! Waiting is the driver's: short of a whole frame the app's thread sleeps
//! [`CAPTURE_POLL`], the bench advances its event queue.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ringbuf::traits::{Consumer, Producer, Split};

use crate::denoise::Denoiser;
use crate::encoder::Encoder;
use crate::mixer::{Limiter, SourceChain};
use crate::spatial::Effect;
use crate::vad::VoiceActivityDetector;

/// How long the capture thread sleeps when the ring holds less than a frame.
pub const CAPTURE_POLL: Duration = Duration::from_millis(5);
/// The voice detector's hold time: how long it stays open after the voice.
pub const VAD_HOLD_MS: u32 = 300;
/// The voice detector's frame: one Opus frame.
pub const VAD_FRAME_MS: u32 = 20;

/// What the chain reads from its host per frame, at the points the capture
/// loop always read it (the user may change these live).
pub trait MicControls {
    /// Whether RNNoise suppresses noise (its voice probability is read
    /// either way).
    fn noise_suppression(&self) -> bool;
    /// The voice detector's level threshold, in dBFS.
    fn vad_threshold_db(&self) -> f32;
    /// Our own lane, packed as the app keeps it: effect id in bits 0-7,
    /// muffle in 8-15, reverb in 16-23, water in 24-31.
    fn sender_lane(&self) -> u32;
    /// The frame's level for the UI meter, in dB (every frame, on air or not).
    fn level(&mut self, _db: f32) {}
    /// The frame right after the echo canceller (the bench records it).
    fn after_echo(&mut self, _pcm: &[f32]) {}
    /// The user's input gain (linear, 1 = as the microphone delivers it).
    /// Applied behind the echo canceller with a ramp; the chain's limiter,
    /// not a clamp, takes the peaks a gain over 1 makes (1.15 T2.6).
    fn input_gain(&self) -> f32 {
        1.0
    }
    /// RNNoise's voice probability of the frame, as the gate reads it (the
    /// microphone test shows it), when noise suppression runs.
    fn voice_probability(&mut self, _p: Option<f32>) {}
}

/// Turns 20 ms of PCM into one Opus packet.
pub trait FrameEncoder {
    fn encode(&mut self, pcm: &[f32]) -> anyhow::Result<Vec<u8>>;
}

/// A chain that never encodes: the microphone test runs the chain up to the
/// gate and sends nothing.
pub struct NoEncoder;

impl FrameEncoder for NoEncoder {
    fn encode(&mut self, _pcm: &[f32]) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("this chain does not encode")
    }
}

impl FrameEncoder for Encoder {
    fn encode(&mut self, pcm: &[f32]) -> anyhow::Result<Vec<u8>> {
        Encoder::encode(self, pcm)
    }
}

/// One frame's verdict from [`CaptureChain::process`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicFrame {
    /// The voice detector hears speech (it holds open [`VAD_HOLD_MS`]).
    pub voice: bool,
    /// The lane effect this frame was rendered with.
    pub fx: Effect,
    /// Push-to-talk: some of this frame was captured while the key was down
    /// (always false from [`CaptureChain::process`]).
    pub pressed: bool,
}

/// What sends voice, as the user chose it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendMode {
    PushToTalk,
    VoiceActivation,
    AlwaysOn,
}

/// The send gate: whether a processed frame goes out. Mute wins over every
/// mode. Push-to-talk sends what its gate let through (`pressed`; on a host
/// without capture-time gating, the capture runs only while the key is down,
/// and the app passes true).
pub fn on_air(mode: SendMode, frame: &MicFrame, muted: bool) -> bool {
    !muted
        && match mode {
            SendMode::PushToTalk => frame.pressed,
            SendMode::VoiceActivation => frame.voice,
            SendMode::AlwaysOn => true,
        }
}

// ── Pre-roll at the voice gate (1.15, T2.3) ────────────────────────────────
//
// The voice gate opens on the first frame that is loud enough AND that
// RNNoise calls speech; whatever came before it in the same onset was lost,
// at every re-opening (FA-2 F9: 4 dropouts a minute on clean speech). The
// two frames from just before the opening now go out first, in the opening
// burst, in order, each with its own sequence number. Only in voice-activated
// mode: the look-back forgets everything on every frame that is muted or in
// another mode, so nothing captured while muted, in push-to-talk or
// always-on can ride along (warm push-to-talk's capture-time gate stays the
// only rule there).

/// Frames sent from before the voice gate opened.
pub const PRE_ROLL_FRAMES: usize = 2;

/// Whether this frame may be kept for the pre-roll: voice-activated and not
/// muted, nothing else.
pub fn pre_roll_allowed(mode: SendMode, muted: bool) -> bool {
    !muted && mode == SendMode::VoiceActivation
}

/// The last [`PRE_ROLL_FRAMES`] processed frames the voice gate kept shut.
pub struct PreRoll {
    kept: Vec<Vec<f32>>,
    n: usize,
}

impl PreRoll {
    /// Frames of `frame_size` samples.
    pub fn new(frame_size: usize) -> Self {
        Self {
            kept: vec![vec![0.0; frame_size]; PRE_ROLL_FRAMES],
            n: 0,
        }
    }

    /// Once per processed frame, after the send gate ([`on_air`]), with the
    /// frame as it would be sent and our own lane's effect on it. Returns the
    /// kept frames to send BEFORE this one, oldest first: some only when the
    /// voice gate just opened in voice-activated mode, unmuted. A frame off
    /// the air is kept; a frame in any other state forgets all of them.
    ///
    /// Nor with a squelch effect (Radio and the like): our own lane renders
    /// every frame and [`CaptureChain::hold`] closes the transmission on each
    /// one the gate keeps shut, so every kept frame starts with its own
    /// squelch burst, and an opening would play three where one belongs
    /// (W4R-2). The opening frame carries the one burst, as in 1.14.
    pub fn step(
        &mut self,
        mode: SendMode,
        muted: bool,
        on_air: bool,
        fx: Effect,
        pcm: &[f32],
    ) -> &mut [Vec<f32>] {
        if !pre_roll_allowed(mode, muted) || crate::mixer::preset(fx).is_some_and(|p| p.squelch) {
            self.n = 0;
            return &mut [];
        }
        if !on_air {
            if self.n == self.kept.len() {
                self.kept.rotate_left(1);
                self.n -= 1;
            }
            self.kept[self.n].copy_from_slice(pcm);
            self.n += 1;
            return &mut [];
        }
        let n = std::mem::take(&mut self.n);
        &mut self.kept[..n]
    }

    /// The `n` frames [`PreRoll::step`] just returned (still there until the
    /// next step).
    pub fn burst(&mut self, n: usize) -> &mut [Vec<f32>] {
        &mut self.kept[..n.min(PRE_ROLL_FRAMES)]
    }

    /// Forget every kept frame.
    pub fn clear(&mut self) {
        self.n = 0;
    }

    /// Frames kept now.
    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

// ── Pause attenuation after RNNoise (1.15, T2.12) ──────────────────────────
//
// DTX is off (constant packets), so whatever RNNoise leaves in the pauses is
// coded and played, where DTX sent near-silence (wave 2 merge: background
// score -0.04..-0.08 on noisy always-on). A gentle downward expander keyed on
// RNNoise's voice probability: in a pause it glides down to FLOOR, at speech
// it is back at unity within 2.5 ms. Local DSP only; the packet size does not
// change (constant bitrate).

/// How far a pause is turned down (-10 dB).
const PAUSE_FLOOR: f32 = 0.316;
/// RNNoise's probability at or above which a frame counts as voice here
/// (lower than the gate's bar: a soft onset is never turned down).
const PAUSE_VOICE_P: f32 = 0.2;
/// A frame this much over the tracked noise floor counts as voice whatever
/// RNNoise says (an onset RNNoise is still unsure of), in dB.
const PAUSE_OVER_FLOOR_DB: f32 = 10.0;
/// Frames of no voice before the gain starts down (200 ms: a word end and
/// the gaps between words keep their tail).
const PAUSE_HOLD_FRAMES: u32 = 10;
/// The gain's fall per frame once it moves (about 0.75 dB per 20 ms: about
/// 270 ms to the floor).
const PAUSE_RELEASE: f32 = 0.917;
/// Samples over which the gain comes back up at speech (2.5 ms).
const PAUSE_ATTACK: usize = 120;
/// The noise floor's rise per frame (dB): it falls to any quieter frame at
/// once and climbs 5 dB a second, so it finds a room's noise in seconds
/// after silence and rides only a little up during a phrase.
const FLOOR_RISE_DB: f32 = 0.1;

struct PauseExpander {
    gain: f32,
    quiet: u32,
    floor_db: f32,
}

impl Default for PauseExpander {
    fn default() -> Self {
        Self {
            gain: 1.0,
            quiet: 0,
            floor_db: -96.0,
        }
    }
}

impl PauseExpander {
    /// `p` is RNNoise's probability (None: noise suppression off, nothing
    /// to key on, the frame passes); `level_db` the frame's level.
    fn process(&mut self, pcm: &mut [f32], p: Option<f32>, level_db: f32) {
        let Some(p) = p else {
            self.gain = 1.0;
            self.quiet = 0;
            return;
        };
        if level_db < self.floor_db {
            self.floor_db = level_db;
        } else {
            self.floor_db += FLOOR_RISE_DB;
        }
        let voice = p >= PAUSE_VOICE_P || level_db >= self.floor_db + PAUSE_OVER_FLOOR_DB;
        let from = self.gain;
        let to = if voice {
            self.quiet = 0;
            1.0
        } else {
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet > PAUSE_HOLD_FRAMES {
                (from * PAUSE_RELEASE).max(PAUSE_FLOOR)
            } else {
                from
            }
        };
        self.gain = to;
        if from == 1.0 && to == 1.0 {
            return;
        }
        let n = pcm.len();
        let ramp = if to > from { PAUSE_ATTACK.min(n) } else { n };
        for (i, s) in pcm.iter_mut().enumerate() {
            let g = if i >= ramp {
                to
            } else {
                from + (to - from) * (i + 1) as f32 / ramp as f32
            };
            *s *= g;
        }
    }
}

// ── Push-to-talk on the capture clock (1.15, T2.4) ─────────────────────────
//
// Push-to-talk used to open the microphone and build a fresh chain at every
// press (FA-2 F10): the first syllable went into the device's opening, the
// noise suppressor and the echo canceller started cold each time. Now the
// chain stays open in a voice channel, and what goes out is decided by when
// each sample was CAPTURED, not when it was processed:
// - a sample goes out only if it was captured after the press came in (plus
//   `KEY_MARGIN`) and before the release came in (minus `KEY_MARGIN`);
// - the chain's own spread is respected: its output opens `PRESS_SETTLE`
//   after the press's aligned point and fades in over `GATE_RAMP`, so the
//   speech band of what was said before the press does not ride along;
// - after the release the chain is fed zeros in place of what was captured
//   later, until the audio captured before it is out (about two frames):
//   only then the end of the transmission.

/// The rate every index here counts at (the capture ring is 48 kHz mono).
pub const RATE: u32 = 48_000;

/// How far the gate trusts the device's capture times: a press counts from
/// this much after it came in, a release from this much before it.
pub const KEY_MARGIN: Duration = Duration::from_millis(5);

/// Output samples, after the press's aligned point, that stay shut: the
/// warm chain's own spread (RNNoise's 10 ms window) still carries audio
/// from before the press there (5 ms after a hard cut of speech at
/// -13 dBFS it is down to -54 dBFS; tests/ptt_privacy.rs).
pub const PRESS_SETTLE: i64 = 240;

/// The fade in after the settle, and out after the release (5 ms).
pub const GATE_RAMP: i64 = 240;

/// How long the chain holds audio back, in samples: what goes in at index
/// `i` comes out at `i + delay` (measured: tests/ptt_privacy.rs).
pub const RNNOISE_DELAY: i64 = 480;
/// The echo canceller's part of it (the APM at 48 kHz: its three-band
/// filter bank and AEC3's blocks).
pub const APM_DELAY: i64 = 589;

/// When the device captured the samples of one callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureStamp {
    /// The first sample's index in the ring (48 kHz, from the stream's start).
    pub index: u64,
    pub len: u32,
    /// When that first sample was captured.
    pub at: Instant,
}

impl CaptureStamp {
    fn end(&self) -> u64 {
        self.index + self.len as u64
    }
}

const STAMP_RING: usize = 4096;
/// About ten seconds of callbacks: a key edge is resolved within a frame.
const STAMPS_KEPT: usize = 1024;

/// The capture callback's half: one stamp per callback, after its samples
/// went into the ring.
pub struct StampWriter {
    prod: ringbuf::HeapProd<CaptureStamp>,
    next: u64,
}

/// The capture thread's half.
pub struct StampReader {
    cons: ringbuf::HeapCons<CaptureStamp>,
    seen: VecDeque<CaptureStamp>,
    /// Every ring sample before this index has a stamp.
    covered: u64,
}

/// A stamp channel for one capture stream (indices count from its start).
pub fn capture_stamps() -> (StampWriter, StampReader) {
    let (prod, cons) = ringbuf::HeapRb::new(STAMP_RING).split();
    (
        StampWriter { prod, next: 0 },
        StampReader {
            cons,
            seen: VecDeque::new(),
            covered: 0,
        },
    )
}

impl StampWriter {
    /// `len` samples captured from `at` on just went into the ring.
    pub fn stamp(&mut self, at: Instant, len: usize) {
        if len == 0 {
            return;
        }
        let _ = self.prod.try_push(CaptureStamp {
            index: self.next,
            len: len as u32,
            at,
        });
        self.next += len as u64;
    }
}

impl StampReader {
    /// Take the new stamps. Call it after reading the samples: a sample read
    /// before its stamp counts as captured at an unknown time.
    pub fn update(&mut self) {
        while let Some(s) = self.cons.try_pop() {
            self.covered = self.covered.max(s.end());
            self.seen.push_back(s);
        }
        while self.seen.len() > STAMPS_KEPT {
            self.seen.pop_front();
        }
    }

    /// The index of the first sample captured at or after `t`, if a sample
    /// that late has a stamp yet.
    pub fn first_at_or_after(&self, t: Instant) -> Option<u64> {
        self.seen.iter().find_map(|s| {
            if s.at >= t {
                return Some(s.index);
            }
            let into = t.duration_since(s.at).as_nanos() * RATE as u128;
            let k = into.div_ceil(1_000_000_000) as u64;
            (k < s.len as u64).then(|| s.index + k)
        })
    }

    /// Every sample before this index has a stamp.
    pub fn covered(&self) -> u64 {
        self.covered
    }
}

/// One push-to-talk edge, stamped when it came in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEdge {
    pub down: bool,
    pub at: Instant,
}

struct KeyState {
    held: bool,
    edges: VecDeque<KeyEdge>,
    /// The capture that reads the edges now ([`KeyLog::begin_reader`]).
    reader: u64,
}

const KEY_EDGES_KEPT: usize = 64;

/// The push-to-talk key as the capture thread learns it. Each edge is
/// stamped under the lock, so a capture thread that read samples and then
/// found no edge here read nothing captured after that edge.
pub struct KeyLog {
    inner: Mutex<KeyState>,
}

impl Default for KeyLog {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyLog {
    pub const fn new() -> Self {
        Self {
            inner: Mutex::new(KeyState {
                held: false,
                edges: VecDeque::new(),
                reader: 0,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, KeyState> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The key went down (or up) now. Repeats of the same state are no edge.
    pub fn set(&self, down: bool) {
        let mut s = self.state();
        if s.held != down {
            let at = Instant::now();
            s.held = down;
            s.edges.push_back(KeyEdge { down, at });
            while s.edges.len() > KEY_EDGES_KEPT {
                s.edges.pop_front();
            }
        }
    }

    /// An edge at a given time (the voice bench's virtual clock).
    pub fn set_at(&self, down: bool, at: Instant) {
        let mut s = self.state();
        if s.held != down {
            s.held = down;
            s.edges.push_back(KeyEdge { down, at });
        }
    }

    pub fn held(&self) -> bool {
        self.state().held
    }

    /// A capture starts: whether the key is down now. Older edges are done.
    pub fn begin(&self) -> bool {
        self.begin_reader().0
    }

    /// A capture starts: whether the key is down now, and its ticket for
    /// [`KeyLog::take_for`]. Older edges are done, and a capture that began
    /// before this one gets no edge from now on. So two captures alive at
    /// once (one outlived its stop's 2 s wait) never split the edges, where
    /// one could take a press and the other its release and stay on air
    /// (1.15.0 warm push-to-talk review F2).
    pub fn begin_reader(&self) -> (bool, u64) {
        let mut s = self.state();
        s.edges.clear();
        s.reader = s.reader.wrapping_add(1);
        (s.held, s.reader)
    }

    /// The edges since the last call. Call it after reading the samples.
    pub fn take(&self, into: &mut Vec<KeyEdge>) {
        into.extend(self.state().edges.drain(..));
    }

    /// [`KeyLog::take`] for the capture holding `ticket`. False, with
    /// nothing taken, once a newer capture began: the caller must stop
    /// sending and end.
    #[must_use]
    pub fn take_for(&self, ticket: u64, into: &mut Vec<KeyEdge>) -> bool {
        let mut s = self.state();
        if s.reader != ticket {
            return false;
        }
        into.extend(s.edges.drain(..));
        true
    }
}

/// One press, in the capture stream's sample indices once resolved.
#[derive(Clone, Copy, Debug)]
struct Press {
    /// When it came in; None: held when this stream started.
    down: Option<Instant>,
    up: Option<Instant>,
    /// The first sample captured after the press (`down + KEY_MARGIN`).
    open: Option<i64>,
    /// The first sample captured after the release (`up - KEY_MARGIN`).
    close: Option<i64>,
}

/// What [`PttGate::plan`] decided for one frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatePlan {
    /// Input samples (frame-relative) replaced by zeros before the chain:
    /// captured after a release while its last audio is still coming out.
    pub zero: Range<usize>,
    /// Some output sample of this frame goes out.
    pub any: bool,
}

/// The push-to-talk gate of one capture stream: which captured samples go
/// out (module notes above). The app's capture thread and the voice bench
/// drive the same one.
pub struct PttGate {
    presses: VecDeque<Press>,
    gain: Vec<f32>,
}

impl PttGate {
    /// `held`: the key was already down when this stream started (all of
    /// it was captured after the press).
    pub fn new(held: bool) -> Self {
        let mut g = Self {
            presses: VecDeque::new(),
            gain: Vec::new(),
        };
        if held {
            g.presses.push_back(Press {
                down: None,
                up: None,
                open: Some(0),
                close: None,
            });
        }
        g
    }

    /// A key edge (from [`KeyLog::take`]).
    pub fn edge(&mut self, e: KeyEdge) {
        let held = self.held();
        if e.down && !held {
            self.presses.push_back(Press {
                down: Some(e.at),
                up: None,
                open: None,
                close: None,
            });
        } else if !e.down && held {
            if let Some(p) = self.presses.back_mut() {
                p.up = Some(e.at);
            }
        }
    }

    /// The key is down (the last press has no release yet).
    pub fn held(&self) -> bool {
        self.presses.back().is_some_and(|p| p.up.is_none())
    }

    /// Nothing to send and nothing still to flush.
    pub fn idle(&self) -> bool {
        self.presses.is_empty()
    }

    /// A new stream (a rebuilt or changed microphone): its samples count from
    /// 0 again. A key held across it opens at the new stream's first sample;
    /// nothing captured on the old one goes out any more.
    pub fn restart(&mut self) {
        let held = self.held();
        *self = Self::new(held);
    }

    /// The output gain of this frame's samples (after [`PttGate::plan`]).
    pub fn gain(&self) -> &[f32] {
        &self.gain
    }

    fn resolve(&mut self, stamps: &StampReader) {
        for p in &mut self.presses {
            if p.open.is_none() {
                if let Some(d) = p.down {
                    p.open = stamps.first_at_or_after(d + KEY_MARGIN).map(|i| i as i64);
                }
            }
            if let (None, Some(u)) = (p.close, p.up) {
                let t = u.checked_sub(KEY_MARGIN).unwrap_or(u);
                p.close = stamps.first_at_or_after(t).map(|i| i as i64);
            }
        }
    }

    /// Plan the frame of input samples `start..start + len`, whose chain
    /// output is aligned `delay` samples earlier: which input to zero before
    /// the chain, and the gain of each output sample ([`PttGate::gain`]).
    /// Takes the new stamps first ([`StampReader::update`]).
    pub fn plan(
        &mut self,
        stamps: &mut StampReader,
        start: u64,
        len: usize,
        delay: i64,
    ) -> GatePlan {
        stamps.update();
        self.resolve(stamps);
        let start = start as i64;
        let end = start + len as i64;
        // A press is done once its fade-out has come out of the chain
        while let Some(p) = self.presses.front() {
            match p.close {
                Some(c) if start > c + GATE_RAMP + delay => {
                    self.presses.pop_front();
                }
                _ => break,
            }
        }
        // Every sample read so far has a stamp unless its callback is still
        // under way. A release no stamp reaches yet ends, for now, where the
        // stamps end: each stamped sample is before it, the others are not
        // known to be.
        let covered = stamps.covered() as i64;
        let close = |p: &Press| p.close.or(p.up.map(|_| covered));
        // Released, and its last audio still on its way out: what was
        // captured after the release goes in as zeros, up to the next press
        let mut zero = len..len;
        for (i, p) in self.presses.iter().enumerate() {
            let Some(c) = close(p) else { continue };
            let next = self
                .presses
                .get(i + 1)
                .map_or(i64::MAX, |n| n.open.unwrap_or(i64::MAX));
            let (from, to) = (c.max(start), next.min(end));
            if from < to {
                let r = (from - start) as usize..(to - start) as usize;
                zero = if zero.is_empty() {
                    r
                } else {
                    zero.start.min(r.start)..zero.end.max(r.end)
                };
            }
        }
        self.gain.clear();
        self.gain.resize(len, 0.0);
        let mut any = false;
        for p in &self.presses {
            let Some(open) = p.open else { continue };
            let from = open + PRESS_SETTLE;
            let close = close(p);
            for (i, g) in self.gain.iter_mut().enumerate() {
                let a = start + i as i64 - delay;
                if a < from {
                    continue;
                }
                let mut v = ((a - from + 1) as f32 / GATE_RAMP as f32).min(1.0);
                if let Some(c) = close {
                    if a >= c + GATE_RAMP {
                        continue;
                    }
                    if a >= c {
                        v = v.min((c + GATE_RAMP - a) as f32 / GATE_RAMP as f32);
                    }
                }
                if v > *g {
                    *g = v;
                    any = true;
                }
            }
        }
        GatePlan { zero, any }
    }
}

/// Collects whole frames out of the capture ring.
pub struct FrameAssembler {
    pcm: Vec<f32>,
    filled: usize,
}

impl FrameAssembler {
    /// Frames of `frame_size` samples (the encoder's: 960 at 48 kHz).
    pub fn new(frame_size: usize) -> Self {
        Self {
            pcm: vec![0.0; frame_size],
            filled: 0,
        }
    }

    /// Read into the remaining part of the frame; true once it is whole.
    pub fn fill(&mut self, ring: &mut impl Consumer<Item = f32>) -> bool {
        let read = ring.pop_slice(&mut self.pcm[self.filled..]);
        self.filled += read;
        self.filled >= self.pcm.len()
    }

    /// The frame (whole once [`FrameAssembler::fill`] said so).
    pub fn frame_mut(&mut self) -> &mut [f32] {
        &mut self.pcm
    }

    /// Start the next frame from empty.
    pub fn clear(&mut self) {
        self.filled = 0;
    }
}

/// The per-frame DSP and the encoder of one capture session.
pub struct CaptureChain<E: FrameEncoder = Encoder> {
    /// The speakers' echo, taken out first (desktop; Android's own
    /// voice-communication preset cancels it there).
    #[cfg(not(target_os = "android"))]
    echo: Option<(
        crate::echo::EchoCanceller,
        std::sync::Arc<crate::echo::EchoReference>,
    )>,
    denoiser: Denoiser,
    /// The input gain last applied (it ramps from here to the next one).
    gain: f32,
    /// Takes the peaks an input gain over 1 makes, before anything clamps
    /// them (sonora and our own lane clamp at full scale).
    gain_limiter: Limiter,
    /// AGC2's adaptive gain behind RNNoise (desktop; Android's platform
    /// preset has its own).
    #[cfg(not(target_os = "android"))]
    auto_gain: Option<crate::echo::AutoGain>,
    pause: PauseExpander,
    vad: VoiceActivityDetector,
    /// Our own microphone's lane: the same chain, in the same order, that
    /// renders somebody else's voice on the way in.
    lane: SourceChain,
    limiter: Limiter,
    encoder: E,
}

impl<E: FrameEncoder> CaptureChain<E> {
    /// A chain without an echo canceller (add one with
    /// [`CaptureChain::with_echo`] on desktop). `vad_threshold_db` is the
    /// detector's starting threshold; [`MicControls`] updates it per frame.
    pub fn new(encoder: E, vad_threshold_db: f32) -> Self {
        Self {
            #[cfg(not(target_os = "android"))]
            echo: None,
            denoiser: Denoiser::new(),
            gain: 1.0,
            gain_limiter: Limiter::default(),
            #[cfg(not(target_os = "android"))]
            auto_gain: Some(crate::echo::AutoGain::new()),
            pause: PauseExpander::default(),
            vad: VoiceActivityDetector::new(vad_threshold_db, VAD_HOLD_MS, VAD_FRAME_MS),
            lane: SourceChain::default(),
            limiter: Limiter::default(),
            encoder,
        }
    }

    /// Cancel the speakers' echo first, fed with what the mixer plays
    /// (`reference`).
    #[cfg(not(target_os = "android"))]
    pub fn with_echo(mut self, reference: std::sync::Arc<crate::echo::EchoReference>) -> Self {
        self.echo = Some((crate::echo::EchoCanceller::new(), reference));
        self
    }

    /// Without the automatic gain (the bench's what-if; the app always runs
    /// it on desktop).
    #[cfg_attr(target_os = "android", allow(unused_mut))] // Android has no automatic gain
    pub fn without_auto_gain(mut self) -> Self {
        #[cfg(not(target_os = "android"))]
        {
            self.auto_gain = None;
        }
        self
    }

    /// The microphone was rebuilt (a device error that recovered): what
    /// the reference queued meanwhile was never heard by this microphone,
    /// and the canceller's echo path is stale. Both start afresh, as at a
    /// capture start (FA-2 F4). Nothing else in the chain changes.
    pub fn restart_echo(&mut self) {
        #[cfg(not(target_os = "android"))]
        if let Some((_, reference)) = self.echo.as_ref() {
            // The canceller sees the new generation on its next frame
            reference.clear();
        }
    }

    /// How many samples the chain holds audio back: what goes in at index
    /// `i` comes out at `i + delay()`. Counted with noise suppression on
    /// (RNNoise's 10 ms): with it off the audio comes out earlier, which
    /// only makes the push-to-talk gate open later and close earlier on it.
    pub fn delay(&self) -> i64 {
        #[cfg(not(target_os = "android"))]
        if self.echo.is_some() {
            return APM_DELAY + RNNOISE_DELAY;
        }
        RNNOISE_DELAY
    }

    /// One microphone frame, in place, up to the send gate: the echo out,
    /// noise suppression, the voice detector and the meter, then our own lane.
    pub fn process(&mut self, pcm: &mut [f32], controls: &mut impl MicControls) -> MicFrame {
        let voice = self.front(pcm, controls);
        let fx = self.own_lane(pcm, controls);
        MicFrame {
            voice,
            fx,
            pressed: false,
        }
    }

    /// [`CaptureChain::process`] on a push-to-talk chain that stays open
    /// between presses. `start` is the index of the frame's first sample in
    /// the capture stream (frames counted from the stream's start). The
    /// gate's plan first replaces what was captured after a release by zeros
    /// (while that press's last audio is still coming out), then gates the
    /// chain's output sample by sample BEFORE our own lane, so its reverb
    /// never holds audio from before a press. The meter and the voice
    /// detector see the microphone as it is.
    ///
    /// Read the frame's samples first, then the key edges, then call this:
    /// that order is what makes a missing edge or stamp mean "captured
    /// before it".
    pub fn process_gated(
        &mut self,
        pcm: &mut [f32],
        controls: &mut impl MicControls,
        gate: &mut PttGate,
        stamps: &mut StampReader,
        start: u64,
    ) -> MicFrame {
        let plan = gate.plan(stamps, start, pcm.len(), self.delay());
        pcm[plan.zero].fill(0.0);
        let voice = self.front(pcm, controls);
        if plan.any {
            for (s, g) in pcm.iter_mut().zip(gate.gain()) {
                *s *= g;
            }
        } else {
            pcm.fill(0.0);
        }
        let fx = self.own_lane(pcm, controls);
        MicFrame {
            voice,
            fx,
            pressed: plan.any,
        }
    }

    /// The echo out, the input gain, noise suppression, the automatic gain,
    /// the voice detector and the meter, then the pause attenuation.
    fn front(&mut self, pcm: &mut [f32], controls: &mut impl MicControls) -> bool {
        // The speakers' echo out first: RNNoise is non-linear, and after it
        // the echo is no longer the reference passed through a room. The
        // canceller sees the microphone as it is (sonora clamps at full
        // scale, so a gain in front of it clipped there, FA-2 F8)
        #[cfg(not(target_os = "android"))]
        if let Some((echo, reference)) = self.echo.as_mut() {
            echo.process(reference, pcm);
        }
        controls.after_echo(pcm);

        // The input gain, ramped across the frame from the last one (a step
        // clicks, op F8), and the limiter for its peaks: RNNoise sees the
        // same level as when the gain sat in the capture callback
        let to = controls.input_gain().clamp(0.0, 8.0);
        let from = std::mem::replace(&mut self.gain, to);
        if from != 1.0 || to != 1.0 {
            let n = pcm.len() as f32;
            for (i, s) in pcm.iter_mut().enumerate() {
                *s *= from + (to - from) * (i + 1) as f32 / n;
            }
        }
        // On every frame, at unity too: a limiter skipped while it still
        // releases (the slider just back at 100 %) steps the level up by
        // the whole reduction between two samples, a click (W4R-1). Under
        // its ceiling it multiplies by exactly 1.0
        self.gain_limiter.process(pcm, 1);

        // Apply noise suppression before VAD and encoding
        self.denoiser.set_enabled(controls.noise_suppression());
        let voice = self.denoiser.process(pcm);
        controls.voice_probability(voice);

        // The automatic gain, behind RNNoise so it never changes what
        // RNNoise decides (T2.5)
        #[cfg(not(target_os = "android"))]
        if let Some(agc) = self.auto_gain.as_mut() {
            agc.process(pcm);
        }

        // Update VAD threshold from shared state (user may adjust in real-time)
        let threshold = controls.vad_threshold_db();
        self.vad.set_threshold_db(threshold);

        // Run VAD to compute audio level (always, for the UI meter)
        let voice_detected = self.vad.process(pcm, voice);
        let level = self.vad.current_level_db();
        controls.level(level);

        // Pauses turned down after the gate and the meter judged the frame,
        // so neither changes (T2.12)
        self.pause.process(pcm, voice, level);
        voice_detected
    }

    /// Our own lane, on every frame.
    fn own_lane(&mut self, pcm: &mut [f32], controls: &mut impl MicControls) -> Effect {
        // Our own lane, applied here and nowhere else.
        //
        // Below the VAD and the meter: a radio's hiss and its squelch
        // burst sit at or above the default threshold of −40 dB, so a
        // gate that heard them would latch open and transmit forever.
        //
        // Above the on-air gate, and unconditional: the filters and the
        // reverb tail have to keep advancing through silence, exactly as
        // the denoiser does, or the first frame after a pause steps them
        // and clicks. With nothing switched on the chain is bit-exact, so
        // this costs nothing.
        let packed = controls.sender_lane();
        let fx = Effect::from_u8((packed & 0xff) as u8);
        let muffle = ((packed >> 8) & 0xff) as u8;
        self.lane.render_mono(
            pcm,
            fx,
            if muffle > 0 {
                crate::spatial::muffle_lp_a(muffle)
            } else {
                1.0
            },
            ((packed >> 24) & 0xff) as u8,
            ((packed >> 16) & 0xff) as u8,
        );
        fx
    }

    /// The frame is not going out: close the transmission so the next one
    /// opens its squelch again. The empty buffer takes the mixer's documented
    /// "drop the burst rather than owe it" path: `talking` clears, nothing is
    /// written, and the filters keep their state.
    pub fn hold(&mut self, fx: Effect) {
        self.lane.stop(&mut [], fx, true, 0, 0);
    }

    /// The limit before the encoder: the input gain is not clamped any more
    /// (it would square the peaks before RNNoise, H3-09), so it is here, last.
    pub fn limit(&mut self, pcm: &mut [f32]) {
        self.limiter.process(pcm, 1);
    }

    /// Encode one frame that is going out.
    pub fn encode(&mut self, pcm: &[f32]) -> anyhow::Result<Vec<u8>> {
        self.encoder.encode(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::traits::{Producer, Split};

    struct Fixed {
        levels: Vec<f32>,
    }
    impl MicControls for Fixed {
        fn noise_suppression(&self) -> bool {
            true
        }
        fn vad_threshold_db(&self) -> f32 {
            -40.0
        }
        fn sender_lane(&self) -> u32 {
            0
        }
        fn level(&mut self, db: f32) {
            self.levels.push(db);
        }
    }

    /// Frames come out whole, from however the ring was filled.
    #[test]
    fn the_assembler_waits_for_a_whole_frame() {
        let (mut prod, mut cons) = ringbuf::HeapRb::<f32>::new(4096).split();
        let mut a = FrameAssembler::new(960);
        prod.push_slice(&[0.1; 500]);
        assert!(!a.fill(&mut cons));
        prod.push_slice(&[0.2; 500]);
        assert!(a.fill(&mut cons));
        assert_eq!(a.frame_mut()[499], 0.1);
        assert_eq!(a.frame_mut()[500], 0.2);
        a.clear();
        // 40 samples were left over for the next frame
        assert!(!a.fill(&mut cons));
        assert_eq!(a.frame_mut()[0], 0.2);
    }

    /// Silence: the meter hears it every frame, the detector stays shut, and
    /// an encoded frame is a valid packet.
    #[test]
    fn silence_is_metered_not_detected() {
        let mut chain = CaptureChain::new(Encoder::new().unwrap(), -40.0);
        let mut c = Fixed { levels: Vec::new() };
        let mut pcm = vec![0.0f32; 960];
        for _ in 0..5 {
            let f = chain.process(&mut pcm, &mut c);
            assert!(!f.voice);
            assert_eq!(f.fx, Effect::None);
            chain.hold(f.fx);
        }
        assert_eq!(c.levels.len(), 5);
        chain.limit(&mut pcm);
        assert!(!chain.encode(&pcm).unwrap().is_empty());
    }

    /// Counts what reaches the encoder.
    struct Counting(std::rc::Rc<std::cell::Cell<u32>>);
    impl FrameEncoder for Counting {
        fn encode(&mut self, _pcm: &[f32]) -> anyhow::Result<Vec<u8>> {
            self.0.set(self.0.get() + 1);
            Ok(vec![0xf8])
        }
    }

    /// Mic privacy (1.14, settled), the chain's half of it: no step but
    /// [`CaptureChain::encode`] reaches the encoder, whatever the echo side
    /// does meanwhile (a far end that plays, a reference cleared by a new
    /// output device, a microphone rebuilt mid-call), so the send gate
    /// ([`on_air`], tested below; the push-to-talk gate in
    /// tests/ptt_privacy.rs) has nothing to override.
    #[test]
    fn only_encode_reaches_the_encoder() {
        let encoded = std::rc::Rc::new(std::cell::Cell::new(0));
        let chain = CaptureChain::new(Counting(encoded.clone()), -40.0);
        #[cfg(not(target_os = "android"))]
        let reference = std::sync::Arc::new(crate::echo::EchoReference::default());
        #[cfg(not(target_os = "android"))]
        let chain = chain.with_echo(reference.clone());
        let mut chain = chain;
        let mut c = Fixed { levels: Vec::new() };
        // Loud speech-like input and a loud far end
        let mut pcm = vec![0.0f32; 960];
        for k in 0..150 {
            #[cfg(not(target_os = "android"))]
            {
                let far: Vec<f32> = (0..1920)
                    .map(|i| ((i + k) as f32 * 0.07).sin() * 0.5)
                    .collect();
                reference.push_stereo(&far);
                if k == 50 {
                    reference.clear(); // a new output device
                }
                if k == 100 {
                    chain.restart_echo(); // the microphone rebuilt
                }
            }
            for (i, s) in pcm.iter_mut().enumerate() {
                *s = ((i + 960 * k) as f32 * 0.03).sin() * 0.6;
            }
            // off the air, as the app runs it: process, then hold; and the
            // limiter, which the app runs on the air only, sends nothing
            // either
            let f = chain.process(&mut pcm, &mut c);
            chain.hold(f.fx);
            chain.limit(&mut pcm);
        }
        assert_eq!(encoded.get(), 0, "processing or holding a frame encoded it");
        assert_eq!(c.levels.len(), 150, "the meter still ran");
        // on the air: one encode, one packet
        let f = chain.process(&mut pcm, &mut c);
        assert_eq!(f.fx, Effect::None);
        chain.limit(&mut pcm);
        chain.encode(&pcm).unwrap();
        assert_eq!(encoded.get(), 1);
    }

    /// The send gate of every mode, and mute over all of them (review R3 of
    /// the echo track: the gate used to sit inline in network.rs, untested).
    #[test]
    fn mute_wins_over_every_mode() {
        let frame = |voice, pressed| MicFrame {
            voice,
            fx: Effect::None,
            pressed,
        };
        for mode in [
            SendMode::PushToTalk,
            SendMode::VoiceActivation,
            SendMode::AlwaysOn,
        ] {
            for (v, p) in [(false, false), (true, false), (false, true), (true, true)] {
                assert!(!on_air(mode, &frame(v, p), true), "{mode:?} muted");
            }
        }
        // push-to-talk sends what its gate let through, the voice detector
        // does not open it; voice activation the other way round
        assert!(!on_air(SendMode::PushToTalk, &frame(true, false), false));
        assert!(on_air(SendMode::PushToTalk, &frame(false, true), false));
        assert!(on_air(
            SendMode::VoiceActivation,
            &frame(true, false),
            false
        ));
        assert!(!on_air(
            SendMode::VoiceActivation,
            &frame(false, true),
            false
        ));
        assert!(on_air(SendMode::AlwaysOn, &frame(false, false), false));
    }

    fn stamped(t0: Instant, callbacks: &[(u64, u32, f64)]) -> StampReader {
        let (mut w, mut r) = capture_stamps();
        for &(index, len, at) in callbacks {
            w.next = index;
            w.stamp(t0 + Duration::from_secs_f64(at), len as usize);
        }
        r.update();
        r
    }

    /// A time maps to the first sample captured at or after it, inside a
    /// callback by the rate, in a gap (lost samples) to the next callback's
    /// first; past every stamp to nothing yet.
    #[test]
    fn stamps_map_a_time_to_the_first_sample_after_it() {
        let t0 = Instant::now();
        // 480 samples at 0 s, then 480 more at 10 ms, then a 5 ms gap
        let r = stamped(t0, &[(0, 480, 0.0), (480, 480, 0.010), (960, 480, 0.025)]);
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        assert_eq!(r.first_at_or_after(at(0.0)), Some(0));
        assert_eq!(r.first_at_or_after(at(0.001)), Some(48));
        assert_eq!(
            r.first_at_or_after(at(0.001) + Duration::from_nanos(1)),
            Some(49)
        );
        assert_eq!(r.first_at_or_after(at(0.0105)), Some(504));
        // in the gap: the next callback's first sample
        assert_eq!(r.first_at_or_after(at(0.021)), Some(960));
        assert_eq!(r.first_at_or_after(at(0.0349)), Some(960 + 476));
        assert_eq!(r.first_at_or_after(at(0.036)), None);
        assert_eq!(r.covered(), 1440);
    }

    /// The gate opens `KEY_MARGIN` after the press and closes that much
    /// before the release, on the chain's output after its delay, the
    /// settle and the ramps; with no stamp past the press nothing opens.
    #[test]
    fn the_gate_opens_after_the_press_and_closes_before_the_release() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        // one second of stamps, 10 ms callbacks
        let cbs: Vec<(u64, u32, f64)> = (0..100).map(|k| (k * 480, 480, k as f64 * 0.01)).collect();
        let mut r = stamped(t0, &cbs);
        let mut g = PttGate::new(false);
        g.edge(KeyEdge {
            down: true,
            at: at(0.2),
        });
        g.edge(KeyEdge {
            down: false,
            at: at(0.5),
        });
        let delay = 100;
        let margin = (KEY_MARGIN.as_secs_f64() * RATE as f64) as i64;
        let open = 9600 + margin; // 0.2 s
        let close = 24000 - margin; // 0.5 s
        let mut out = Vec::new();
        let mut zeroed = Vec::new();
        for f in 0..50u64 {
            let plan = g.plan(&mut r, f * 960, 960, delay);
            out.extend_from_slice(g.gain());
            zeroed.extend(
                (f * 960) as i64 + plan.zero.start as i64..(f * 960) as i64 + plan.zero.end as i64,
            );
        }
        let first = out.iter().position(|&v| v > 0.0).unwrap() as i64;
        let last = out.iter().rposition(|&v| v > 0.0).unwrap() as i64;
        assert_eq!(first, open + PRESS_SETTLE + delay);
        assert_eq!(last, close + GATE_RAMP - 1 + delay);
        let full = out.iter().position(|&v| v == 1.0).unwrap() as i64;
        assert_eq!(full, first + GATE_RAMP - 1);
        // zeros go in from the release until its fade has come out
        assert_eq!(*zeroed.first().unwrap(), close);
        assert!(*zeroed.last().unwrap() >= close + GATE_RAMP + delay);
        assert!(*zeroed.last().unwrap() < close + GATE_RAMP + delay + 960);
        assert!(g.idle());

        // a press with no stamp after it yet: nothing opens
        let mut r = stamped(t0, &cbs[..10]);
        let mut g = PttGate::new(false);
        g.edge(KeyEdge {
            down: true,
            at: at(0.0995),
        });
        let plan = g.plan(&mut r, 3840, 960, 0);
        assert!(!plan.any && g.gain().iter().all(|&v| v == 0.0));
        assert!(g.held());
    }

    /// A release no stamp reaches yet ends, for now, where the stamps end:
    /// a sample without a stamp may be after it, so it is zeroed and not
    /// sent.
    #[test]
    fn a_release_beyond_the_stamps_ends_where_they_end() {
        let t0 = Instant::now();
        let cbs: Vec<(u64, u32, f64)> = (0..10).map(|k| (k * 480, 480, k as f64 * 0.01)).collect();
        let mut r = stamped(t0, &cbs);
        let mut g = PttGate::new(true); // held from the stream's start
        g.edge(KeyEdge {
            down: false,
            at: t0 + Duration::from_millis(500),
        });
        // samples 4800.. have no stamp (their callback is under way): they
        // go in as zeros, and only the fade-out of what came before them
        // (on those zeros) goes out
        let plan = g.plan(&mut r, 4320, 960, 0);
        assert_eq!(plan.zero, 480..960);
        assert!(g.gain()[..480].iter().all(|&v| v == 1.0));
        assert!(g.gain()[480..720].windows(2).all(|w| w[1] < w[0]));
        assert!(g.gain()[720..].iter().all(|&v| v == 0.0));
    }

    /// A rebuilt stream counts from 0: a key held across it opens at its
    /// first sample, a released one does not reopen.
    #[test]
    fn a_new_stream_keeps_only_a_held_key() {
        let t0 = Instant::now();
        let mut g = PttGate::new(false);
        g.edge(KeyEdge { down: true, at: t0 });
        g.restart();
        assert!(g.held());
        let mut r = stamped(t0, &[(0, 960, 1.0)]);
        let plan = g.plan(&mut r, 0, 960, 0);
        assert!(plan.any);
        assert_eq!(
            g.gain().iter().position(|&v| v > 0.0),
            Some(PRESS_SETTLE as usize)
        );
        g.edge(KeyEdge {
            down: false,
            at: t0 + Duration::from_secs(2),
        });
        g.restart();
        assert!(!g.held() && g.idle());
    }

    /// The key log stamps edges once per change and hands them over once.
    #[test]
    fn the_key_log_keeps_edges_not_repeats() {
        let k = KeyLog::new();
        k.set(true);
        k.set(true); // a held key's repeat
        k.set(false);
        let mut e = Vec::new();
        k.take(&mut e);
        assert_eq!(e.iter().map(|e| e.down).collect::<Vec<_>>(), [true, false]);
        assert!(e[0].at <= e[1].at);
        k.take(&mut e);
        assert_eq!(e.len(), 2);
        k.set(true);
        assert!(k.begin(), "held when a capture starts");
        k.take(&mut e);
        assert_eq!(e.len(), 2, "begin drops what came before");
    }

    /// Two captures alive at once never split the key's edges: once a newer
    /// one began, the older one gets nothing and is told to end, so it can
    /// never hold a press whose release went to the other (review F2).
    #[test]
    fn an_older_capture_gets_no_edge_once_a_newer_one_began() {
        let k = KeyLog::new();
        let (_, old) = k.begin_reader();
        k.set(true);
        let mut e = Vec::new();
        assert!(k.take_for(old, &mut e));
        assert_eq!(e.len(), 1, "the press reaches the only capture");
        // A new capture starts while the old one is still alive (blocked)
        let (held, new) = k.begin_reader();
        assert!(held);
        k.set(false);
        let mut old_e = Vec::new();
        assert!(!k.take_for(old, &mut old_e), "the old capture must end");
        assert!(
            old_e.is_empty(),
            "the release must not go to the old capture"
        );
        let mut new_e = Vec::new();
        assert!(k.take_for(new, &mut new_e));
        assert_eq!(
            new_e.iter().map(|e| e.down).collect::<Vec<_>>(),
            [false],
            "the new capture sees the release"
        );
    }

    /// Mic privacy (T2.3): the pre-roll sends kept frames only at a voice
    /// gate's opening in voice-activated mode, unmuted; a muted frame or a
    /// frame in any other mode forgets everything kept before it, so
    /// nothing captured while muted, in push-to-talk or always-on rides
    /// along with a later opening.
    #[test]
    fn the_pre_roll_never_carries_a_muted_or_push_to_talk_frame() {
        use SendMode::*;
        let f = |v: f32| vec![v; 4];
        let mut p = PreRoll::new(4);
        // two shut frames kept, then the gate opens: both, oldest first
        assert!(p
            .step(VoiceActivation, false, false, Effect::None, &f(1.0))
            .is_empty());
        assert!(p
            .step(VoiceActivation, false, false, Effect::None, &f(2.0))
            .is_empty());
        assert!(p
            .step(VoiceActivation, false, false, Effect::None, &f(3.0))
            .is_empty());
        let out: Vec<f32> = p
            .step(VoiceActivation, false, true, Effect::None, &f(4.0))
            .iter()
            .map(|v| v[0])
            .collect();
        assert_eq!(out, [2.0, 3.0], "the last two, in order");
        // while the gate stays open nothing more comes out
        assert!(p
            .step(VoiceActivation, false, true, Effect::None, &f(5.0))
            .is_empty());

        // a muted frame between: what came before it is gone
        assert!(p
            .step(VoiceActivation, false, false, Effect::None, &f(6.0))
            .is_empty());
        assert!(p
            .step(VoiceActivation, true, false, Effect::None, &f(7.0))
            .is_empty());
        assert!(p.is_empty(), "a muted frame clears the look-back");
        let out: Vec<f32> = p
            .step(VoiceActivation, false, true, Effect::None, &f(8.0))
            .iter()
            .map(|v| v[0])
            .collect();
        assert!(out.is_empty(), "nothing from before the mute: {out:?}");

        // muted at the opening itself: nothing (on_air is false then anyway)
        p.step(VoiceActivation, false, false, Effect::None, &f(9.0));
        assert!(p
            .step(VoiceActivation, true, true, Effect::None, &f(10.0))
            .is_empty());
        assert!(p.is_empty());

        // push-to-talk and always-on keep nothing and send nothing extra
        for mode in [PushToTalk, AlwaysOn] {
            p.step(VoiceActivation, false, false, Effect::None, &f(11.0));
            assert!(p
                .step(mode, false, false, Effect::None, &f(12.0))
                .is_empty());
            assert!(p.is_empty(), "{mode:?} clears the look-back");
            assert!(p.step(mode, false, true, Effect::None, &f(13.0)).is_empty());
            assert!(p
                .step(VoiceActivation, false, true, Effect::None, &f(14.0))
                .is_empty());
        }
        assert!(pre_roll_allowed(VoiceActivation, false));
        assert!(!pre_roll_allowed(VoiceActivation, true));
        assert!(!pre_roll_allowed(PushToTalk, false));
        assert!(!pre_roll_allowed(AlwaysOn, false));
    }

    /// Our own lane set to an effect, nothing else.
    struct Lane(Effect);
    impl MicControls for Lane {
        fn noise_suppression(&self) -> bool {
            false
        }
        fn vad_threshold_db(&self) -> f32 {
            -50.0
        }
        fn sender_lane(&self) -> u32 {
            self.0 as u32
        }
    }

    /// W4R-2: with a squelch effect (Radio) every frame the voice gate keeps
    /// shut starts with a squelch burst, because `hold` closes the
    /// transmission on each one. The pre-roll keeps none of them, so an
    /// opening sends one burst, on its own frame, as 1.14 did; without an
    /// effect it still sends its two frames first.
    #[test]
    fn the_pre_roll_sends_one_squelch_burst_at_an_opening() {
        let opening = |fx: Effect| -> (usize, usize) {
            let mut chain = CaptureChain::new(NoEncoder, -50.0).without_auto_gain();
            let mut c = Lane(fx);
            let mut p = PreRoll::new(960);
            let mut sent: Vec<Vec<f32>> = Vec::new();
            for k in 0..6 {
                let mut pcm = vec![0.0f32; 960];
                let f = chain.process(&mut pcm, &mut c);
                // the gate opens on the last frame
                let on_air = k == 5;
                let kept = p.step(SendMode::VoiceActivation, false, on_air, f.fx, &pcm);
                if on_air {
                    sent.extend(kept.iter().cloned());
                    sent.push(pcm);
                } else {
                    chain.hold(f.fx);
                }
            }
            let energy = |x: &[f32]| x.iter().map(|s| s * s).sum::<f32>();
            // a burst: the frame's first 10 ms far louder than its last
            let bursts = sent
                .iter()
                .filter(|f| energy(&f[..480]) > 5.0 * energy(&f[480..]).max(1e-9))
                .count();
            (sent.len(), bursts)
        };
        assert_eq!(opening(Effect::Radio), (1, 1), "(frames sent, bursts)");
        assert_eq!(opening(Effect::None).0, 3, "the pre-roll without an effect");
    }

    struct Gain(f32);
    impl MicControls for Gain {
        fn noise_suppression(&self) -> bool {
            false
        }
        fn vad_threshold_db(&self) -> f32 {
            -50.0
        }
        fn sender_lane(&self) -> u32 {
            0
        }
        fn input_gain(&self) -> f32 {
            self.0
        }
    }

    /// T2.6: an input gain over 1 never clips. The limiter, not a clamp,
    /// takes its peaks (FA-2 F8 measured x4 as bad as an ADC driven 12 dB
    /// into clipping); and a gain change ramps across the frame instead of
    /// stepping (op F8).
    #[test]
    fn an_input_gain_over_one_is_limited_not_clipped_and_ramps() {
        let mut chain = CaptureChain::new(NoEncoder, -50.0).without_auto_gain();
        let mut c = Gain(4.0);
        let tone = |k: usize| -> Vec<f32> {
            (0..960)
                .map(|i| ((i + 960 * k) as f32 * 0.05).sin() * 0.6)
                .collect()
        };
        let mut flat_tops = 0;
        for k in 0..50 {
            let mut pcm = tone(k);
            chain.process(&mut pcm, &mut c);
            assert!(
                pcm.iter().all(|s| s.abs() <= 1.0),
                "frame {k} over full scale"
            );
            // a clamp makes runs of equal full-scale samples
            flat_tops += pcm
                .windows(3)
                .filter(|w| w[0].abs() >= 0.999 && w[0] == w[1] && w[1] == w[2])
                .count();
        }
        assert_eq!(flat_tops, 0, "clamped, not limited");

        // a step 1 -> 0.5 on a steady tone: no jump between two samples larger
        // than the tone's own steepest step
        let mut chain = CaptureChain::new(NoEncoder, -50.0).without_auto_gain();
        let mut c = Gain(1.0);
        let dc = |v: f32| vec![v; 960];
        let mut a = dc(0.4);
        chain.process(&mut a, &mut c);
        c.0 = 0.5;
        let mut b = dc(0.4);
        chain.process(&mut b, &mut c);
        let jump = (b[0] - a[959]).abs();
        assert!(jump < 0.001, "the gain stepped: {jump}");
        assert!((b[959] - 0.2).abs() < 1e-4, "it arrives by the frame's end");
    }

    /// W4R-1: the slider back to exactly 100 % while the limiter still holds
    /// a gain-4 tone down. The limiter keeps releasing on the frames at unity
    /// instead of being skipped, so the level glides back: no step between
    /// two samples anywhere near the 0.3 the skip made (the tone's own
    /// steepest step is 0.006, limited 0.01).
    #[test]
    fn the_input_gain_back_to_unity_releases_the_limiter_without_a_step() {
        let mut chain = CaptureChain::new(NoEncoder, -50.0).without_auto_gain();
        let mut c = Gain(4.0);
        let mut out = Vec::new();
        for k in 0..20 {
            if k == 10 {
                c.0 = 1.0;
            }
            let mut pcm: Vec<f32> = (0..960)
                .map(|i| ((i + 960 * k) as f32 * 0.01).sin() * 0.6)
                .collect();
            chain.process(&mut pcm, &mut c);
            out.extend_from_slice(&pcm);
        }
        // from frame 2 on: the first frame's attack is the limiter's own
        let worst = out[2 * 960..]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 0.02, "a step of {worst} between two samples");
        // and the tone is back at unity once the release is over
        let last = &out[19 * 960..];
        let peak = last.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.6).abs() < 0.01, "peak {peak} at unity");
    }

    /// T2.12: pauses (RNNoise says no voice) are turned down, gently and
    /// never deeper than -10 dB; speech is back at unity within 2.5 ms of its
    /// first voiced frame; a word gap under 200 ms keeps its tail.
    #[test]
    fn the_pause_attenuation_is_gentle_and_lets_speech_through() {
        let mut e = PauseExpander::default();
        let frame = |v: f32| vec![v; 960];
        // 10 voiced frames, then a short gap (under the hold): unity
        for _ in 0..10 {
            let mut f = frame(0.1);
            e.process(&mut f, Some(0.9), -20.0);
            assert_eq!(f[959], 0.1);
        }
        for _ in 0..PAUSE_HOLD_FRAMES {
            let mut f = frame(0.001);
            e.process(&mut f, Some(0.0), -60.0);
            assert_eq!(f[959], 0.001, "a word gap is left alone");
        }
        // a long pause glides down to the floor, no deeper (the noise
        // floor is found in about 8 s after the -96 dB start)
        let mut last = 1.0;
        for _ in 0..500 {
            let mut f = frame(0.001);
            e.process(&mut f, Some(0.0), -60.0);
            let g = f[959] / 0.001;
            assert!(g <= last + 1e-6 && g >= PAUSE_FLOOR - 1e-6, "{g}");
            last = g;
        }
        assert!((last - PAUSE_FLOOR).abs() < 1e-3, "at the floor: {last}");
        // speech: back at unity after the attack
        let mut f = frame(0.1);
        e.process(&mut f, Some(0.8), -20.0);
        assert!(f[PAUSE_ATTACK..].iter().all(|&s| (s - 0.1).abs() < 1e-6));
        assert!(f[0] < 0.1 && f[0] > 0.1 * PAUSE_FLOOR - 1e-6);
        // an onset RNNoise is still unsure of, but well over the floor
        let mut e = PauseExpander::default();
        for _ in 0..40 {
            let mut f = frame(0.001);
            e.process(&mut f, Some(0.0), -60.0);
        }
        let mut f = frame(0.05);
        e.process(&mut f, Some(0.05), -26.0);
        assert!(
            (f[959] - 0.05).abs() < 1e-6,
            "a loud onset is not held down"
        );
        // noise suppression off: nothing to key on, nothing changes
        let mut f = frame(0.001);
        e.process(&mut f, None, -60.0);
        assert_eq!(f[959], 0.001);
    }
}
