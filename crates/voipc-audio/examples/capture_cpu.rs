//! capture_cpu: CPU time of the capture chain's echo canceller and noise
//! suppressor per 20 ms frame (1.15 T2.2/T2.7/T2.11). The voice bench runs in
//! virtual time and has no CPU numbers; this does, on this machine, one job.
//!
//!   cargo run --release --example capture_cpu -p voipc-audio
//!   (under target/heavy.lock, nothing else running)
//!
//! Rows:
//! - `aec <rate>/<blocks>`: sonora built as echo.rs builds it (AEC3 + AGC2,
//!   mono 48 kHz in and out) at the internal rate and AEC3 filter length
//!   named; 1.14 shipped 32 kHz / 13 blocks. A far end plays into a 0.3 s
//!   room, the near end talks over it half the time.
//! - `product EchoCanceller`: echo.rs as built now, with the reference read
//!   plain (matched clocks) and resampled (+100 ppm).
//! - `rnnoise`: nnnoiseless as denoise.rs fed it in 1.14 (no guard), and the
//!   product `Denoiser`, on speech, on exact zeros after speech (a muted or
//!   gated microphone) and on exact zeros from the start.
//!
//! Prints mean, p50 and p99 in µs per 20 ms frame.
#![cfg(not(target_os = "android"))]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use voipc_audio::clock::Clock;
use voipc_audio::denoise::Denoiser;
use voipc_audio::echo::{EchoCanceller, EchoReference};

const FRAME: usize = 960;
const SECONDS: usize = 30;

/// Speech-like noise in syllable bursts (about -20 dBFS while talking).
struct Talk {
    rng: u64,
    lp: [f32; 2],
    n: u64,
    period: f32,
}
impl Talk {
    fn new(seed: u64, period: f32) -> Self {
        Self {
            rng: seed,
            lp: [0.0; 2],
            n: 0,
            period,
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
        let syl = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 4.0 * t).sin();
        let on = if (t % self.period) < self.period * 0.5 {
            1.0
        } else {
            0.0
        };
        self.lp[1] * 1.2 * syl * on
    }
}

/// The far end (stereo pushes) and the microphone (echo + near end).
fn scene() -> (Vec<f32>, Vec<f32>) {
    let n = SECONDS * 48_000;
    let mut far = Talk::new(0x2545_f491_4f6c_dd1d, 6.0);
    let mut near = Talk::new(0x9e37_79b9_7f4a_7c15, 9.0);
    let far: Vec<f32> = (0..n).map(|_| far.next()).collect();
    // a 0.3 s exponential room, 60 ms after the mix, -9 dB
    let taps: Vec<(usize, f32)> = (0..60)
        .map(|k| {
            (
                48 * 60 + k * 240,
                0.35 * (-(k as f32) * 0.005 * 240.0 / 14.4).exp(),
            )
        })
        .collect();
    let mic: Vec<f32> = (0..n)
        .map(|i| {
            let e: f32 = taps
                .iter()
                .filter(|(d, _)| i >= *d)
                .map(|(d, g)| far[i - d] * g)
                .sum();
            e + 0.5 * near.next()
        })
        .collect();
    (far, mic)
}

fn stats(v: &mut [f64]) -> (f64, f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    (mean, v[v.len() / 2], v[v.len() * 99 / 100])
}

fn row(name: &str, v: &mut [f64]) {
    let (mean, p50, p99) = stats(v);
    println!("{name:>44}: mean {mean:>6.1}  p50 {p50:>6.1}  p99 {p99:>6.1} µs/frame");
}

fn sonora_apm(rate48: bool, blocks: Option<usize>) -> sonora::AudioProcessing {
    use sonora::config::{EchoCanceller as Aec3, GainController2, MaxProcessingRate};
    let mut config = sonora::Config {
        echo_canceller: Some(Aec3::default()),
        gain_controller2: Some(GainController2::default()),
        ..Default::default()
    };
    config.pipeline.maximum_internal_processing_rate = if rate48 {
        MaxProcessingRate::Rate48kHz
    } else {
        MaxProcessingRate::Rate32kHz
    };
    let mut b = sonora::AudioProcessing::builder()
        .config(config)
        .capture_config(sonora::StreamConfig::new(48_000, 1))
        .render_config(sonora::StreamConfig::new(48_000, 1));
    if let Some(n) = blocks {
        let mut c = sonora::config::EchoCanceller3Config::default();
        c.filter.refined.length_blocks = n;
        c.filter.coarse.length_blocks = n;
        b = b.echo_canceller3_config(c);
    }
    b.build()
}

fn bench_sonora(far: &[f32], mic: &[f32], rate48: bool, blocks: usize) -> Vec<f64> {
    let mut apm = sonora_apm(rate48, (blocks != 13).then_some(blocks));
    let mut out = [0.0f32; 480];
    let mut rout = [0.0f32; 480];
    let mut times = Vec::new();
    for (k, (f, m)) in far
        .as_chunks::<FRAME>()
        .0
        .iter()
        .zip(mic.as_chunks::<FRAME>().0.iter())
        .enumerate()
    {
        let t = Instant::now();
        for (fc, mc) in f
            .as_chunks::<480>()
            .0
            .iter()
            .zip(m.as_chunks::<480>().0.iter())
        {
            let _ = apm.process_render_f32(&[&fc[..]], &mut [&mut rout]);
            let _ = apm.process_capture_f32(&[&mc[..]], &mut [&mut out]);
            std::hint::black_box(&out);
        }
        if k >= 50 {
            times.push(t.elapsed().as_secs_f64() * 1e6);
        }
    }
    times
}

#[derive(Clone)]
struct Virtual(Instant, Arc<AtomicU64>);
impl Clock for Virtual {
    fn now(&self) -> Instant {
        self.0 + Duration::from_nanos(self.1.load(Ordering::Relaxed))
    }
}

fn bench_product(far: &[f32], mic: &[f32], ppm: f64) -> Vec<f64> {
    let clock = Virtual(Instant::now(), Arc::default());
    let reference = EchoReference::with_clock(Arc::new(clock.clone()));
    let mut aec = EchoCanceller::new();
    let rate = 1.0 + ppm * 1e-6;
    let mut pushed = 0usize;
    let mut frame = [0.0f32; FRAME];
    let mut times = Vec::new();
    for (k, m) in mic.as_chunks::<FRAME>().0.iter().enumerate() {
        let t = (k + 1) as f64 * 0.02;
        while ((pushed + FRAME) as f64) <= t * 48_000.0 * rate && pushed + FRAME <= far.len() {
            clock.1.store(
                (pushed as f64 / (48_000.0 * rate) * 1e9) as u64,
                Ordering::Relaxed,
            );
            let st: Vec<f32> = far[pushed..pushed + FRAME]
                .iter()
                .flat_map(|&s| [s, s])
                .collect();
            reference.push_stereo(&st);
            pushed += FRAME;
        }
        clock
            .1
            .store((t * 1e9) as u64 + 1_000_000, Ordering::Relaxed);
        frame.copy_from_slice(m);
        let t0 = Instant::now();
        aec.process(&reference, &mut frame);
        if k >= 50 {
            times.push(t0.elapsed().as_secs_f64() * 1e6);
        }
    }
    let st = reference.stats();
    println!(
        "    (reference at {ppm} ppm: read at {:.1} ppm, {} zero-filled)",
        st.drift_ppm, st.zero_filled
    );
    times
}

/// nnnoiseless exactly as denoise.rs called it in 1.14 (no guard).
fn rnnoise_raw(input: &[f32]) -> Vec<f64> {
    let mut st = nnnoiseless::DenoiseState::new();
    let mut i16buf = [0.0f32; 480];
    let mut out = [0.0f32; 480];
    let mut times = Vec::new();
    for (k, f) in input.as_chunks::<FRAME>().0.iter().enumerate() {
        let t = Instant::now();
        for c in f.as_chunks::<480>().0.iter() {
            for (d, s) in i16buf.iter_mut().zip(c) {
                *d = s * 32767.0;
            }
            std::hint::black_box(st.process_frame(&mut out, &i16buf));
        }
        if k >= 50 {
            times.push(t.elapsed().as_secs_f64() * 1e6);
        }
    }
    times
}

fn rnnoise_product(input: &[f32]) -> Vec<f64> {
    let mut d = Denoiser::new();
    let mut buf = [0.0f32; FRAME];
    let mut times = Vec::new();
    for (k, f) in input.as_chunks::<FRAME>().0.iter().enumerate() {
        buf.copy_from_slice(f);
        let t = Instant::now();
        std::hint::black_box(d.process(&mut buf));
        if k >= 50 {
            times.push(t.elapsed().as_secs_f64() * 1e6);
        }
    }
    times
}

fn main() {
    let (far, mic) = scene();
    println!("== echo canceller (AEC3 + AGC2), {SECONDS} s, per 20 ms frame ==");
    for (rate48, blocks) in [(false, 13), (true, 13), (false, 26), (true, 26)] {
        let mut v = bench_sonora(&far, &mic, rate48, blocks);
        row(
            &format!("aec {} kHz / {blocks} blocks", if rate48 { 48 } else { 32 }),
            &mut v,
        );
    }
    for ppm in [0.0, 100.0] {
        let mut v = bench_product(&far, &mic, ppm);
        row(
            &format!("product EchoCanceller, speaker {ppm:+} ppm"),
            &mut v,
        );
    }

    println!("== RNNoise, per 20 ms frame ==");
    // speech for 10 s, then exact zeros for 20 s (a muted microphone)
    let mut speech_then_zeros = mic.clone();
    for s in &mut speech_then_zeros[10 * 48_000..] {
        *s = 0.0;
    }
    let zeros = vec![0.0f32; SECONDS * 48_000];
    let split = 10 * 50 - 50; // frames measured before the zeros start
    for (name, f) in [
        ("1.14 (no guard)", rnnoise_raw as fn(&[f32]) -> Vec<f64>),
        (
            "product Denoiser",
            rnnoise_product as fn(&[f32]) -> Vec<f64>,
        ),
    ] {
        let mut a = f(&mic);
        row(&format!("{name}, speech"), &mut a);
        let v = f(&speech_then_zeros);
        let mut z = v[split..].to_vec();
        row(&format!("{name}, zeros after speech"), &mut z);
        let mut zz = f(&zeros);
        row(&format!("{name}, zeros from the start"), &mut zz);
    }
}
