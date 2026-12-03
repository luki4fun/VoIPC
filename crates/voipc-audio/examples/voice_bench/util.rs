//! Small self-contained helpers: a seeded RNG, a WAV reader/writer, an FFT
//! convolution and a fractional-delay interpolator. No new dependencies.

use std::cell::Cell;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The bench's virtual time (nanoseconds, shared with the event loop), as the
/// product's `Clock`: a fixed base instant plus the virtual offset, so the
/// jitter buffer's cooldown and decay, a lane's idle prune and the mixer's
/// statistics window all run on simulated time.
#[derive(Clone)]
pub struct VClock {
    base: Instant,
    ns: Rc<Cell<u64>>,
}

impl VClock {
    pub fn new(ns: Rc<Cell<u64>>) -> Self {
        Self {
            base: Instant::now(),
            ns,
        }
    }

    /// Virtual nanoseconds since the start.
    pub fn ns(&self) -> u64 {
        self.ns.get()
    }
}

impl voipc_audio::clock::Clock for VClock {
    fn now(&self) -> Instant {
        self.base + Duration::from_nanos(self.ns.get())
    }
}

/// The same virtual time for product code that needs a `Send + Sync` clock
/// (the echo reference stamps the mixer's pushes and the canceller's takes):
/// the event loop stores every step here too.
pub struct SyncClock {
    base: Instant,
    ns: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl SyncClock {
    pub fn new(ns: std::sync::Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self {
            base: Instant::now(),
            ns,
        }
    }
}

impl voipc_audio::clock::Clock for SyncClock {
    fn now(&self) -> Instant {
        self.base + Duration::from_nanos(self.ns.load(std::sync::atomic::Ordering::Relaxed))
    }
}

// ── RNG ──────────────────────────────────────────────────────────────────

/// xorshift64* — deterministic per seed, good enough for scheduling.
#[derive(Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        // splitmix64 the seed so that 0, 1, 2 … give unrelated streams
        let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        Self(z | 1)
    }
    /// A child stream: the same seed always forks the same children.
    pub fn fork(&mut self, tag: u64) -> Rng {
        Rng::new(self.next_u64() ^ tag.wrapping_mul(0xA24B_AED4_963E_E407))
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in [0, 1).
    pub fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.f64()
    }
    /// Uniform integer in [lo, hi].
    pub fn int(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next_u64() % ((hi - lo + 1) as u64)) as i64
    }
    pub fn chance(&mut self, p: f64) -> bool {
        self.f64() < p
    }
    /// Standard normal (Box-Muller).
    pub fn gauss(&mut self) -> f64 {
        let u1 = self.f64().max(1e-300);
        let u2 = self.f64();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

// ── WAV ──────────────────────────────────────────────────────────────────

/// Read a mono (or first channel of a multichannel) PCM16 / PCM24 / PCM32 /
/// float32 WAV. Returns (samples, sample rate).
pub fn read_wav(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut bytes = Vec::new();
    BufReader::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(format!("{}: not a RIFF/WAVE file", path.display()));
    }
    let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    let u32_at =
        |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let mut pos = 12;
    let (mut fmt, mut channels, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32_at(pos + 4) as usize;
        let body = pos + 8;
        if id == b"fmt " {
            fmt = u16_at(body);
            channels = u16_at(body + 2);
            rate = u32_at(body + 4);
            bits = u16_at(body + 14);
            if fmt == 0xFFFE && size >= 26 {
                fmt = u16_at(body + 24); // WAVE_FORMAT_EXTENSIBLE sub-format
            }
        } else if id == b"data" {
            let end = (body + size).min(bytes.len());
            let data = &bytes[body..end];
            let ch = channels.max(1) as usize;
            let bps = (bits / 8) as usize;
            let frames = data.len() / (bps * ch);
            let mut out = Vec::with_capacity(frames);
            for f in 0..frames {
                let o = f * bps * ch;
                let s = match (fmt, bits) {
                    (1, 16) => i16::from_le_bytes([data[o], data[o + 1]]) as f32 / 32768.0,
                    (1, 24) => {
                        let v = i32::from_le_bytes([0, data[o], data[o + 1], data[o + 2]]) >> 8;
                        v as f32 / 8_388_608.0
                    }
                    (1, 32) => {
                        i32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]) as f32
                            / 2_147_483_648.0
                    }
                    (3, 32) => f32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]),
                    _ => {
                        return Err(format!(
                            "{}: unsupported WAV fmt {fmt}/{bits}",
                            path.display()
                        ))
                    }
                };
                out.push(s);
            }
            return Ok((out, rate));
        }
        pos = body + size + (size & 1);
    }
    Err(format!("{}: no data chunk", path.display()))
}

/// Write a mono WAV: float32 when `float`, else PCM16 (clamped, rounded).
pub fn write_wav(path: &Path, samples: &[f32], rate: u32, float: bool) -> std::io::Result<()> {
    let (fmt, bits) = if float { (3u16, 32u16) } else { (1, 16) };
    let bps = (bits / 8) as u32;
    let data_len = samples.len() as u32 * bps;
    let mut w = BufWriter::new(File::create(path)?);
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_len).to_le_bytes())?;
    w.write_all(b"WAVEfmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&fmt.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?;
    w.write_all(&rate.to_le_bytes())?;
    w.write_all(&(rate * bps).to_le_bytes())?;
    w.write_all(&(bps as u16).to_le_bytes())?;
    w.write_all(&bits.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_len.to_le_bytes())?;
    for &s in samples {
        if float {
            w.write_all(&s.to_le_bytes())?;
        } else {
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            w.write_all(&v.to_le_bytes())?;
        }
    }
    w.flush()
}

// ── FFT convolution ──────────────────────────────────────────────────────

/// In-place iterative radix-2 complex FFT (`inverse` scales by 1/n).
fn fft(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = 2.0 * std::f64::consts::PI / len as f64 * if inverse { 1.0 } else { -1.0 };
        let (wr, wi) = (ang.cos(), ang.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f64, 0.0f64);
            for k in 0..len / 2 {
                let a = start + k;
                let b = a + len / 2;
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let ncr = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = ncr;
            }
        }
        len <<= 1;
    }
    if inverse {
        let s = 1.0 / n as f64;
        for v in re.iter_mut().chain(im.iter_mut()) {
            *v *= s;
        }
    }
}

/// Linear convolution `x * h` (length x.len() + h.len() - 1), overlap-add.
pub fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
    let block = 1usize << 15;
    let n = (block + h.len()).next_power_of_two();
    let mut hr = vec![0.0f64; n];
    let mut hi = vec![0.0f64; n];
    for (d, &s) in hr.iter_mut().zip(h) {
        *d = s as f64;
    }
    fft(&mut hr, &mut hi, false);
    let mut out = vec![0.0f32; x.len() + h.len() - 1];
    let mut start = 0;
    while start < x.len() {
        let end = (start + block).min(x.len());
        let mut re = vec![0.0f64; n];
        let mut im = vec![0.0f64; n];
        for (d, &s) in re.iter_mut().zip(&x[start..end]) {
            *d = s as f64;
        }
        fft(&mut re, &mut im, false);
        for k in 0..n {
            let (a, b) = (re[k], im[k]);
            re[k] = a * hr[k] - b * hi[k];
            im[k] = a * hi[k] + b * hr[k];
        }
        fft(&mut re, &mut im, true);
        for k in 0..(end - start + h.len() - 1) {
            if start + k < out.len() {
                out[start + k] += re[k] as f32;
            }
        }
        start = end;
    }
    out
}

/// Value of `x` at fractional index `pos`: integer positions are exact, others
/// go through a 32-tap Blackman-windowed sinc (only drift scenes need it).
pub fn interp(x: &[f32], pos: f64) -> f32 {
    let i = pos.floor();
    let frac = pos - i;
    let i = i as i64;
    let at = |k: i64| -> f32 {
        if k < 0 || k as usize >= x.len() {
            0.0
        } else {
            x[k as usize]
        }
    };
    if frac.abs() < 1e-9 {
        return at(i);
    }
    const HALF: i64 = 16;
    let mut acc = 0.0f64;
    for k in -HALF + 1..=HALF {
        let t = k as f64 - frac; // distance from pos
        let sinc = if t.abs() < 1e-12 {
            1.0
        } else {
            (std::f64::consts::PI * t).sin() / (std::f64::consts::PI * t)
        };
        let w = {
            let u = (t + HALF as f64) / (2.0 * HALF as f64); // 0..1 across the window
            let tau = 2.0 * std::f64::consts::PI * u;
            0.42 - 0.5 * tau.cos() + 0.08 * (2.0 * tau).cos()
        };
        acc += at(i + k) as f64 * sinc * w;
    }
    acc as f32
}

/// 100 Hz high-pass at 48 kHz (two cascaded 2nd-order Butterworth
/// sections, forward only): onset finding for the onset-cut injection.
pub fn highpass100(x: &[f32]) -> Vec<f32> {
    let w0 = 2.0 * std::f64::consts::PI * 100.0 / 48_000.0;
    let q = std::f64::consts::FRAC_1_SQRT_2;
    let alpha = w0.sin() / (2.0 * q);
    let cw = w0.cos();
    let a0 = 1.0 + alpha;
    let b = [
        (1.0 + cw) / 2.0 / a0,
        -(1.0 + cw) / a0,
        (1.0 + cw) / 2.0 / a0,
    ];
    let a = [-2.0 * cw / a0, (1.0 - alpha) / a0];
    let mut y: Vec<f64> = x.iter().map(|&v| v as f64).collect();
    for _ in 0..2 {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for v in y.iter_mut() {
            let x0 = *v;
            let y0 = b[0] * x0 + b[1] * x1 + b[2] * x2 - a[0] * y1 - a[1] * y2;
            x2 = x1;
            x1 = x0;
            y2 = y1;
            y1 = y0;
            *v = y0;
        }
    }
    y.into_iter().map(|v| v as f32).collect()
}

/// Frame RMS in dBFS.
pub fn level_db(x: &[f32]) -> f32 {
    if x.is_empty() {
        return -120.0;
    }
    let e = x.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / x.len() as f64;
    (10.0 * e.max(1e-12).log10()) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convolution_matches_direct() {
        let mut r = Rng::new(1);
        let x: Vec<f32> = (0..70_000).map(|_| r.gauss() as f32).collect();
        let h: Vec<f32> = (0..300).map(|_| r.gauss() as f32).collect();
        let y = convolve(&x, &h);
        for &n in &[0usize, 5, 299, 40_000, 70_298] {
            let mut d = 0.0f64;
            for k in 0..h.len() {
                if n >= k && n - k < x.len() {
                    d += x[n - k] as f64 * h[k] as f64;
                }
            }
            assert!((d - y[n] as f64).abs() < 1e-3, "{n}: {d} vs {}", y[n]);
        }
    }
}
