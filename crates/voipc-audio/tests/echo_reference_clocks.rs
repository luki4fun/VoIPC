//! The echo reference between the speaker's clock and the microphone's, with
//! the real canceller (1.15, FA-2 F3/F4/F5). The mixer pushes 20 ms frames
//! at the speaker's clock, the capture thread takes 10 ms per chunk at the
//! microphone's, late by up to 5 ms (its poll). Before 1.15 a +100 ppm pair
//! lost the canceller for good after lead/drift seconds (1000 s at a 100 ms
//! lead), -100 ppm punched 20 ms of silence into the reference every 200 s,
//! and a capture rebuilt after a device error read up to half a second
//! behind its echo until the next capture start.
//!
//! The hour-long cases run the canceller for 1300 s and 600 s, too slow for
//! an unoptimized build: `cargo test --release -p voipc-audio --test
//! echo_reference_clocks -- --include-ignored --nocapture`.
#![cfg(not(target_os = "android"))]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use voipc_audio::clock::Clock;
use voipc_audio::echo::{EchoCanceller, EchoReference};

/// Virtual time for the reference's stamps.
#[derive(Clone)]
struct Virtual {
    base: Instant,
    ns: Arc<AtomicU64>,
}
impl Virtual {
    fn new() -> Self {
        Self {
            base: Instant::now(),
            ns: Arc::default(),
        }
    }
    fn set(&self, s: f64) {
        self.ns.store((s * 1e9) as u64, Ordering::Relaxed);
    }
}
impl Clock for Virtual {
    fn now(&self) -> Instant {
        self.base + Duration::from_nanos(self.ns.load(Ordering::Relaxed))
    }
}

/// Speech-like far end: low-passed noise in syllable bursts, about -20 dBFS.
struct Far {
    rng: u64,
    lp: [f32; 2],
    n: u64,
}
impl Far {
    fn new() -> Self {
        Self {
            rng: 0x2545_f491_4f6c_dd1d,
            lp: [0.0; 2],
            n: 0,
        }
    }
    fn next(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        let w = (self.rng >> 40) as f32 / (1u64 << 24) as f32 - 0.5;
        self.lp[0] += 0.33 * (w - self.lp[0]);
        self.lp[1] += 0.33 * (self.lp[0] - self.lp[1]);
        let t = self.n as f32 / 48_000.0;
        self.n += 1;
        // 4 Hz syllables, a 1.5 s pause every 6 s
        let syl = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
        let talk = if (t % 6.0) < 4.5 { 1.0 } else { 0.0 };
        self.lp[1] * 1.2 * syl * talk
    }
}

fn hermite(x: &[f32], pos: f64) -> f32 {
    let i = pos.floor() as isize;
    let t = (pos - i as f64) as f32;
    let at = |k: isize| -> f32 {
        if k < 0 || k as usize >= x.len() {
            0.0
        } else {
            x[k as usize]
        }
    };
    let (y0, y1, y2, y3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + y1
}

/// `seconds` of a call. The speakers play the mix `lead_ms` after it was
/// mixed, at a clock `ppm` faster than the microphone's; the echo is half as
/// loud as the far end. At `stall` = (from s, for s) the microphone delivers
/// nothing (a dead device) while the mixer keeps pushing; `restart` says
/// whether the app then clears the reference, as 1.15 does. Returns the
/// ERLE in dB per 10 s window.
fn call(
    seconds: usize,
    ppm: f64,
    lead_ms: f64,
    stall: Option<(f64, f64)>,
    restart: bool,
) -> Vec<f64> {
    call_late(seconds, ppm, lead_ms, stall, restart, &|_| 0.0, &|_| 0.0)
}

/// [`call`] with the threads' wake-up moved: from time `t` on the capture
/// thread takes `take_late(t)` seconds later and the mixer pushes
/// `push_late(t)` seconds later. The sample counts do not move.
fn call_late(
    seconds: usize,
    ppm: f64,
    lead_ms: f64,
    stall: Option<(f64, f64)>,
    restart: bool,
    take_late: &dyn Fn(f64) -> f64,
    push_late: &dyn Fn(f64) -> f64,
) -> Vec<f64> {
    let clock = Virtual::new();
    let reference = EchoReference::with_clock(Arc::new(clock.clone()));
    let mut aec = EchoCanceller::new();
    let mut far = Far::new();
    let mut played: Vec<f32> = Vec::with_capacity(seconds * 48_100);
    let mut pushed = 0usize;
    let rate = 1.0 + ppm * 1e-6;
    let lead = lead_ms * 48.0;
    let mut erle = Vec::new();
    let (mut e_mic, mut e_out) = (0.0f64, 0.0f64);
    let mut frame = [0.0f32; 960];
    let mut late = 0x9e37_79b9u32;
    // microphone samples skipped by the dead device (it resumes in time)
    let mut skipped = 0usize;
    let mut was_dead = false;
    for k in 0..seconds * 50 {
        let t = (k + 1) as f64 * 0.020;
        // Every mix due by now, stamped when the speaker asked for it
        while ((pushed + 960) as f64) <= t * 48_000.0 * rate {
            let at = pushed as f64 / (48_000.0 * rate);
            clock.set(at + push_late(at));
            let f: Vec<f32> = (0..960).map(|_| far.next()).collect();
            reference.push_stereo(&f.iter().flat_map(|&s| [s, s]).collect::<Vec<_>>());
            played.extend_from_slice(&f);
            pushed += 960;
        }
        let dead = stall.is_some_and(|(from, len)| t > from && t <= from + len);
        if dead {
            skipped += 960;
            was_dead = true;
            continue;
        }
        if std::mem::take(&mut was_dead) && restart {
            reference.clear();
        }
        // The microphone hears speaker sample m*rate - lead at its sample m
        for (i, s) in frame.iter_mut().enumerate() {
            let m = (k * 960 + i) as f64;
            *s = 0.5 * hermite(&played, m * rate - lead);
        }
        let mic = frame;
        late ^= late << 13;
        late ^= late >> 17;
        late ^= late << 5;
        clock.set(t + (late % 5000) as f64 * 1e-6 + take_late(t));
        aec.process(&reference, &mut frame);
        e_mic += mic.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
        e_out += frame.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
        if (k + 1 - skipped / 960).is_multiple_of(500) {
            erle.push(10.0 * (e_mic.max(1e-12) / e_out.max(1e-12)).log10());
            e_mic = 0.0;
            e_out = 0.0;
        }
    }
    erle
}

/// FA-2 F4: a capture rebuilt after a device error (300 ms dead while the
/// mixer kept pushing) cancels again once it clears the reference; without
/// the clear the reference sits behind its echo (the defect's control).
#[test]
fn a_rebuilt_microphone_cancels_again() {
    let fixed = call(31, 0.0, 100.0, Some((5.0, 0.3)), true);
    println!("rebuilt, reference cleared: ERLE per 10 s {fixed:.1?}");
    assert!(
        *fixed.last().unwrap() > 25.0,
        "no cancellation after the rebuild: {fixed:?}"
    );
    // Without the clear, the cap drops the 300 ms piled up a second later
    let capped = call(31, 0.0, 100.0, Some((5.0, 0.3)), false);
    println!("rebuilt, not cleared (the cap alone): ERLE per 10 s {capped:.1?}");
    assert!(
        *capped.last().unwrap() > 25.0,
        "the cap did not catch the pile-up: {capped:?}"
    );
}

/// Review R1: on one clock (a laptop's own microphone and speakers) the
/// capture thread taking 1 ms later from 12 s on, and the mixer waking 2 ms
/// earlier from 25 s on, were read as 70-650 ppm of drift and cost the
/// canceller 15-45 dB for minutes. The echo's alignment never moved, so the
/// canceller's output must be exactly the one without the latency change.
#[test]
fn a_latency_step_on_one_clock_leaves_the_canceller_alone() {
    let plain = call(40, 0.0, 100.0, None, true);
    let stepped = call_late(
        40,
        0.0,
        100.0,
        None,
        true,
        &|t| if t >= 12.0 { 1e-3 } else { 0.0 },
        &|t| if t >= 25.0 { -2e-3 } else { 0.0 },
    );
    println!("one clock, ERLE per 10 s: {plain:.1?}; with the latency steps {stepped:.1?}");
    assert_eq!(plain, stepped);
    assert!(plain[1..].iter().all(|&e| e > 40.0), "{plain:?}");
}

/// FA-2 F3/F5: +100 ppm. ERLE stays up for longer than lead/drift (1000 s
/// at a 100 ms lead), where the queue used to pass the echo for good.
#[test]
#[ignore = "1300 s of AEC3: run with --release --include-ignored"]
fn a_faster_speaker_clock_no_longer_loses_the_echo() {
    let e = call(1300, 100.0, 100.0, None, true);
    let at = |s: usize| e[s / 10];
    println!(
        "+100 ppm, 100 ms lead: ERLE dB at 60 s {:.1}, 300 s {:.1}, 600 s {:.1}, 900 s {:.1}, 1000 s {:.1}, 1100 s {:.1}, 1290 s {:.1}",
        at(60), at(300), at(600), at(900), at(1000), at(1100), at(1290)
    );
    println!("+100 ppm windows {e:.1?}");
    let worst = e[6..].iter().cloned().fold(f64::INFINITY, f64::min);
    assert!(
        worst > 30.0,
        "the canceller lost the echo: worst window {worst:.1} dB"
    );
}

/// FA-2 F3: -100 ppm. No whole frames of silence punched into the
/// reference any more, so no window loses the echo.
#[test]
#[ignore = "600 s of AEC3: run with --release --include-ignored"]
fn a_slower_speaker_clock_no_longer_punches_holes() {
    let e = call(600, -100.0, 100.0, None, true);
    println!("-100 ppm windows {e:.1?}");
    let worst = e.iter().skip(3).cloned().fold(f64::INFINITY, f64::min);
    let best = e.iter().skip(3).cloned().fold(f64::NEG_INFINITY, f64::max);
    println!(
        "-100 ppm, 100 ms lead: ERLE per 10 s after 30 s: worst {worst:.1} dB, best {best:.1} dB"
    );
    assert!(worst > 30.0, "drift still costs the echo: worst {worst:.1}");
}
