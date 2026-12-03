//! Mic privacy for push-to-talk on a chain kept open between presses (1.15,
//! T2.4). The rule settled in 1.14: nothing captured while the key is up, or
//! before a press, may leave the device. Push-to-talk used to keep it by
//! running the capture only while the key was down; now the chain stays
//! open and `voice_send::PttGate` gates by capture time, so these tests run
//! the gate the way the app's capture thread does (network.rs
//! `spawn_capture_encode_task`): device callbacks stamped with their capture
//! time (`capture::push_input` + `StampWriter`), whole frames out of the
//! ring, the key's edges read after the samples, `process_gated`, `on_air`,
//! then the encoder or `hold`. Time is virtual: callbacks of 10 ms, captured
//! at their index, delivered 2 ms after their last sample; the capture
//! thread wakes every 5 ms.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ringbuf::traits::Split;
use voipc_audio::capture::{push_input, CAPTURE_BUFFER_SIZE};
use voipc_audio::voice_send::{
    capture_stamps, on_air, CaptureChain, FrameAssembler, FrameEncoder, KeyLog, MicControls,
    PttGate, SendMode, StampReader, StampWriter, APM_DELAY, KEY_MARGIN, RNNOISE_DELAY,
};

const FS: f64 = 48_000.0;
const CB: usize = 480;

struct Mic;
impl MicControls for Mic {
    fn noise_suppression(&self) -> bool {
        true
    }
    fn vad_threshold_db(&self) -> f32 {
        -40.0
    }
    fn sender_lane(&self) -> u32 {
        0
    }
}

/// What reached the encoder, in order.
struct Rec(Rc<RefCell<Vec<Vec<f32>>>>);
impl FrameEncoder for Rec {
    fn encode(&mut self, pcm: &[f32]) -> anyhow::Result<Vec<u8>> {
        self.0.borrow_mut().push(pcm.to_vec());
        Ok(vec![0xf8; 120])
    }
}

struct Rig {
    t0: Instant,
    chain: CaptureChain<Rec>,
    encoded: Rc<RefCell<Vec<Vec<f32>>>>,
    /// The first input index of each encoded frame, in order.
    sent_at: Vec<u64>,
    gate: PttGate,
    keys: KeyLog,
    writer: StampWriter,
    stamps: StampReader,
    prod: ringbuf::HeapProd<f32>,
    cons: ringbuf::HeapCons<f32>,
    frame: FrameAssembler,
    next: u64,
    was_on_air: bool,
    /// Input index of the frame whose verdict ended the transmission.
    eots: Vec<u64>,
    mono: Vec<f32>,
    resampled: Vec<f32>,
}

impl Rig {
    fn new(echo: bool) -> Self {
        let encoded = Rc::new(RefCell::new(Vec::new()));
        let mut chain = CaptureChain::new(Rec(encoded.clone()), -40.0);
        if echo {
            chain = chain.with_echo(Arc::new(voipc_audio::echo::EchoReference::default()));
        }
        let (writer, stamps) = capture_stamps();
        let (prod, cons) = ringbuf::HeapRb::<f32>::new(CAPTURE_BUFFER_SIZE).split();
        let keys = KeyLog::new();
        let held = keys.begin();
        Self {
            t0: Instant::now(),
            chain,
            encoded,
            sent_at: Vec::new(),
            gate: PttGate::new(held),
            keys,
            writer,
            stamps,
            prod,
            cons,
            frame: FrameAssembler::new(960),
            next: 0,
            was_on_air: false,
            eots: Vec::new(),
            mono: Vec::new(),
            resampled: Vec::new(),
        }
    }

    fn at(&self, s: f64) -> Instant {
        self.t0 + Duration::from_secs_f64(s)
    }

    /// Run `mic` (captured from t = 0) through the loop, with the key edges
    /// `keys` (seconds, down?) coming in at their times.
    fn run(&mut self, mic: &[f32], keys: &[(f64, bool)]) {
        let callbacks = mic.len() / CB;
        let end = callbacks as f64 * CB as f64 / FS + 0.05;
        let (mut k, mut key, mut poll) = (0usize, 0usize, 0.0f64);
        while poll < end {
            let t_cb = if k < callbacks {
                ((k + 1) * CB) as f64 / FS + 0.002
            } else {
                f64::MAX
            };
            let t_key = keys.get(key).map_or(f64::MAX, |e| e.0);
            if t_key <= t_cb && t_key <= poll {
                self.keys.set_at(keys[key].1, self.at(t_key));
                key += 1;
            } else if t_cb <= poll {
                // the device callback: its first sample was captured at k*10 ms
                let at = self.at((k * CB) as f64 / FS);
                let n = push_input(
                    &mut self.prod,
                    &mic[k * CB..(k + 1) * CB],
                    1,
                    1.0,
                    &mut None,
                    &mut self.mono,
                    &mut self.resampled,
                );
                self.writer.stamp(at, n);
                k += 1;
            } else {
                self.poll();
                poll += 0.005;
            }
        }
    }

    fn poll(&mut self) {
        while self.frame.fill(&mut self.cons) {
            let start = self.next;
            self.next += 960;
            // the edges after the samples, as the app reads them
            let mut edges = Vec::new();
            self.keys.take(&mut edges);
            for e in edges {
                self.gate.edge(e);
            }
            let pcm = self.frame.frame_mut();
            let f =
                self.chain
                    .process_gated(pcm, &mut Mic, &mut self.gate, &mut self.stamps, start);
            let on = on_air(SendMode::PushToTalk, &f, false);
            if on != self.was_on_air {
                self.was_on_air = on;
                if !on {
                    self.eots.push(start);
                }
            }
            if on {
                self.chain.limit(pcm);
                self.sent_at.push(start);
                self.chain.encode(pcm).unwrap();
            } else {
                self.chain.hold(f.fx);
            }
            self.frame.clear();
        }
    }

    /// Everything that reached the encoder, placed at its input index.
    fn sent(&self, len: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; len + 960];
        for (start, pcm) in self.sent_at.iter().zip(self.encoded.borrow().iter()) {
            let s = *start as usize;
            if s + 960 <= out.len() {
                out[s..s + 960].copy_from_slice(pcm);
            }
        }
        out
    }
}

fn tone(n: usize, hz: f64, amp: f32) -> Vec<f32> {
    (0..n)
        .map(|i| (amp as f64 * (2.0 * std::f64::consts::PI * hz * i as f64 / FS).sin()) as f32)
        .collect()
}

/// The level of `hz` in `x`, in dBFS of a full-scale sine: a Hann-windowed
/// DFT bin, so a loud tone elsewhere does not leak into it.
fn tone_db(x: &[f32], hz: f64) -> f64 {
    let n = x.len() as f64;
    let w = 2.0 * std::f64::consts::PI * hz / FS;
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (i, &v) in x.iter().enumerate() {
        let h = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n).cos();
        re += h * v as f64 * (w * i as f64).cos();
        im -= h * v as f64 * (w * i as f64).sin();
    }
    // the Hann window's coherent gain is 0.5
    20.0 * (4.0 * (re * re + im * im).sqrt() / n).max(1e-12).log10()
}

/// Above 300 Hz (the speech band; under it the canceller's high-pass filter
/// rings for a while after any cut, a transient of its own state).
fn speech_band_db(x: &[f32]) -> f64 {
    let n = x.len();
    let mut e = 0.0f64;
    for k in 1..n / 2 {
        let hz = k as f64 * FS / n as f64;
        if hz < 300.0 {
            continue;
        }
        let w = 2.0 * std::f64::consts::PI * k as f64 / n as f64;
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, &v) in x.iter().enumerate() {
            re += v as f64 * (w * i as f64).cos();
            im -= v as f64 * (w * i as f64).sin();
        }
        e += 2.0 * (re * re + im * im) / (n as f64 * n as f64);
    }
    10.0 * e.max(1e-24).log10()
}

fn floor_noise(n: usize) -> Vec<f32> {
    let mut s = 0x9e37_79b9u32;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s as f32 / u32::MAX as f32 - 0.5) * 2e-5
        })
        .collect()
}

/// (1) A tone played only while the key is up never leaves: no frame is
/// encoded while the key is up, and what goes out after the press holds no
/// trace of it. Both desktop chains (with the canceller, and without: the
/// bench's `--diag no-aec`).
#[test]
fn a_tone_while_the_key_is_up_never_leaves() {
    for echo in [true, false] {
        let n = 48_000 * 3;
        let press = 1.5;
        let p = (press * FS) as usize;
        // a loud 1 kHz tone up to the press, near-silence after it
        let mut mic = tone(n, 1000.0, 0.5);
        mic[p..].copy_from_slice(&floor_noise(n - p));
        let mut rig = Rig::new(echo);
        rig.run(&mic, &[(press, true), (2.5, false)]);
        let delay = rig.chain.delay() as usize;

        // nothing encoded before the press came out of the chain
        let first = *rig.sent_at.first().expect("the press sent nothing");
        assert!(
            first as usize + 960 > p + delay,
            "echo={echo}: a frame went out at {first} before the press ({p})"
        );
        let sent = rig.sent(n);
        // the frames before the press's aligned point are silent, exactly
        assert!(sent[..p + delay].iter().all(|&s| s == 0.0), "echo={echo}");
        // after it: the tone is gone, in the first frame and in all of it
        let after = &sent[p + delay..p + delay + 960];
        let t1 = tone_db(after, 1000.0);
        let band = speech_band_db(after);
        let all = tone_db(&sent[p + delay..(2.5 * FS) as usize], 1000.0);
        println!("echo={echo}: first frame after the press: 1 kHz {t1:.1} dBFS, >300 Hz {band:.1} dBFS; whole press 1 kHz {all:.1} dBFS");
        assert!(
            t1 < -80.0,
            "echo={echo}: the tone rode into the press at {t1:.1} dBFS"
        );
        assert!(band < -70.0, "echo={echo}: {band:.1} dBFS above 300 Hz");
        assert!(
            all < -90.0,
            "echo={echo}: {all:.1} dBFS of the tone in the press"
        );
    }
}

/// (1b) The same with the key pressed and released several times: between
/// presses nothing goes out, and each press starts clean.
#[test]
fn between_presses_nothing_goes_out() {
    let n = 48_000 * 6;
    // tone A while the key is up, tone B while it is down
    let a = tone(n, 1000.0, 0.5);
    let b = tone(n, 2500.0, 0.3);
    let presses = [(1.0, 1.8), (2.6, 2.75), (3.5, 4.6)];
    let mut mic = a.clone();
    let keys: Vec<(f64, bool)> = presses
        .iter()
        .flat_map(|&(d, u)| [(d, true), (u, false)])
        .collect();
    for &(d, u) in &presses {
        let (s, e) = ((d * FS) as usize, (u * FS) as usize);
        mic[s..e].copy_from_slice(&b[s..e]);
    }
    let mut rig = Rig::new(true);
    rig.run(&mic, &keys);
    let delay = rig.chain.delay() as usize;
    let sent = rig.sent(n);
    for (i, &(d, u)) in presses.iter().enumerate() {
        let (s, e) = ((d * FS) as usize + delay, (u * FS) as usize + delay);
        // inside the press, past its first and before its last 20 ms
        // the press's first 40 ms, where the chain's spread would put it
        let a_start = tone_db(&sent[s..s + 1920], 1000.0);
        println!("press {i}: tone A in its first 40 ms {a_start:.1} dBFS");
        assert!(a_start < -80.0, "press {i}: tone A at {a_start:.1} dBFS");
        let mid = &sent[s + 960..e - 960];
        assert!(tone_db(mid, 2500.0) > -20.0, "press {i} sent its own voice");
        let a_in = tone_db(&sent[s..e], 1000.0);
        assert!(a_in < -80.0, "press {i}: tone A at {a_in:.1} dBFS");
    }
    // between the presses (and before the first): exactly nothing
    let gaps = [(0.0, 1.0), (1.8, 2.6), (2.75, 3.5), (4.6, 5.9)];
    for (g0, g1) in gaps {
        // from the end of the previous press's tail
        let s = (g0 * FS) as usize + delay + 2 * 960;
        let e = (g1 * FS) as usize + delay;
        if s < e {
            assert!(
                sent[s..e].iter().all(|&x| x == 0.0),
                "between {g0} and {g1}"
            );
        }
    }
    assert_eq!(rig.eots.len(), presses.len(), "one end per press");
}

/// (3) A release mid-word: what was captured before the release goes out
/// (the flush), nothing captured after it does, then the end. Tone A until
/// the release, tone B after it, the release 3 ms into a frame.
#[test]
fn a_release_mid_word_sends_only_what_was_before_it() {
    for echo in [true, false] {
        let n = 48_000 * 3;
        let release = 1.5 + 0.003;
        let r = (release * FS) as usize;
        let mut mic = tone(n, 440.0, 0.4);
        mic[r..].copy_from_slice(&tone(n - r, 2700.0, 0.4)[..]);
        let mut rig = Rig::new(echo);
        rig.run(&mic, &[(0.5, true), (release, false)]);
        let delay = rig.chain.delay() as usize;
        let sent = rig.sent(n);
        // Nothing captured after the release reached what went out: the
        // same run with silence after the release sends the same, bit for bit
        let mut quiet = mic.clone();
        quiet[r..].fill(0.0);
        let mut control = Rig::new(echo);
        control.run(&quiet, &[(0.5, true), (release, false)]);
        assert_eq!(rig.sent_at, control.sent_at, "echo={echo}");
        assert!(
            sent == control.sent(n),
            "echo={echo}: audio after the release went out"
        );
        // A goes out up to the release's margin: its last 10 ms before that
        let close = r - (KEY_MARGIN.as_secs_f64() * FS) as usize;
        let tail = &sent[close + delay - 480..close + delay];
        let a = tone_db(tail, 440.0);
        assert!(a > -12.0, "echo={echo}: A's last 10 ms at {a:.1} dBFS");
        // and the end follows within two frames of the last audio out
        let eot = *rig.eots.first().expect("no end");
        let last_out = *rig.sent_at.last().unwrap();
        assert_eq!(
            eot,
            last_out + 960,
            "echo={echo}: the end right after the flush"
        );
        assert!(
            (eot as usize) < close + delay + 2 * 960,
            "echo={echo}: the end at {eot}, the release at {close}"
        );
        // and nothing after it
        assert_eq!(rig.eots.len(), 1);
    }
}

/// The chain delay the gate assumes is what the product chain does, and
/// never less (a gate that assumed less would open on audio from before the
/// press): the cross-correlation's peak, on white noise and on a voiced
/// signal (whose low end the high-pass filter delays more).
#[test]
fn the_gate_knows_the_chain_delay() {
    for echo in [true, false] {
        let n = 48_000 * 4;
        let mut s = 0x1234_5678u32;
        let noise: Vec<f32> = (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s as f32 / u32::MAX as f32 - 0.5) * 0.3
            })
            .collect();
        // and a voiced one, 140 Hz with harmonics: the high-pass filter
        // delays the low end more than white noise shows
        let voiced: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f64 / FS;
                let env = 0.6 + 0.4 * (t * 2.0 * std::f64::consts::PI * 3.0).sin();
                (0.2 * env
                    * (1..12)
                        .map(|h| {
                            (t * 140.0 * h as f64 * 2.0 * std::f64::consts::PI).sin() / h as f64
                        })
                        .sum::<f64>()) as f32
            })
            .collect();
        let assumed = if echo {
            APM_DELAY + RNNOISE_DELAY
        } else {
            RNNOISE_DELAY
        };
        let mut worst = 0i64;
        for x in [&noise, &voiced] {
            let rec = Rc::new(RefCell::new(Vec::new()));
            let mut chain = CaptureChain::new(Rec(rec), -40.0);
            if echo {
                chain = chain.with_echo(Arc::new(voipc_audio::echo::EchoReference::default()));
            }
            assert_eq!(chain.delay(), assumed);
            let mut y = Vec::new();
            for f in x.chunks(960) {
                let mut pcm = f.to_vec();
                chain.process(&mut pcm, &mut Mic);
                y.extend_from_slice(&pcm);
            }
            let best = (0..1500usize)
                .max_by(|&a, &b| {
                    let c = |lag: usize| -> f64 {
                        (96_000..n - 3000)
                            .map(|i| x[i] as f64 * y[i + lag] as f64)
                            .sum()
                    };
                    c(a).partial_cmp(&c(b)).unwrap()
                })
                .unwrap() as i64;
            println!("echo={echo}: measured {best}");
            worst = worst.max(best);
        }
        assert!(
            assumed >= worst && assumed - worst <= 8,
            "echo={echo}: {worst} vs {assumed}"
        );
    }
}
