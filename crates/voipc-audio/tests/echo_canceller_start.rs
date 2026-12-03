//! How fast a fresh echo canceller finds a reverberant room (1.15 review R2).
//! Every push-to-talk press starts a new canceller, and every delay change
//! (the drift lock's step back, a cap drop) puts AEC3 back into its initial
//! phase, so the first seconds are a large share of the time on the air.
//! The 104 ms filter (T2.7) adapts at half the step of AEC3's default 52 ms
//! one; going over to it after AEC3's default 2.5 s of far-end speech sent
//! 12-38 dB more echo 5-10 s into every start on the voice bench.
#![cfg(not(target_os = "android"))]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use voipc_audio::echo::{EchoCanceller, EchoReference};

/// The call's own time: the test runs many times faster than real time
/// (in a release build about 20x), and the reference's reader times its
/// pushes and takes. On the wall clock every take then looked like a burst
/// and the drift fit read nonsense, so the result depended on how fast the
/// build ran (a release build failed where debug passed).
struct Virtual {
    base: Instant,
    ns: Arc<AtomicU64>,
}
impl voipc_audio::clock::Clock for Virtual {
    fn now(&self) -> Instant {
        self.base + Duration::from_nanos(self.ns.load(Ordering::Relaxed))
    }
}

/// xorshift64 → uniform in [-0.5, 0.5).
struct Rng(u64);
impl Rng {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64 - 0.5
    }
    fn gauss(&mut self) -> f64 {
        (0..12).map(|_| self.uniform()).sum()
    }
}

/// Speech-like far end: a voiced pulse train (pitch gliding 100-220 Hz)
/// through two formants that move per syllable, plus a little breath, in 4 Hz
/// syllables with a 1.5 s pause every 6 s, about -20 dBFS. Coloured like
/// speech: an adaptive filter converges on it far slower than on noise.
fn far_end(samples: usize, seed: u64) -> Vec<f32> {
    let mut rng = Rng(0x2545_f491_4f6c_dd1d ^ seed);
    let fs = 48_000.0;
    let mut phase = 0.0f64;
    // two resonators (y = x + a1 y1 + a2 y2)
    let mut f1 = [0.0f64; 2];
    let mut f2 = [0.0f64; 2];
    (0..samples)
        .map(|n| {
            let t = n as f64 / fs;
            let syl = (t * 4.0).floor();
            let pitch = 100.0 + 120.0 * (0.5 + 0.5 * (t * 0.7).sin());
            phase += pitch / fs;
            let pulse = if phase >= 1.0 {
                phase -= 1.0;
                1.0
            } else {
                0.0
            };
            let x = pulse + 0.02 * rng.uniform();
            let res = |y: &mut [f64; 2], f: f64, bw: f64, x: f64| {
                let r = (-std::f64::consts::PI * bw / fs).exp();
                let a1 = 2.0 * r * (2.0 * std::f64::consts::PI * f / fs).cos();
                let v = x + a1 * y[0] - r * r * y[1];
                y[1] = y[0];
                y[0] = v;
                v * (1.0 - r)
            };
            let fa = 400.0 + 400.0 * ((syl * 1.7).sin() * 0.5 + 0.5);
            let fb = 1100.0 + 1200.0 * ((syl * 2.3).cos() * 0.5 + 0.5);
            let v = res(&mut f1, fa, 80.0, x) + 0.5 * res(&mut f2, fb, 120.0, x);
            let env = 0.5 + 0.5 * (2.0 * std::f64::consts::PI * 4.0 * t).sin();
            let talk = if t % 6.0 < 4.5 { 1.0 } else { 0.0 };
            (v * 1.5 * env * talk) as f32
        })
        .collect()
}

/// A living room as the voice bench models it: the direct path, then a
/// noise tail falling 60 dB in 0.3 s at half the direct path's energy, the
/// whole at -9 dB. Sparse (one tap in 6) to keep the test quick unoptimized;
/// still a tail far longer than either filter.
fn room(seed: u64) -> Vec<(usize, f32)> {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ (seed * 7919));
    let len = (0.3 * 48_000.0) as usize;
    let mut taps: Vec<(usize, f64)> = vec![(0, 1.0)];
    for i in (6..len).step_by(6) {
        let t = i as f64 / 48_000.0;
        taps.push((i, rng.gauss() * (-6.9078 * t / 0.3).exp()));
    }
    let tail: f64 = taps[1..].iter().map(|(_, v)| v * v).sum();
    let k = (0.5 / tail).sqrt();
    for (_, v) in taps.iter_mut().skip(1) {
        *v *= k;
    }
    let e: f64 = taps.iter().map(|(_, v)| v * v).sum();
    let g = (10f64.powf(-0.9) / e).sqrt();
    taps.into_iter().map(|(i, v)| (i, (v * g) as f32)).collect()
}

/// ERLE in dB per 5 s window of a fresh canceller: the speakers play the
/// far end, the microphone hears it through the room 60 ms later.
fn start(seconds: usize, seed: u64) -> Vec<f64> {
    let total = seconds * 48_000;
    let far = far_end(total, seed);
    let lead = 48 * 60;
    let taps = room(seed);
    let mic: Vec<f32> = (0..total)
        .map(|n| {
            taps.iter()
                .filter(|&&(i, _)| n >= lead + i)
                .map(|&(i, h)| h * far[n - lead - i])
                .sum()
        })
        .collect();
    let ns = Arc::new(AtomicU64::new(0));
    let reference = EchoReference::with_clock(Arc::new(Virtual {
        base: Instant::now(),
        ns: ns.clone(),
    }));
    let mut aec = EchoCanceller::new();
    let mut out = mic.clone();
    let mut windows = Vec::new();
    let (mut e_mic, mut e_out) = (0.0f64, 0.0f64);
    for k in 0..total / 960 {
        let r = k * 960..(k + 1) * 960;
        let played: Vec<f32> = far[r.clone()].iter().flat_map(|&s| [s, s]).collect();
        reference.push_stereo(&played);
        aec.process(&reference, &mut out[r.clone()]);
        ns.fetch_add(20_000_000, Ordering::Relaxed);
        e_mic += mic[r.clone()]
            .iter()
            .map(|&s| (s as f64).powi(2))
            .sum::<f64>();
        e_out += out[r].iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
        if (k + 1) % 250 == 0 {
            windows.push(10.0 * (e_mic.max(1e-12) / e_out.max(1e-12)).log10());
            e_mic = 0.0;
            e_out = 0.0;
        }
    }
    windows
}

/// Review R2: 5-10 s after a start the long filter was still converging
/// (AEC3's default go-over after 2.5 s of far-end speech: 20.3 / 21.0 / 26.5
/// / 52.2 dB per 5 s window here). AEC3's fast 52 ms start filter now runs
/// for 8 s of far-end speech, which starts as fast as 1.14's 52 ms filter
/// did; the long one takes over later.
///
/// Two talkers and rooms (seed 0 is the one R2 measured), and from 5 s on
/// every window over 40 dB (T2.7-R, 1.15 wave 4): with the call's own
/// clock the result is the same in a debug and a release build. Seed 0:
/// 20.4 / 52.3 / 52.9 / 40.9 dB; seed 1: 18.0 / 52.9 / 53.7 / 52.3 dB.
/// Start filters as long as the long ones (26 blocks) were tried and are
/// slower: 31.8 and 38.8 dB at 5-10 s.
#[test]
fn a_fresh_canceller_finds_a_reverberant_room_as_fast_as_before() {
    for seed in [0, 1] {
        let w = start(20, seed);
        println!("seed {seed}: ERLE per 5 s window after a start: {w:.1?}");
        assert!(w[1] > 45.0, "seed {seed}, 5-10 s after the start: {w:.1?}");
        assert!(w[1..].iter().all(|&e| e > 40.0), "seed {seed}: {w:.1?}");
    }
}
