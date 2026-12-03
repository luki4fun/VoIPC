//! Echo cancellation for the desktop microphone (H3-02).
//!
//! Without it, everybody on loudspeakers sends the call back to the others.
//! The canceller is sonora's port of WebRTC's audio processing: AEC3, then
//! AGC2 for the level. Noise suppression stays RNNoise's, which runs after
//! this: RNNoise is non-linear and would break the echo model if it ran first.
//!
//! The mixer hands over what it plays ([`EchoReference`]); the capture thread
//! owns the canceller and feeds it that reference before each microphone
//! frame, so nothing in the mixer waits on the canceller. Android does not use
//! this: its own voice-communication preset cancels the echo there.
//!
//! The reference crosses two clocks: the mixer pushes it at the speaker's
//! pace, the canceller takes it at the microphone's. Two devices are never
//! exactly as fast as each other (a USB microphone and onboard speakers are
//! typically 10-200 ppm apart), so a plain queue between them fills or drains
//! for the whole call, the echo slides against its reference, and the
//! canceller loses it: from the first minute in a reverberant room, for good
//! once the queued reference passes the echo (FA-2 F3/F5, 1.15). So the
//! reference is read through a resampler whose ratio is the measured
//! speaker/microphone clock ratio, the queue is capped, and every rebuilt
//! device starts it afresh.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::clock::{Clock, WallClock};

/// One APM frame: 10 ms at 48 kHz.
const APM_FRAME: usize = 480;
/// The reference's rate (the mixer's), and the microphone's.
const RATE: f64 = 48_000.0;
/// The most reference kept while nobody takes it: half a second, oldest first
/// out. A memory bound only; [`LEVEL_WINDOW`] keeps the queue far shorter.
const REFERENCE_MAX: usize = 48_000 / 2;
/// How far the queued reference may rise over its level right after a clear
/// before the excess is dropped at once: 40 ms. The echo reaches the
/// microphone a playback cushion (60 ms or more), the device latencies and
/// the room after the mix; a reference queued longer than that reaches the
/// canceller after its echo, which no canceller can use. One drop is one
/// jump of the echo delay, which AEC3 finds again in about a second.
const LEVEL_WINDOW: f64 = 0.040 * RATE;
/// Capture takes per level point (one second of microphone).
const TAKES_PER_POINT: u32 = (RATE as u32) / APM_FRAME as u32;
/// A push older than this (seconds) means the mixer is not feeding a device:
/// no level is measured then, and the drift fit starts over.
const PUSH_STALE_S: f64 = 0.1;
/// The drift fit's window: the last five minutes of level points. Long
/// enough to average out what the device callbacks and the capture thread's
/// poll leave in the readings (on the bench: within 1 ppm after a minute),
/// short enough to follow a crystal that warms up.
const FIT_POINTS: usize = 300;
/// Points before the fit is believed at all.
const FIT_MIN_POINTS: usize = 8;
/// How much less sure an applied drift gets per second (ppm): a crystal
/// warms up, and a fit started over after a discontinuity replaces the
/// applied drift only once it is surer than that.
const DRIFT_AGEING_PPM: f64 = 0.01;
/// A gap point this far (samples) from the one before is a discontinuity,
/// not drift (lost microphone samples, a playback underrun, a second mixer
/// fading out): the points from it on are a new segment of the fit.
const FIT_JUMP: f64 = 0.005 * RATE;
/// A level shift in the newest segment that explains this much of its
/// spread (in squared noise units: a t of 7, as the least of a second's
/// takes has a long tail) is a latency step, not drift:
/// the mixer task or the capture thread now wakes a millisecond later (a
/// load change, an audio server quantum change). It moves the gap at once
/// and for good while the echo's alignment, set by sample counts, does not
/// move at all; drift is a slope that goes on. The points after the step
/// become a new segment: their own intercept, the same slope (review R1).
const STEP_F: f64 = 49.0;
/// The least noise per gap point the step test assumes (samples, 20 µs):
/// virtual time (the bench, the tests) has almost none.
const NOISE_FLOOR: f64 = 1.0;
/// Before the first lock, each half of the window must show the slope of
/// the whole within this many standard errors: drift is the same slope
/// throughout, a latency change that slipped through the step test is not.
const HALVES_K: f64 = 4.0;
/// Drift below this is left alone: 2 ppm walks 7 ms an hour, which
/// [`LEVEL_WINDOW`] catches, and matched clocks keep the exact old path.
const DRIFT_MIN: f64 = 2e-6;
/// Drift above this is not a clock pair, it is a measuring error.
const DRIFT_MAX: f64 = 1e-3;

/// What [`EchoReference::stats`] reports since the last clear.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReferenceStats {
    /// Reference samples the canceller needed and the queue did not have
    /// (read as silence).
    pub zero_filled: u64,
    /// Queued reference thrown away: the cap's drops and the memory bound.
    pub dropped: u64,
    /// How often the cap dropped the excess.
    pub cap_drops: u32,
    /// The speaker/microphone clock difference the reference is read at, in
    /// ppm (0 until a drift is measured, and again once it is gone).
    pub drift_ppm: f64,
    /// Latency steps and jumps the drift fit stepped over (new segments).
    pub steps: u32,
}

/// What the queue must hold beyond a take when the drift is first applied:
/// one mixed frame (the mixer pushes whole frames, so the queue swings by one
/// over a drift cycle) and half a frame for scheduling (samples).
const RESERVE: f64 = 1440.0;
/// Pushes the speaker's phase is averaged over (200 ms of mixing: the
/// mixer wakes a little late after each device callback).
const PHASE_PUSHES: f64 = 10.0;

/// The readings since the last point.
struct Point {
    takes: u32,
    /// Some take in this second had no fresh push to measure against.
    stale: bool,
    /// Sum of the queued reference (samples, time-corrected).
    level: f64,
    /// Least reference pushed minus microphone taken (samples): the drift's
    /// measure, which does not depend on how the reference is read. The
    /// least, because a take can only come late (the capture thread's
    /// poll), never early.
    gap: f64,
    /// The least the queue held beyond what a take read (samples).
    spare: f64,
}

impl Default for Point {
    fn default() -> Self {
        Self {
            takes: 0,
            stale: false,
            level: 0.0,
            gap: f64::INFINITY,
            spare: f64::INFINITY,
        }
    }
}

struct State {
    /// Mono reference at the speaker's clock, oldest first.
    buf: VecDeque<f32>,
    /// The sample read before `buf[0]` (the interpolator's first point).
    prev: f32,
    /// Fractional read position at `buf[0]`.
    frac: f64,
    /// Reference samples read per microphone sample: 1 + the measured drift.
    ratio: f64,
    /// Since the clear: samples pushed, and microphone samples taken.
    pushed: u64,
    taken: u64,
    last_push: Option<Instant>,
    /// The first push since the clear: the time origin.
    origin: Option<Instant>,
    /// Where the speaker is (samples it has taken) minus 48 kHz x seconds
    /// since `origin`, averaged over [`PHASE_PUSHES`] pushes.
    phase: Option<f64>,
    point: Point,
    /// The level right after the clear (the first whole second).
    base: Option<f64>,
    /// The applied drift's standard error (ppm, aged; infinite until the
    /// first fit is believed).
    drift_sigma: f64,
    /// (seconds of microphone, gap, segment) per second, for the drift fit.
    fit: VecDeque<(f64, f64, u32)>,
    /// The newest segment's id.
    segment: u32,
    stats: ReferenceStats,
}

impl Default for State {
    fn default() -> Self {
        Self {
            buf: VecDeque::new(),
            prev: 0.0,
            frac: 0.0,
            ratio: 1.0,
            pushed: 0,
            taken: 0,
            last_push: None,
            origin: None,
            phase: None,
            point: Point::default(),
            base: None,
            drift_sigma: f64::INFINITY,
            fit: VecDeque::new(),
            segment: 0,
            stats: ReferenceStats::default(),
        }
    }
}

/// What the speakers play, for the canceller to subtract: the mixer's output
/// as it goes to the device, mono, 48 kHz.
///
/// How the two clocks are told apart: each push and each take is stamped
/// with the time. Samples pushed against time, averaged over about a second
/// of pushes, say where the speaker is at any moment; that minus the
/// microphone samples taken rises or falls at exactly the clock difference
/// (the gap). A least-squares line through one point per second (the least
/// gap of that second: a take can only come late) over the last five minutes
/// gives the difference, and the reference is then read at it through a
/// 4-point interpolator, with a reserve of a frame and a half in hand. The
/// stamps also see the threads' latency, and a latency that changes for
/// good steps the gap: each step starts a new segment of the line, with its
/// own intercept and the same slope. A difference under [`DRIFT_MIN`], or one
/// the fit is not sure of yet, leaves the old exact queue, and a sure fit
/// that finds the difference gone returns to it. The queue is capped at
/// [`LEVEL_WINDOW`] over its level right after the clear.
pub struct EchoReference {
    state: Mutex<State>,
    /// Bumped by every [`EchoReference::clear`]: a canceller that sees it
    /// change starts afresh (a new device, or a new capture).
    generation: AtomicU64,
    clock: Arc<dyn Clock + Send + Sync>,
}

impl Default for EchoReference {
    fn default() -> Self {
        Self::with_clock(Arc::new(WallClock))
    }
}

impl EchoReference {
    /// A reference whose pushes and takes are stamped by `clock` (the voice
    /// bench's virtual time; the app uses [`EchoReference::default`]).
    pub fn with_clock(clock: Arc<dyn Clock + Send + Sync>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            generation: AtomicU64::new(0),
            clock,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Add one mixed frame (interleaved stereo), downmixed to mono, that
    /// plays as soon as it is pushed (nothing queued ahead of it).
    pub fn push_stereo(&self, interleaved: &[f32]) {
        self.push_stereo_queued(interleaved, 0);
    }

    /// Add one mixed frame (interleaved stereo), downmixed to mono.
    /// `queued`: what is still queued for the device ahead of this frame
    /// (48 kHz samples per channel), so where the speaker is now: pushed so
    /// far minus that. The mixer pushes whole frames in bursts at the
    /// device's callbacks and deepens its cushion now and then; the speaker's
    /// position moves smoothly through both.
    pub fn push_stereo_queued(&self, interleaved: &[f32], queued: usize) {
        let now = self.clock.now();
        let mut s = self.lock();
        let played = s.pushed as f64 - queued as f64;
        let before = s.buf.len();
        s.buf.extend(
            interleaved
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[l, r]| 0.5 * (l + r)),
        );
        let added = s.buf.len() - before;
        s.pushed += added as u64;
        let origin = *s.origin.get_or_insert(now);
        let seen = played - now.saturating_duration_since(origin).as_secs_f64() * RATE;
        let fresh = s
            .last_push
            .is_some_and(|t| now.saturating_duration_since(t).as_secs_f64() < PUSH_STALE_S);
        s.phase = Some(match s.phase {
            Some(p) if fresh => p + (seen - p) / PHASE_PUSHES,
            _ => seen,
        });
        s.last_push = Some(now);
        let over = s.buf.len().saturating_sub(REFERENCE_MAX);
        if over > 0 {
            s.drop_front(over);
        }
    }

    /// Forget what was played: before a capture starts, after its device was
    /// rebuilt, and when the speakers change. What was queued is not what
    /// the (new) microphone will hear with the (new) speakers, and the
    /// clocks are measured again. The canceller starts afresh too.
    pub fn clear(&self) {
        *self.lock() = State::default();
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts since the last clear, and the drift the reference is read at.
    pub fn stats(&self) -> ReferenceStats {
        self.lock().stats
    }

    /// Changes at every [`EchoReference::clear`].
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Fill `out` with the next reference at the microphone's clock, and
    /// silence where there is none.
    fn take(&self, out: &mut [f32]) {
        let now = self.clock.now();
        let mut s = self.lock();
        s.measure(now, out.len());
        let spare = s.buf.len() as f64 - s.frac - out.len() as f64 * s.ratio;
        s.point.spare = s.point.spare.min(spare);
        s.read(out);
        s.taken += out.len() as u64;
        s.point.takes += 1;
        if s.point.takes >= TAKES_PER_POINT {
            s.close_point();
        }
    }
}

impl State {
    /// Throw away the `n` oldest queued samples.
    fn drop_front(&mut self, n: usize) {
        let n = n.min(self.buf.len());
        if n == 0 {
            return;
        }
        self.prev = self.buf[n - 1];
        self.buf.drain(..n);
        self.stats.dropped += n as u64;
    }

    /// One reading just before a take of `n` samples. Where the speaker is
    /// now comes from the averaged push phase, not from the last push, so
    /// the reading does not step with the mixer's bursts.
    fn measure(&mut self, now: Instant, n: usize) {
        let fresh = self
            .last_push
            .is_some_and(|t| now.saturating_duration_since(t).as_secs_f64() < PUSH_STALE_S);
        match (fresh, self.origin, self.phase) {
            (true, Some(origin), Some(phase)) => {
                // where the speaker is now
                let played = now.saturating_duration_since(origin).as_secs_f64() * RATE + phase;
                self.point.level += self.buf.len() as f64 - self.frac + played - self.pushed as f64;
                // against the end of this take: the microphone sample that
                // arrived last
                let gap = played - (self.taken + n as u64) as f64;
                self.point.gap = self.point.gap.min(gap);
            }
            _ => self.point.stale = true,
        }
    }

    /// One second of microphone: the cap, then the drift.
    fn close_point(&mut self) {
        let p = std::mem::take(&mut self.point);
        if p.stale || p.takes == 0 {
            // The mixer was not feeding a device for some of it
            self.fit.clear();
            return;
        }
        let n = p.takes as f64;
        let level = p.level / n;
        let gap = p.gap;
        let t = self.taken as f64 / RATE;

        match self.base {
            None => self.base = Some(level),
            Some(base) if level > base + LEVEL_WINDOW => {
                // Keep a few samples for the interpolator
                let excess = (level - base).round() as usize;
                let n = excess.min(self.buf.len().saturating_sub(3));
                if n > 0 {
                    self.drop_front(n);
                    self.stats.cap_drops += 1;
                }
            }
            Some(_) => {}
        }

        // A jump, or a latency step the scan finds, starts a new segment
        let jump = self
            .fit
            .back()
            .is_some_and(|&(_, last, _)| (gap - last).abs() > FIT_JUMP);
        self.fit.push_back((t, gap, self.segment));
        if self.fit.len() > FIT_POINTS {
            self.fit.pop_front();
        }
        let step = if jump {
            Some((self.fit.len() - 1, false))
        } else {
            self.find_step().map(|b| (b, true))
        };
        if let Some((b, between)) = step {
            self.split_at(b, between);
            self.stats.steps += 1;
        }
        self.drift_sigma += DRIFT_AGEING_PPM;
        if let Some(fit) = fit_segments(self.fit.iter(), FIT_MIN_POINTS - 2) {
            // samples per second of microphone → reference per microphone
            // sample. Believed when it stands out of its own noise (about a
            // t-test at 99.7 %: a false drift on matched clocks would make
            // them slide) and beats the one applied.
            let drift = fit.slope / RATE;
            let sigma_ppm = fit.sigma / RATE * 1e6;
            let significant = fit.slope.abs() > (3.0 + 9.0 / fit.dof) * fit.sigma;
            let wanted = significant && drift.abs() >= DRIFT_MIN && drift.abs() <= DRIFT_MAX;
            if self.ratio != 1.0 && sigma_ppm < self.drift_sigma && !wanted {
                if drift.abs() <= DRIFT_MAX {
                    // A sure fit finds no drift (any more): back to the
                    // exact old queue. The read position keeps its place
                    // within a sample; what a wrongly believed ratio slid
                    // meanwhile stays, a few milliseconds at most, which
                    // AEC3 follows.
                    tracing::info!(
                        drift_ppm = drift * 1e6,
                        was_ppm = self.stats.drift_ppm,
                        "echo reference: speaker and microphone clocks agree, reading the reference as it comes"
                    );
                    self.drift_sigma = sigma_ppm;
                    self.ratio = 1.0;
                    self.frac = 0.0;
                    self.stats.drift_ppm = 0.0;
                }
            } else if wanted
                && sigma_ppm < self.drift_sigma
                && (self.ratio != 1.0 || self.may_lock(&fit))
            {
                self.drift_sigma = sigma_ppm;
                if self.ratio == 1.0 {
                    // Leaving the plain queue. The interpolator reads two
                    // samples further ahead, and once the reads follow the
                    // speaker's clock the queue no longer grows or drains: it
                    // swings by a mixed frame over each drift cycle. A queue
                    // read right at its end would then run dry for minutes
                    // (silence in the reference), so the reference steps back
                    // once to keep RESERVE in hand. Two samples (40 µs) when
                    // the queue is deep enough already; at most 40 ms (a
                    // queue that ran dry in the last second).
                    let need = (RESERVE - p.spare)
                        .ceil()
                        .clamp(2.0, RESERVE + APM_FRAME as f64)
                        as usize;
                    let fill = if need <= 2 { self.prev } else { 0.0 };
                    for _ in 0..need {
                        self.buf.push_front(fill);
                    }
                    if let Some(base) = self.base.as_mut() {
                        *base += need as f64;
                    }
                    tracing::info!(
                        drift_ppm = drift * 1e6,
                        stepped_back = need,
                        latency_steps = self.stats.steps,
                        "echo reference: speaker and microphone clocks differ, reading the reference at their ratio"
                    );
                }
                self.ratio = 1.0 + drift;
                self.stats.drift_ppm = drift * 1e6;
            }
        }
    }

    /// Read `out.len()` samples at `ratio` reference samples per microphone
    /// sample. At exactly 1 (matched clocks) this is the plain queue.
    fn read(&mut self, out: &mut [f32]) {
        let mut zero = 0u64;
        if self.ratio == 1.0 && self.frac == 0.0 {
            for o in out.iter_mut() {
                *o = match self.buf.pop_front() {
                    Some(v) => {
                        self.prev = v;
                        v
                    }
                    None => {
                        zero += 1;
                        0.0
                    }
                };
            }
        } else {
            for o in out.iter_mut() {
                if self.buf.len() < 3 {
                    // Nothing to read yet: silence, and the read position
                    // waits for the next push (as the plain queue does)
                    zero += 1;
                    *o = 0.0;
                    continue;
                }
                *o = hermite(
                    self.prev,
                    self.buf[0],
                    self.buf[1],
                    self.buf[2],
                    self.frac as f32,
                );
                self.frac += self.ratio;
                while self.frac >= 1.0 {
                    if let Some(v) = self.buf.pop_front() {
                        self.prev = v;
                    }
                    self.frac -= 1.0;
                }
            }
        }
        self.stats.zero_filled += zero;
    }
}

/// 4-point Hermite (Catmull-Rom) between `y1` and `y2`, `t` in [0, 1).
/// At `t == 0` it is exactly `y1`.
#[inline]
fn hermite(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + y1
}

/// Running sums of `(x, y)` points.
#[derive(Clone, Copy, Default)]
struct Sums {
    n: f64,
    x: f64,
    y: f64,
    xx: f64,
    xy: f64,
    yy: f64,
}

impl Sums {
    fn add(&mut self, x: f64, y: f64) {
        self.n += 1.0;
        self.x += x;
        self.y += y;
        self.xx += x * x;
        self.xy += x * y;
        self.yy += y * y;
    }

    fn minus(&self, o: &Sums) -> Sums {
        Sums {
            n: self.n - o.n,
            x: self.x - o.x,
            y: self.y - o.y,
            xx: self.xx - o.xx,
            xy: self.xy - o.xy,
            yy: self.yy - o.yy,
        }
    }

    /// Squares and products about the means: (xx, xy, yy).
    fn centred(&self) -> (f64, f64, f64) {
        if self.n < 1.0 {
            return (0.0, 0.0, 0.0);
        }
        (
            self.xx - self.x * self.x / self.n,
            self.xy - self.x * self.y / self.n,
            self.yy - self.y * self.y / self.n,
        )
    }
}

/// A slope shared by the segments of a fit.
struct Fit {
    /// Gap samples per second of microphone.
    slope: f64,
    /// Its standard error.
    sigma: f64,
    /// Residual degrees of freedom.
    dof: f64,
    /// The spread of x about the segments' own means.
    sxx: f64,
}

/// Least-squares slope through `(x, y, segment)` points in which every
/// segment has its own intercept and all share the slope, with its standard
/// error. `None` under `min_dof` residual degrees of freedom.
fn fit_segments<'a>(
    points: impl Iterator<Item = &'a (f64, f64, u32)>,
    min_dof: usize,
) -> Option<Fit> {
    // (xx, xy, yy) within the segments
    let mut within = (0.0, 0.0, 0.0);
    let mut pool = |s: &Sums| {
        let (xx, xy, yy) = s.centred();
        within.0 += xx;
        within.1 += xy;
        within.2 += yy;
    };
    let (mut n, mut segments) = (0usize, 0usize);
    // (segment, its first point, its sums about that point)
    let mut run: Option<(u32, f64, f64, Sums)> = None;
    for &(x, y, g) in points {
        n += 1;
        match run.as_mut() {
            Some((id, x0, y0, s)) if *id == g => s.add(x - *x0, y - *y0),
            _ => {
                if let Some((.., s)) = run.take() {
                    pool(&s);
                }
                segments += 1;
                let mut s = Sums::default();
                s.add(0.0, 0.0);
                run = Some((g, x, y, s));
            }
        }
    }
    if let Some((.., s)) = run {
        pool(&s);
    }
    let (sxx, sxy, syy) = within;
    let dof = n as f64 - segments as f64 - 1.0;
    if dof < min_dof.max(1) as f64 || sxx <= 0.0 {
        return None;
    }
    let slope = sxy / sxx;
    let rss = (syy - slope * sxy).max(0.0);
    Some(Fit {
        slope,
        sigma: (rss / dof / sxx).sqrt(),
        dof,
        sxx,
    })
}

/// The median of `v` (reordered).
fn median(v: &mut [f64]) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    v[v.len() / 2]
}

impl State {
    /// The newest segment's points.
    fn newest(&self) -> usize {
        let seg = self.segment;
        self.fit.iter().rev().take_while(|p| p.2 == seg).count()
    }

    /// The gap's noise per point (samples): how far the differences between
    /// neighbours in a segment spread about their median (a step moves one
    /// difference, drift all of them alike), at least [`NOISE_FLOOR`].
    /// `None` before three such differences.
    fn noise(&self) -> Option<f64> {
        let mut d: Vec<f64> = self
            .fit
            .iter()
            .zip(self.fit.iter().skip(1))
            .filter(|(a, b)| a.2 == b.2)
            .map(|(a, b)| b.1 - a.1)
            .collect();
        if d.len() < 3 {
            return None;
        }
        let mid = median(&mut d);
        for v in d.iter_mut() {
            *v = (*v - mid).abs();
        }
        // the median deviation as a standard deviation; a difference
        // carries two points' noise
        Some((1.4826 * median(&mut d) / std::f64::consts::SQRT_2).max(NOISE_FLOOR))
    }

    /// Look for a latency step in the newest segment: the split into two
    /// intercepts with one slope that explains most of its spread. Returns
    /// the first point after one that explains more than [`STEP_F`] times
    /// the noise.
    fn find_step(&self) -> Option<usize> {
        let m = self.newest();
        if m < 3 {
            return None;
        }
        let noise = self.noise()?;
        let start = self.fit.len() - m;
        let (x0, y0, _) = self.fit[start];
        let mut prefix = Vec::with_capacity(m + 1);
        let mut all = Sums::default();
        prefix.push(all);
        for &(x, y, _) in self.fit.range(start..) {
            all.add(x - x0, y - y0);
            prefix.push(all);
        }
        let (axx, axy, ayy) = all.centred();
        if axx <= 0.0 {
            return None;
        }
        let one = ayy - axy * axy / axx;
        let mut best = (0.0, 0);
        for (k, head) in prefix.iter().enumerate().take(m).skip(1) {
            let (hxx, hxy, hyy) = head.centred();
            let (txx, txy, tyy) = all.minus(head).centred();
            let (wxx, wxy, wyy) = (hxx + txx, hxy + txy, hyy + tyy);
            if wxx <= 0.0 {
                continue;
            }
            let gain = one - (wyy - wxy * wxy / wxx);
            if gain > best.0 {
                best = (gain, k);
            }
        }
        (best.0 > STEP_F * noise * noise).then_some(start + best.1)
    }

    /// The points from `b` on start a new segment. The second before it
    /// becomes a segment of its own, which carries no slope: the step fell
    /// in it or in `b` (the mixer's phase average spreads it over 200 ms),
    /// so that point can sit between the two levels. A step the scan found
    /// may be in either (`between`), so `b` goes alone too; after a jump
    /// over [`FIT_JUMP`] a point `b` between the levels would be another
    /// step for the scan.
    fn split_at(&mut self, b: usize, between: bool) {
        if b > self.fit.len() - self.newest() {
            self.segment += 1;
            self.fit[b - 1].2 = self.segment;
        }
        let mut rest = b;
        if between {
            self.segment += 1;
            self.fit[b].2 = self.segment;
            rest += 1;
        }
        self.segment += 1;
        for p in self.fit.range_mut(rest..) {
            p.2 = self.segment;
        }
    }

    /// The first lock's extra care (review R1): the newest segment has a few
    /// points (the seconds right after a step can still hide in the one
    /// before), and each half of the window shows the slope of the whole.
    fn may_lock(&self, fit: &Fit) -> bool {
        if self.newest() < FIT_MIN_POINTS / 2 {
            return false;
        }
        let Some(noise) = self.noise() else {
            return false;
        };
        let half = self.fit.len() / 2;
        [self.fit.range(..half), self.fit.range(half..)]
            .into_iter()
            .all(|h| {
                fit_segments(h, 2)
                    .is_none_or(|f| (f.slope - fit.slope).abs() <= HALVES_K * noise / f.sxx.sqrt())
            })
    }
}

/// The capture side: AEC3 and AGC2 over the microphone, 10 ms at a time.
pub struct EchoCanceller {
    apm: sonora::AudioProcessing,
    /// The reference's generation this canceller has run against.
    generation: Option<u64>,
    render: [f32; APM_FRAME],
    render_out: [f32; APM_FRAME],
    capture_out: [f32; APM_FRAME],
}

impl Default for EchoCanceller {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoCanceller {
    pub fn new() -> Self {
        Self {
            apm: Self::build(),
            generation: None,
            render: [0.0; APM_FRAME],
            render_out: [0.0; APM_FRAME],
            capture_out: [0.0; APM_FRAME],
        }
    }

    fn build() -> sonora::AudioProcessing {
        use sonora::config::{
            EchoCanceller as Aec3, EchoCanceller3Config, GainController2, MaxProcessingRate,
        };
        let mut config = sonora::Config {
            echo_canceller: Some(Aec3::default()),
            gain_controller2: Some(GainController2::default()),
            ..Default::default()
        };
        // The whole band: at sonora's default 32 kHz the microphone went
        // 48 -> 32 -> 48 kHz through the canceller and lost everything above
        // 16 kHz (Opus codes up to 20 kHz at our bitrate). At 48 kHz it is
        // split in three bands instead: no added latency, and less work for
        // AEC3 than the resampling it replaces (FA-2 F2).
        config.pipeline.maximum_internal_processing_rate = MaxProcessingRate::Rate48kHz;
        // The linear filter models 104 ms of the room instead of AEC3's
        // default 52 ms (13 blocks of 4 ms). A living room rings longer
        // than 52 ms (RT60 0.3 s and more); what the filter does not model
        // the suppressor takes out, and in double talk the near-end voice
        // with it: -11.7 dB at 52 ms, -7.7 dB at 104 ms (FA-2 F6). A longer
        // filter follows a sliding echo worse, which the clock-corrected
        // reference (above) stopped.
        let mut aec3 = EchoCanceller3Config::default();
        aec3.filter.refined.length_blocks = 26;
        aec3.filter.coarse.length_blocks = 26;
        // But a filter twice as long adapts half as fast. AEC3 starts on a
        // 12-block filter with faster settings and goes over to the long one
        // after 2.5 s of far-end speech, which left the long one converging
        // 5-10 s into every start: up to 38 dB more echo sent there than
        // 1.14, at every push-to-talk press (a new canceller each) and after
        // every delay change (the drift lock's step back puts AEC3 back
        // into its initial phase). Held for 8 s of far-end speech, the start
        // is as fast as 1.14's and the long filter takes over once the short
        // one has converged (review R2).
        aec3.filter.initial_state_seconds = 8.0;
        sonora::AudioProcessing::builder()
            .config(config)
            .echo_canceller3_config(aec3)
            .capture_config(sonora::StreamConfig::new(48_000, 1))
            .render_config(sonora::StreamConfig::new(48_000, 1))
            .build()
    }

    /// Cancel the echo in one capture frame (a multiple of 10 ms), in place.
    /// A chunk the canceller refuses is left as it was. After the reference
    /// was cleared (new speakers, a rebuilt microphone) the canceller starts
    /// afresh: what it learned of the old echo path is wrong now.
    pub fn process(&mut self, reference: &EchoReference, frame: &mut [f32]) {
        let generation = reference.generation();
        if self.generation.is_some_and(|g| g != generation) {
            self.apm = Self::build();
        }
        self.generation = Some(generation);
        for chunk in frame.as_chunks_mut::<APM_FRAME>().0 {
            reference.take(&mut self.render);
            let _ = self
                .apm
                .process_render_f32(&[&self.render], &mut [&mut self.render_out]);
            if self
                .apm
                .process_capture_f32(&[chunk], &mut [&mut self.capture_out])
                .is_ok()
            {
                chunk.copy_from_slice(&self.capture_out);
            }
        }
    }
}

/// The most the automatic gain lifts a quiet microphone (dB). WebRTC allows
/// 50; 30 lifts a microphone 13 dB under normal with room to spare (FA-2
/// F11 measured -36 -> -25 dBFS) without making a far-away fan a talker.
pub const AUTO_GAIN_MAX_DB: f32 = 30.0;

/// AGC2's adaptive digital gain on its own (1.15 T2.5): a quiet microphone
/// is lifted to the level of everybody else, slowly (6 dB a second at
/// most), and AGC2's limiter takes the peaks. It runs BEHIND RNNoise, so it
/// never changes what RNNoise decides: in front of it, one noise event came
/// out 32 dB louder for a 10 dB gain (FA-2 verify, P5). It starts at 0 dB
/// (WebRTC starts at 15, which sent residual echo and noise 15 dB louder
/// until a talker came, FA-2 F11), and its noise guard keeps the pauses
/// under -50 dBFS.
pub struct AutoGain {
    apm: sonora::AudioProcessing,
    out: [f32; APM_FRAME],
}

impl Default for AutoGain {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoGain {
    pub fn new() -> Self {
        use sonora::config::{AdaptiveDigital, GainController2, MaxProcessingRate};
        let mut config = sonora::Config {
            gain_controller2: Some(GainController2 {
                adaptive_digital: Some(AdaptiveDigital {
                    initial_gain_db: 0.0,
                    max_gain_db: AUTO_GAIN_MAX_DB,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        config.pipeline.maximum_internal_processing_rate = MaxProcessingRate::Rate48kHz;
        Self {
            apm: sonora::AudioProcessing::builder()
                .config(config)
                .capture_config(sonora::StreamConfig::new(48_000, 1))
                .render_config(sonora::StreamConfig::new(48_000, 1))
                .build(),
            out: [0.0; APM_FRAME],
        }
    }

    /// Lift one capture frame (a multiple of 10 ms), in place. Its input
    /// must stay within full scale (sonora clamps it there).
    pub fn process(&mut self, frame: &mut [f32]) {
        for chunk in frame.as_chunks_mut::<APM_FRAME>().0 {
            if self
                .apm
                .process_capture_f32(&[chunk], &mut [&mut self.out])
                .is_ok()
            {
                chunk.copy_from_slice(&self.out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// T2.5's first trap (FA-2 F11): the automatic gain starts at 0 dB, so
    /// a fresh chain does not send residual echo and noise 15 dB louder
    /// (WebRTC's start) before anybody talks. A second of noise at -45 dBFS
    /// comes out within 1 dB of how it went in, and never over full scale.
    #[test]
    fn the_automatic_gain_starts_at_unity() {
        let mut agc = AutoGain::new();
        let mut x = 0x1234_5678u32;
        let mut e_in = 0.0f64;
        let mut e_out = 0.0f64;
        for _ in 0..50 {
            let mut f: Vec<f32> = (0..960)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    (x as f32 / u32::MAX as f32 - 0.5) * 0.02
                })
                .collect();
            e_in += energy(&f);
            agc.process(&mut f);
            assert!(f.iter().all(|s| s.abs() <= 1.0));
            e_out += energy(&f);
        }
        let db = 10.0 * (e_out / e_in).log10();
        assert!(db.abs() < 1.0, "the start lifted noise by {db:.1} dB");
    }

    fn energy(x: &[f32]) -> f64 {
        x.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>()
    }

    /// Virtual time for the reference's stamps.
    #[derive(Clone, Default)]
    struct Virtual {
        base: Option<Instant>,
        ns: Arc<AtomicU64>,
    }
    impl Virtual {
        fn new() -> Self {
            Self {
                base: Some(Instant::now()),
                ns: Arc::default(),
            }
        }
        fn set(&self, s: f64) {
            self.ns.store((s * 1e9) as u64, Ordering::Relaxed);
        }
    }
    impl Clock for Virtual {
        fn now(&self) -> Instant {
            self.base.unwrap() + Duration::from_nanos(self.ns.load(Ordering::Relaxed))
        }
    }

    #[test]
    fn what_the_speakers_play_is_taken_out_of_the_microphone() {
        // Far end only: noise played, and heard back 40 ms later at half level.
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let mut noise = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            ((rng >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.4
        };
        let total = 48_000 * 4;
        let far: Vec<f32> = (0..total).map(|_| noise()).collect();
        let delay = 48 * 40;
        let mic: Vec<f32> = (0..total)
            .map(|i| {
                if i >= delay {
                    far[i - delay] * 0.5
                } else {
                    0.0
                }
            })
            .collect();

        let reference = EchoReference::default();
        let mut aec = EchoCanceller::new();
        let mut out = mic.clone();
        for k in 0..total / 960 {
            let played: Vec<f32> = far[k * 960..(k + 1) * 960]
                .iter()
                .flat_map(|&s| [s, s])
                .collect();
            reference.push_stereo(&played);
            aec.process(&reference, &mut out[k * 960..(k + 1) * 960]);
        }
        // The last second, once AEC3 has found the delay
        let tail = total - 48_000..total;
        let erle = 10.0 * (energy(&mic[tail.clone()]) / energy(&out[tail]).max(1e-12)).log10();
        assert!(erle > 20.0, "echo only reduced by {erle:.1} dB");
    }

    #[test]
    fn the_reference_is_bounded_and_runs_out_into_silence() {
        let r = EchoReference::default();
        r.push_stereo(&vec![0.5; 2 * (REFERENCE_MAX + 100)]);
        assert_eq!(r.lock().buf.len(), REFERENCE_MAX);
        assert_eq!(r.stats().dropped, 100);
        let g = r.generation();
        r.clear();
        assert_ne!(r.generation(), g);
        assert_eq!(r.stats(), ReferenceStats::default());
        let mut out = [1.0f32; 4];
        r.take(&mut out);
        assert_eq!(out, [0.0; 4]);
        assert_eq!(r.stats().zero_filled, 4);
    }

    /// The mixer pushes 20 ms frames at the speaker's clock (`ppm` faster
    /// than the microphone's), the canceller takes 10 ms at the
    /// microphone's, late by up to 5 ms (the capture thread's poll). Returns
    /// the queued level (time-corrected, samples) once per second, and the
    /// reference.
    fn run_clocks(seconds: usize, ppm: f64) -> (Vec<f64>, EchoReference) {
        let (levels, _, r) = run_latency(seconds, ppm, |_| 0.0, |_| 0.0);
        (levels, r)
    }

    /// [`run_clocks`] with the threads' latency changing: from time `t` on
    /// the capture thread takes `take_late(t)` seconds later and the mixer
    /// wakes `push_late(t)` seconds later (a load change, an audio server's
    /// quantum change). The sample counts, so the echo's true alignment, do
    /// not move. Also returns the drift read at after every second.
    fn run_latency(
        seconds: usize,
        ppm: f64,
        take_late: impl Fn(f64) -> f64,
        push_late: impl Fn(f64) -> f64,
    ) -> (Vec<f64>, Vec<f64>, EchoReference) {
        let clock = Virtual::new();
        let r = EchoReference::with_clock(Arc::new(clock.clone()));
        let rate = 1.0 + ppm * 1e-6;
        let mut pushed = 0usize;
        let mut levels = Vec::new();
        let mut drifts = Vec::new();
        let mut late = 0x9e37_79b9u32;
        let frame = vec![0.25f32; 1920];
        let mut out = [0.0f32; APM_FRAME];
        for k in 0..seconds * 50 {
            let t = (k + 1) as f64 * 0.020;
            // every push due by then, at its own time
            while ((pushed + 960) as f64) <= (t * RATE * rate) {
                let at = pushed as f64 / (RATE * rate);
                clock.set(at + push_late(at));
                r.push_stereo(&frame);
                pushed += 960;
            }
            late ^= late << 13;
            late ^= late >> 17;
            late ^= late << 5;
            clock.set(t + (late % 5000) as f64 * 1e-6 + take_late(t));
            r.take(&mut out);
            r.take(&mut out);
            if (k + 1).is_multiple_of(50) {
                let s = r.lock();
                levels.push(s.buf.len() as f64 - s.frac);
                drifts.push(s.stats.drift_ppm);
            }
        }
        (levels, drifts, r)
    }

    /// Review R1: on one clock (a laptop's own microphone and speakers) a
    /// thread that wakes a millisecond or more later for good, or for ten
    /// seconds, stepped the gap; the line through it read as 70-650 ppm,
    /// and the wrong drift never went back to 0. Now no step, up or down,
    /// early or late, by either thread, is ever read as drift.
    #[test]
    fn a_latency_step_on_one_clock_is_not_drift() {
        let after = |at: f64, s: f64| move |t: f64| if t >= at { s } else { 0.0 };
        let during = |from: f64, s: f64| {
            move |t: f64| {
                if (from..from + 10.0).contains(&t) {
                    s
                } else {
                    0.0
                }
            }
        };
        // the harness's push schedule leaves a frame unfilled at the start
        let (_, _, plain) = run_latency(180, 0.0, |_| 0.0, |_| 0.0);
        let plain = plain.stats();
        println!("no latency change: {plain:?}");
        let mut cases: Vec<(String, Vec<f64>, ReferenceStats)> = Vec::new();
        for at in [6.0, 9.0, 12.0, 20.0] {
            for ms in [1.0, 2.5, 4.5, -1.0, -4.5] {
                let (_, d, r) = run_latency(180, 0.0, after(at, ms * 1e-3), |_| 0.0);
                cases.push((format!("takes {ms} ms later from {at} s"), d, r.stats()));
                let (_, d, r) = run_latency(180, 0.0, |_| 0.0, after(at, ms * 1e-3));
                cases.push((format!("mixer {ms} ms later from {at} s"), d, r.stats()));
            }
        }
        let (_, d, r) = run_latency(180, 0.0, during(60.0, 1e-3), |_| 0.0);
        cases.push(("takes 1 ms later for 10 s".into(), d, r.stats()));
        let (_, d, r) = run_latency(180, 0.0, |_| 0.0, during(60.0, 2e-3));
        cases.push(("mixer 2 ms later for 10 s".into(), d, r.stats()));
        for (what, drifts, st) in &cases {
            assert!(
                drifts.iter().all(|&d| d == 0.0),
                "{what}: read as drift {:?} ({st:?})",
                drifts.iter().find(|&&d| d != 0.0)
            );
            // read as it came: exactly what the reference without the step read
            assert_eq!(st.zero_filled, plain.zero_filled, "{what}: {st:?}");
            assert!(st.steps >= 1, "{what}: the step was not seen ({st:?})");
            println!("{what}: {} steps", st.steps);
        }
    }

    /// Scheduling noise alone on one clock: the mixer wakes 0-3 ms after its
    /// callback, the capture thread takes 0-5 ms late and one take in a
    /// hundred another 10 ms. Never read as drift.
    #[test]
    fn scheduling_jitter_on_one_clock_is_not_drift() {
        for seed in 1..=8u32 {
            let rng = std::cell::Cell::new(0x9e37_79b9u32 ^ seed.wrapping_mul(0x85eb_ca6b));
            let next = || {
                let mut x = rng.get();
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                rng.set(x);
                x
            };
            let (_, drifts, r) = run_latency(
                300,
                0.0,
                |_| if next() % 100 == 0 { 0.010 } else { 0.0 },
                |_| (next() % 3000) as f64 * 1e-6,
            );
            assert!(
                drifts.iter().all(|&d| d == 0.0),
                "seed {seed}: read as drift {:?} ({:?})",
                drifts.iter().find(|&&d| d != 0.0),
                r.stats()
            );
        }
    }

    /// Review R1, the other way round: a real drift is still found, as fast,
    /// and followed through the same latency steps.
    #[test]
    fn a_drift_is_still_found_through_latency_steps() {
        for ppm in [100.0, -100.0] {
            let (_, plain, _) = run_latency(600, ppm, |_| 0.0, |_| 0.0);
            let (levels, drifts, r) = run_latency(
                600,
                ppm,
                |t| if t >= 30.0 { 2.5e-3 } else { 0.0 },
                |t| {
                    if (90.0..100.0).contains(&t) {
                        2e-3
                    } else {
                        0.0
                    }
                },
            );
            let lock = |d: &[f64]| d.iter().position(|&d| d != 0.0);
            println!(
                "{ppm} ppm: locked after {:?} s (no steps: {:?} s), at 60 s {:.1}, at 600 s {:.2} ppm, {:?}",
                lock(&drifts).map(|s| s + 1),
                lock(&plain).map(|s| s + 1),
                drifts[59],
                drifts[599],
                r.stats()
            );
            assert!(lock(&drifts).is_some_and(|s| s < 20), "{ppm}: {drifts:?}");
            assert!(
                lock(&plain).is_some_and(|s| s < 15),
                "{ppm} without steps: {plain:?}"
            );
            assert!((drifts[599] - ppm).abs() < 2.0, "{ppm}: {:?}", r.stats());
            // the level holds from a minute on
            let (lo, hi) = levels[60..]
                .iter()
                .fold((f64::MAX, f64::MIN), |(a, b), &l| (a.min(l), b.max(l)));
            assert!(hi - lo < 1500.0, "{ppm} ppm: level {lo:.0}..{hi:.0}");
        }
    }

    #[test]
    fn matched_clocks_keep_the_plain_queue() {
        let (levels, r) = run_clocks(120, 0.0);
        assert_eq!(r.stats().drift_ppm, 0.0);
        assert_eq!(r.lock().ratio, 1.0);
        assert_eq!(r.stats().cap_drops, 0);
        let (lo, hi) = levels[5..]
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), &l| (a.min(l), b.max(l)));
        assert!(hi - lo <= 960.0, "the level moved {lo}..{hi}");
    }

    /// FA-2 F3: +100 ppm walked the queued reference 4.8 samples a second,
    /// past the echo after lead/drift seconds. Now the drift is measured
    /// and the level stays put for an hour.
    #[test]
    fn a_faster_speaker_clock_no_longer_walks_the_reference() {
        for ppm in [100.0, -100.0, 30.0, -500.0] {
            let (levels, r) = run_clocks(3600, ppm);
            let st = r.stats();
            assert!(
                (st.drift_ppm - ppm).abs() < 0.05 * ppm.abs(),
                "{ppm} ppm measured as {}",
                st.drift_ppm
            );
            // after the fit has settled (one minute), the level holds
            let settled = &levels[60..];
            let (lo, hi) = settled
                .iter()
                .fold((f64::MAX, f64::MIN), |(a, b), &l| (a.min(l), b.max(l)));
            assert!(hi - lo < 1500.0, "{ppm} ppm: level {lo:.0}..{hi:.0}");
            assert_eq!(st.cap_drops, 0, "{ppm} ppm: {st:?}");
            // one stretch of silence at the start (before the fit) at most
            assert!(st.zero_filled < 4_800, "{ppm} ppm: {st:?}");
        }
    }

    /// FA-2 F4: a capture rebuilt after a device error found up to half a
    /// second queued. The cap drops what rises 40 ms over the level after
    /// the clear, and the clear starts everything afresh.
    #[test]
    fn a_reference_that_piles_up_is_capped() {
        let clock = Virtual::new();
        let r = EchoReference::with_clock(Arc::new(clock.clone()));
        let frame = vec![0.1f32; 1920];
        let mut out = [0.0f32; APM_FRAME];
        let mut t = 0.0;
        // two seconds in step
        for _ in 0..100 {
            t += 0.02;
            clock.set(t);
            r.push_stereo(&frame);
            r.take(&mut out);
            r.take(&mut out);
        }
        // the microphone stalls for 300 ms while the mixer keeps pushing
        for _ in 0..15 {
            t += 0.02;
            clock.set(t);
            r.push_stereo(&frame);
        }
        assert!(r.lock().buf.len() >= 300 * 48);
        for _ in 0..100 {
            t += 0.02;
            clock.set(t);
            r.push_stereo(&frame);
            r.take(&mut out);
            r.take(&mut out);
        }
        let st = r.stats();
        assert_eq!(st.cap_drops, 1, "{st:?}");
        assert!(r.lock().buf.len() < 2 * 960, "{}", r.lock().buf.len());
    }

    /// A clear (new speakers, a rebuilt microphone) rebuilds the canceller.
    #[test]
    fn a_cleared_reference_restarts_the_canceller() {
        let r = EchoReference::default();
        let mut aec = EchoCanceller::new();
        let mut f = [0.0f32; 960];
        aec.process(&r, &mut f);
        assert_eq!(aec.generation, Some(r.generation()));
        r.clear();
        aec.process(&r, &mut f);
        assert_eq!(aec.generation, Some(r.generation()));
    }

    #[test]
    fn the_interpolator_is_exact_on_its_points() {
        assert_eq!(hermite(0.1, 0.2, 0.3, 0.4, 0.0), 0.2);
        // a straight line stays straight
        assert!((hermite(0.0, 1.0, 2.0, 3.0, 0.5) - 1.5).abs() < 1e-6);
    }
}
