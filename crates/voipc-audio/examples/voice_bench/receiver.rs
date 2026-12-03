//! The receive side of the bench: the app's mix loop as a driver around the
//! PRODUCT code, in virtual time.
//!
//! Product code driven here (crates/voipc-audio):
//! - `voice_mix::Lane`: the jitter buffer (clock injected), decode, FEC/PLC,
//!   the EOT drain and reset, surplus shedding with its crossfades, the lane's
//!   `SourceChain`; `push_voice` / `end_of_transmission` from the receive path;
//!   `is_active` for the 60 s idle prune.
//! - `voice_mix::Playout`: the cushion from the device's callbacks (1 s
//!   statistics windows over the process-wide playback stats), the stereo
//!   limiter, the echo-reference hand-over, the per-channel resampler.
//! - `voice_mix::wake`: mix while there is room under the cushion.
//! - `playback::playback_ring` (200 ms ring, 100 ms prime) and
//!   `playback::fill_output` (the device callback: partial-read fade,
//!   underrun and request statistics, the first callback not noted).
//!
//! What this file still models, as the app's driver does (`mix_thread.rs`,
//! the mixer's own thread since 1.15): the loop order (top: statistics roll +
//! cushion; wait, reading the cushion again at every wake; mix one frame),
//! one source rendered FLAT with no effect, the virtual device's callbacks,
//! and the bench's own instrumentation (counters, marks placed at their
//! output sample, the B3 mixer-stall control).
//!
//! Not modelled: spatial placement, effects, layers, deafen, the settings
//! test voice, device restarts, the decode-error log, the SDK. Sources are a
//! BTreeMap (the app's HashMap order only matters with several talkers).

use std::collections::{BTreeMap, VecDeque};

use ringbuf::traits::{Consumer, Observer};
use voipc_audio::jitter::PopKind;
use voipc_audio::playback::{fill_output, playback_ring};
use voipc_audio::spatial::{Effect, FLAT};
use voipc_audio::voice_mix::{wake, Lane, LaneEvents, LaneFrame, Playout, Wake};

use crate::util::VClock;

const FRAME: usize = voipc_protocol::voice::OPUS_FRAME_SIZE;

#[derive(Clone, Debug)]
pub struct Device {
    pub name: String,
    pub rate: u32,
    /// Frames per steady-state callback.
    pub period: usize,
    /// Frames the first callback asks for (ALSA: its whole 100 ms buffer).
    pub first: usize,
}

impl Device {
    pub fn parse(s: &str) -> Option<Self> {
        let (rate, period, first) = match s {
            // WASAPI-like: 10 ms, no outsized first ask
            "d480" => (48_000, 480, 480),
            // ALSA/PipeWire-like: the first callback takes the 100 ms buffer
            "d1024" => (48_000, 1024, 4800),
            "d2048" => (48_000, 2048, 4800),
            "d3072" => (48_000, 3072, 4800),
            // A 44.1 kHz device (resampled by the mixer)
            "d441" => (44_100, 1024, 4410),
            _ => return None,
        };
        Some(Self {
            name: s.into(),
            rate,
            period,
            first,
        })
    }
}

#[derive(Default, Debug, Clone)]
pub struct RCounters {
    pub packets_in: u64,
    pub eots_in: u64,
    pub sources_created: u64,
    pub frames_ready: u64,
    pub frames_lost: u64,
    pub fec: u64,
    /// Of `fec`, frames rebuilt from a later packet's DRED.
    pub dred: u64,
    pub plc_gap: u64,
    pub stall_plc: u64,
    pub resync_plc: u64,
    pub rebuffers: u64,
    pub eot_resets: u64,
    pub sheds: u64,
    pub shed_kept_second: u64,
    pub decode_errors: u64,
    pub mixed_frames: u64,
    pub callbacks: u64,
    pub underrun_partial: u64,
    pub underrun_empty: u64,
    /// Partial or empty reads right after audible output (> -50 dBFS over
    /// the last 2.5 ms): the ones a listener can hear.
    pub underrun_audible: u64,
    pub underrun_warn_seconds: u64,
    pub clipped_out_samples: u64,
    pub ring_push_short: u64,
}

pub struct Stat {
    pub min: f64,
    pub max: f64,
    sum: f64,
    n: u64,
}
impl Default for Stat {
    fn default() -> Self {
        Self {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            sum: 0.0,
            n: 0,
        }
    }
}
impl Stat {
    pub fn add(&mut self, v: f64) {
        self.min = self.min.min(v);
        self.max = self.max.max(v);
        self.sum += v;
        self.n += 1;
    }
    pub fn json(&self) -> serde_json::Value {
        if self.n == 0 {
            return serde_json::json!(null);
        }
        serde_json::json!({"min": self.min, "avg": self.sum / self.n as f64, "max": self.max})
    }
}

pub struct Receiver {
    clock: VClock,
    /// B3 negative controls (NOT the product): skip decode_fec, and windows
    /// [start, end) in ns during which the mixer task does not run (as if
    /// blocked on a lock or starved by the scheduler); the device keeps
    /// calling back and drains the ring.
    pub no_fec: bool,
    pub mixer_stalls: Vec<(u64, u64)>,
    pub mixer_stalled_callbacks: u64,
    /// The last callback came up short (bench bookkeeping, for the
    /// `underrun_resume` mark at the first full read after it).
    was_short: bool,
    sources: BTreeMap<u32, Lane<VClock>>,
    prod: ringbuf::HeapProd<f32>,
    cons: ringbuf::HeapCons<f32>,
    out_rate: u32,
    /// The mix loop's state (product code)
    playout: Playout<VClock>,
    cushion: usize,
    first_cb: bool,
    stereo: Vec<f32>,
    /// `fill_output`'s scratch and the device buffer (stereo device)
    scratch: Vec<f32>,
    data: Vec<f32>,
    /// What the device played, mono downmix, at the device rate.
    pub out: Vec<f32>,
    /// Echo-reference pushes (time, stereo frame), when this receiver is the
    /// near end of an echo scene.
    /// (time, samples queued for the device ahead, the frame)
    pub ref_log: Option<Vec<(u64, usize, Vec<f32>)>>,
    // ring position bookkeeping, to place event marks in `out`
    pushed: u64,
    consumed: u64,
    pending: VecDeque<(u64, &'static str)>,
    pub marks: Vec<(u64, &'static str)>,
    pub c: RCounters,
    pub jitter_target: Stat,
    pub jitter_target_per_s: Vec<f64>,
    pub jitter_len: Stat,
    pub cushion_ms: Stat,
    pub ring_ms: Stat,
    pub jitter_counters: voipc_audio::jitter::JitterCounts,
    target_acc: (f64, u64, u64),
}

/// The bench's counters and marks, from what a lane reports.
struct Events<'a> {
    c: &'a mut RCounters,
    marks: Vec<&'static str>,
}

impl LaneEvents for Events<'_> {
    fn ready(&mut self) {
        self.c.frames_ready += 1;
    }
    fn lost(&mut self, kind: PopKind, fec: bool) {
        self.c.frames_lost += 1;
        match kind {
            PopKind::StallPlc => {
                self.c.stall_plc += 1;
                self.marks.push("stall_plc");
            }
            PopKind::LostResync => {
                self.c.resync_plc += 1;
                self.marks.push("resync");
            }
            _ => {}
        }
        if fec {
            self.c.fec += 1;
            if kind == PopKind::LostGap {
                self.marks.push("fec");
            }
        } else if kind == PopKind::LostGap {
            self.c.plc_gap += 1;
            self.marks.push("plc");
        }
    }
    fn dred(&mut self) {
        self.c.dred += 1;
    }
    fn rebuffer(&mut self) {
        self.c.rebuffers += 1;
        self.marks.push("rebuffer");
    }
    fn eot_reset(&mut self) {
        self.c.eot_resets += 1;
    }
    fn surplus(&mut self) {
        self.c.sheds += 1;
        self.marks.push("shed");
    }
    fn surplus_kept_second(&mut self) {
        self.c.shed_kept_second += 1;
    }
}

impl Receiver {
    pub fn new(dev: Device, clock: VClock, log_reference: bool) -> Self {
        let out_rate = dev.rate;
        // The app's ring: ~200 ms of interleaved stereo, primed with 100 ms
        let (prod, cons) = playback_ring(out_rate);
        let pushed = prod.occupied_len() as u64;
        let mut playout = Playout::with_clock(clock.clone());
        // Measurement only (1.15 T1.3 follow-up): another cushion floor than
        // the app's MIN_FILL_FRAMES, e.g. VB_MIN_FILL=2
        if let Some(frames) = std::env::var("VB_MIN_FILL")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            playout.set_min_fill(frames);
        }
        Self {
            playout,
            clock,
            no_fec: false,
            mixer_stalls: Vec::new(),
            mixer_stalled_callbacks: 0,
            was_short: false,
            sources: BTreeMap::new(),
            prod,
            cons,
            out_rate,
            cushion: 0,
            first_cb: true,
            stereo: Vec::new(),
            scratch: Vec::new(),
            data: Vec::new(),
            out: Vec::new(),
            ref_log: log_reference.then(Vec::new),
            pushed,
            consumed: 0,
            pending: VecDeque::new(),
            marks: Vec::new(),
            c: RCounters::default(),
            jitter_target: Stat::default(),
            jitter_target_per_s: Vec::new(),
            jitter_len: Stat::default(),
            cushion_ms: Stat::default(),
            ring_ms: Stat::default(),
            jitter_counters: Default::default(),
            target_acc: (0.0, 0, 0),
        }
    }

    fn now(&self) -> u64 {
        self.clock.ns()
    }

    /// The stream opens (the app's restart path: `start_playback` resets the
    /// process-wide playback stats and hands over the primed ring, then
    /// `Playout::stream_opened`); the mixer mixes the frame it was about to,
    /// then goes back to waiting.
    pub fn open(&mut self) {
        voipc_audio::reset_playback_stats();
        self.playout.stream_opened(self.out_rate);
        self.mix_frame();
        self.outer_top();
    }

    // ── receive path ─────────────────────────────────────────────────────

    pub fn on_voice(&mut self, session: u32, seq: u32, data: Vec<u8>) {
        self.c.packets_in += 1;
        let no_fec = self.no_fec;
        let clock = &self.clock;
        let src = self.sources.entry(session).or_insert_with(|| {
            self.c.sources_created += 1;
            let mut lane = Lane::with_clock(clock.clone()).expect("opus decoder");
            lane.set_fec(!no_fec);
            lane
        });
        src.push_voice(seq, data);
    }

    pub fn on_eot(&mut self, session: u32) {
        self.c.eots_in += 1;
        if let Some(src) = self.sources.get_mut(&session) {
            src.end_of_transmission();
        }
    }

    // ── device ───────────────────────────────────────────────────────────

    /// One device callback (`fill_output`, stereo device), then the wake.
    pub fn on_callback(&mut self, frames: usize) {
        self.c.callbacks += 1;
        let first = std::mem::take(&mut self.first_cb);
        self.ring_ms
            .add(self.cons.occupied_len() as f64 / 2.0 / self.out_rate as f64 * 1000.0);
        // What the device is about to read, before fill_output's fade (bench
        // instrumentation: was the output just before a gap audible?)
        let popped = self.cons.occupied_len().min(frames * 2);
        let pre: Vec<f32> = self.cons.iter().take(popped).copied().collect();
        // The device callback itself (product code), as a stereo device
        self.data.clear();
        self.data.resize(frames * 2, 0.0);
        let read_frames = fill_output(
            &mut self.cons,
            &mut self.data,
            2,
            &mut self.scratch,
            true,
            first,
        );
        debug_assert_eq!(read_frames, popped / 2);
        // Audible = the output just before the gap carried sound
        let tail_level = {
            let pre: Vec<f32> = if read_frames >= 120 {
                pre[2 * (read_frames - 120)..2 * read_frames]
                    .chunks(2)
                    .map(|p| 0.5 * (p[0] + p[1]))
                    .collect()
            } else {
                let mut v: Vec<f32> =
                    self.out[self.out.len().saturating_sub(120 - read_frames)..].to_vec();
                v.extend(
                    pre[..2 * read_frames]
                        .chunks(2)
                        .map(|p| 0.5 * (p[0] + p[1])),
                );
                v
            };
            crate::util::level_db(&pre)
        };
        if read_frames < frames {
            if read_frames > 0 {
                self.c.underrun_partial += 1;
            } else {
                self.c.underrun_empty += 1;
            }
            if tail_level > -50.0 {
                self.c.underrun_audible += 1;
            }
            let idx = self.out.len() as u64 + read_frames as u64;
            self.marks.push((
                idx,
                if read_frames > 0 {
                    "underrun_partial"
                } else {
                    "underrun_empty"
                },
            ));
        }
        if read_frames == frames && std::mem::take(&mut self.was_short) {
            // playback resumes here (no fade-in in the app): mark it so a
            // click at the joint is explained
            self.marks.push((self.out.len() as u64, "underrun_resume"));
        }
        if read_frames < frames {
            self.was_short = true;
        }
        // Place pending marks: ring sample index → output frame index
        let out_before = self.out.len() as u64;
        let consumed_before = self.consumed;
        self.consumed += popped as u64;
        while let Some(&(ring_idx, kind)) = self.pending.front() {
            if ring_idx >= self.consumed {
                break;
            }
            self.pending.pop_front();
            self.marks
                .push((out_before + (ring_idx - consumed_before) / 2, kind));
        }
        for p in self.data.chunks(2) {
            if p[0].abs() > 1.0 || p[1].abs() > 1.0 {
                self.c.clipped_out_samples += 1;
            }
            self.out.push(0.5 * (p[0] + p[1]));
        }
        let now = self.now();
        if self.mixer_stalls.iter().any(|&(a, b)| now >= a && now < b) {
            // B3 control: the mixer is not running; this wake is lost
            self.mixer_stalled_callbacks += 1;
            return;
        }
        self.mixer_wake();
    }

    // ── mixer loop ───────────────────────────────────────────────────────

    /// The device notified: mix while there is room under the cushion, which
    /// the app's mix thread reads again at every wake (`mix_thread.rs`: the
    /// device's callback size counts as it happens, B1-F3).
    fn mixer_wake(&mut self) {
        self.cushion = self.playout.cushion();
        while wake(Some(&self.prod), self.cushion) == Wake::Mix {
            self.mix_frame();
            self.outer_top();
        }
    }

    /// The top of the mixer's outer loop: the stats roll and the cushion.
    fn outer_top(&mut self) {
        if self.playout.stats_due() {
            let gaps = self.playout.roll_stats();
            if gaps > 0 {
                self.c.underrun_warn_seconds += 1;
            }
            // one sample per second of the targets in use
            let (sum, n, _) = self.target_acc;
            self.jitter_target_per_s
                .push(if n > 0 { sum / n as f64 } else { f64::NAN });
            self.target_acc = (0.0, 0, 0);
        }
        self.cushion = self.playout.cushion();
        self.cushion_ms
            .add(self.cushion as f64 / 2.0 / self.out_rate as f64 * 1000.0);
    }

    fn mark(&mut self, kind: &'static str) {
        // The frame being mixed starts at ring sample `pushed`
        self.pending.push_back((self.pushed, kind));
    }

    fn mix_frame(&mut self) {
        self.c.mixed_frames += 1;
        let now = self.now();
        self.stereo.clear();
        self.stereo.resize(FRAME * 2, 0.0);
        self.sources.retain(|_, s| s.is_active());
        let mut ev = Events {
            c: &mut self.c,
            marks: Vec::new(),
        };
        for src in self.sources.values_mut() {
            let pcm = match src.next_frame(&mut ev) {
                LaneFrame::Silent { drained } => {
                    src.chain
                        .stop(&mut self.stereo, Effect::None, drained, 0, 0);
                    continue;
                }
                LaneFrame::Error(_) => {
                    ev.c.decode_errors += 1;
                    continue;
                }
                LaneFrame::Pcm(pcm) => pcm,
            };
            let t = src.jitter().target() as f64;
            self.jitter_target.add(t);
            self.jitter_len.add(src.jitter().len() as f64);
            self.target_acc.0 += t;
            self.target_acc.1 += 1;
            let g = FLAT;
            let vol = 1.0f32; // user volume 1.0 × master 1.0
            src.chain.render(
                &mut self.stereo,
                &pcm,
                (g.l * vol, g.r * vol),
                g.lp_a,
                Effect::None,
                0,
                0,
            );
        }
        for m in std::mem::take(&mut ev.marks) {
            self.mark(m);
        }
        self.jitter_counters = self.sources.values().map(|s| s.jitter().counts()).fold(
            Default::default(),
            |a: voipc_audio::jitter::JitterCounts, b| voipc_audio::jitter::JitterCounts {
                late_discards: a.late_discards + b.late_discards,
                late_resyncs: a.late_resyncs + b.late_resyncs,
                overflow_evictions: a.overflow_evictions + b.overflow_evictions,
                grows: a.grows + b.grows,
                decays: a.decays + b.decays,
                sheds_due: a.sheds_due + b.sheds_due,
            },
        );

        // The end of the frame (product code): limiter, the echo reference
        // (logged with its time, for the echo scene's second pass), the ring
        let ref_log = &mut self.ref_log;
        let (pushed, offered) = self
            .playout
            .finish_frame(&mut self.stereo, Some(&mut self.prod), |played, queued| {
                if let Some(log) = ref_log.as_mut() {
                    log.push((now, queued, played.to_vec()));
                }
            })
            .expect("the bench's stream is always open");
        if pushed < offered {
            self.c.ring_push_short += 1;
        }
        self.pushed += pushed as u64;
    }
}
