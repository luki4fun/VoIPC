//! Scenario inputs: "conversation" tracks built from the VoiceBank-DEMAND
//! test clips, their noisy twins with identical timing, and a synthetic
//! talker that needs no assets.
//!
//! Conversation: a 1 s lead-in, then phrases of 1.5-6 s made of consecutive
//! clips of one speaker (each trimmed to its speech plus 50 ms, 5 ms fades;
//! speech = 10 ms frames over max(peak - 30 dB, floor + 12 dB),
//! 120-300 ms between clips of a phrase), and pauses of 0.3-2.5 s, all
//! seeded. Phrases never get cut: the track ends with silence.
//!
//! Noisy: the same clips from noisy_testset_wav at the same places. The
//! dataset's noisy file is the clean file plus DEMAND noise, sample-aligned,
//! so `noise = noisy - clean` and the speech parts of the noisy track are
//! exactly the noisy clips. Gaps and pauses carry on with that clip's own
//! noise (continued, then restarted, with 10 ms equal-power crossfades at
//! every seam), so the noise never switches off between phrases.

use std::path::{Path, PathBuf};

use crate::util::{read_wav, Rng};

pub const FS: usize = 48_000;

#[derive(Clone, Debug)]
pub struct Phrase {
    pub start: usize,
    pub end: usize,
}

pub struct Track {
    /// What the talker says (the clean reference).
    pub clean: Vec<f32>,
    /// What the microphone gets (clean, or noisy with the same timing).
    pub mic: Vec<f32>,
    pub phrases: Vec<Phrase>,
    /// Clip ids used, in order (for the record).
    pub clips: Vec<String>,
}

struct Clip {
    id: String,
    clean: Vec<f32>,
    noise: Option<Vec<f32>>,
    /// Trimmed speech range inside the clip.
    a: usize,
    b: usize,
}

fn trim(x: &[f32]) -> (usize, usize) {
    let win = FS / 100;
    let lv: Vec<f32> = x.chunks(win).map(crate::util::level_db).collect();
    let peak = lv.iter().cloned().fold(-200.0f32, f32::max);
    // The "clean" clips carry a recording floor near -50 dBFS (p5 -54,
    // p20 -48 over the set): trim at 30 dB under the peak, and at least
    // 12 dB over the clip's own floor, so a phrase starts at its speech.
    let mut sorted = lv.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let floor = sorted[sorted.len() / 20];
    let thr = (peak - 30.0).max(floor + 12.0);
    let first = lv.iter().position(|&l| l > thr).unwrap_or(0);
    let last = lv
        .iter()
        .rposition(|&l| l > thr)
        .unwrap_or(lv.len().saturating_sub(1));
    let margin = FS / 20;
    let a = (first * win).saturating_sub(margin);
    let b = ((last + 1) * win + margin).min(x.len());
    (a, b)
}

fn load_speaker(assets: &Path, speaker: &str, noisy: bool) -> Result<Vec<Clip>, String> {
    let dir = assets.join("clean_testset_wav");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|x| x == "wav")
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(speaker))
        })
        .collect();
    names.sort();
    if names.is_empty() {
        return Err(format!(
            "no clips for speaker {speaker} in {}",
            dir.display()
        ));
    }
    let mut clips = Vec::new();
    for p in names {
        let (clean, rate) = read_wav(&p)?;
        if rate as usize != FS {
            return Err(format!("{}: {rate} Hz, expected 48 kHz", p.display()));
        }
        let noise = if noisy {
            let np = assets
                .join("noisy_testset_wav")
                .join(p.file_name().unwrap());
            let (nz, _) = read_wav(&np)?;
            let n = nz.len().min(clean.len());
            Some((0..n).map(|i| nz[i] - clean[i]).collect())
        } else {
            None
        };
        let (a, b) = trim(&clean);
        clips.push(Clip {
            id: p.file_stem().unwrap().to_string_lossy().into_owned(),
            clean,
            noise,
            a,
            b,
        });
    }
    Ok(clips)
}

/// One stretch of the noise track: `len` samples of clip `clip`'s noise from
/// `src`, placed at `dst`.
struct NoiseChunk {
    dst: usize,
    clip: usize,
    src: usize,
    len: usize,
}

const XFADE: usize = FS / 100; // 10 ms

/// Build a conversation track of `seconds` for one speaker.
pub fn conversation(
    assets: &Path,
    speaker: &str,
    seconds: f64,
    noisy: bool,
    rng: &mut Rng,
    lead_in: f64,
) -> Result<Track, String> {
    let clips = load_speaker(assets, speaker, noisy)?;
    let total = (seconds * FS as f64) as usize;
    let mut clean = vec![0.0f32; total];
    let mut phrases = Vec::new();
    let mut used = Vec::new();
    // (dst, clip index) of every placed speech segment, in order
    let mut placed: Vec<(usize, usize)> = Vec::new();
    let mut pos = (lead_in * FS as f64) as usize;
    let mut ci = rng.int(0, clips.len() as i64 - 1) as usize;
    let fade = FS / 200; // 5 ms
    'outer: loop {
        let target = rng.range(1.5, 6.0);
        // Gather consecutive clips until the phrase is long enough
        let mut parts: Vec<(usize, usize)> = Vec::new(); // (clip, gap before)
        let mut len = 0usize;
        loop {
            let c = &clips[ci % clips.len()];
            let seg = c.b - c.a;
            if seg > 6 * FS {
                ci += 1; // a single clip longer than a phrase: skip it
                continue;
            }
            let gap = if parts.is_empty() {
                0
            } else {
                (rng.range(0.12, 0.30) * FS as f64) as usize
            };
            if !parts.is_empty() && len + gap + seg > 6 * FS {
                break;
            }
            parts.push((ci % clips.len(), gap));
            len += gap + seg;
            ci += 1;
            if len as f64 >= target * FS as f64 {
                break;
            }
        }
        if pos + len + FS / 2 > total {
            break 'outer;
        }
        let start = pos;
        for (k, gap) in parts {
            pos += gap;
            let c = &clips[k];
            let seg = &c.clean[c.a..c.b];
            for (i, &s) in seg.iter().enumerate() {
                let g = if i < fade {
                    0.5 - 0.5 * (std::f32::consts::PI * i as f32 / fade as f32).cos()
                } else if seg.len() - i <= fade {
                    0.5 - 0.5 * (std::f32::consts::PI * (seg.len() - i) as f32 / fade as f32).cos()
                } else {
                    1.0
                };
                clean[pos + i] = s * g;
            }
            placed.push((pos, k));
            used.push(c.id.clone());
            pos += seg.len();
        }
        phrases.push(Phrase { start, end: pos });
        pos += (rng.range(0.3, 2.5) * FS as f64) as usize;
        if pos >= total {
            break;
        }
    }

    let mic = if noisy {
        let mut mic = clean.clone();
        let noise = noise_track(&clips, &placed, total, rng);
        for (m, n) in mic.iter_mut().zip(&noise) {
            *m += *n;
        }
        mic
    } else {
        clean.clone()
    };
    Ok(Track {
        clean,
        mic,
        phrases,
        clips: used,
    })
}

/// The continuous noise under a noisy track (see the module comment).
fn noise_track(clips: &[Clip], placed: &[(usize, usize)], total: usize, rng: &mut Rng) -> Vec<f32> {
    let mut chunks: Vec<NoiseChunk> = Vec::new();
    let noise_of = |k: usize| clips[k].noise.as_ref().unwrap();
    // Lead-in: the first clip's noise, restarted as often as needed
    let mut fill =
        |chunks: &mut Vec<NoiseChunk>, k: usize, mut dst: usize, end: usize, mut src: usize| {
            let n = noise_of(k).len();
            while dst < end {
                if src + XFADE >= n {
                    src = XFADE + rng.int(0, (n / 4) as i64) as usize;
                }
                let len = (n - src).min(end - dst);
                chunks.push(NoiseChunk {
                    dst,
                    clip: k,
                    src,
                    len,
                });
                dst += len;
                src += len;
            }
        };
    if let Some(&(p0, k0)) = placed.first() {
        fill(&mut chunks, k0, 0, p0, XFADE);
    }
    for (i, &(p, k)) in placed.iter().enumerate() {
        let a = clips[k].a;
        let next = placed.get(i + 1).map_or(total, |&(q, _)| q);
        // The speech part: exactly the noisy clip; then the clip's own noise
        // carries on into the gap after it
        fill(&mut chunks, k, p, next, a);
    }
    let mut out = vec![0.0f32; total];
    for (i, ch) in chunks.iter().enumerate() {
        let src = noise_of(ch.clip);
        for j in 0..ch.len {
            out[ch.dst + j] = src[ch.src + j];
        }
        // Equal-power crossfade into this chunk from the previous one's
        // continuation, placed just before the seam (the chunk's own pre-roll)
        if i > 0 {
            let prev = &chunks[i - 1];
            let psrc = noise_of(prev.clip);
            let w = XFADE.min(ch.src).min(ch.dst).min(prev.len);
            for j in 0..w {
                let d = ch.dst - w + j;
                let t = (j as f32 + 0.5) / w as f32;
                let a = (t * std::f32::consts::FRAC_PI_2).sin();
                let b = (t * std::f32::consts::FRAC_PI_2).cos();
                // previous chunk carried on past its end (bounded by its clip)
                let pi = prev.src + (d - prev.dst);
                let pv = if pi < psrc.len() { psrc[pi] } else { 0.0 };
                let nv = src[ch.src - w + j];
                out[d] = pv * b + nv * a;
            }
        }
    }
    out
}

// ── synthetic talker (no assets) ─────────────────────────────────────────

/// Speech-like bursts: voiced syllables (harmonics of a gliding 100-220 Hz
/// f0 shaped by three formant bumps) and unvoiced ones (noise, 2-8 kHz),
/// grouped into 1.5-6 s phrases with 0.3-2.5 s pauses, about -22 dBFS RMS
/// while talking. RNNoise does not take every burst for voice, so a VAD
/// sender with NS on may stay closed on parts of it: use it with
/// `--mode always` or `--ns off` for a gate-independent check.
pub fn synthetic(seconds: f64, rng: &mut Rng, lead_in: f64) -> Track {
    let total = (seconds * FS as f64) as usize;
    let mut clean = vec![0.0f32; total];
    let mut phrases = Vec::new();
    let mut pos = (lead_in * FS as f64) as usize;
    let f0_base = rng.range(100.0, 200.0);
    loop {
        let len = (rng.range(1.5, 6.0) * FS as f64) as usize;
        if pos + len + FS / 2 > total {
            break;
        }
        let start = pos;
        let end = pos + len;
        let mut p = pos;
        while p < end {
            let voiced = rng.chance(0.75);
            let syl = if voiced {
                (rng.range(0.12, 0.25) * FS as f64) as usize
            } else {
                (rng.range(0.06, 0.12) * FS as f64) as usize
            }
            .min(end - p);
            let amp = rng.range(0.6, 1.0);
            let f0a = f0_base * rng.range(0.85, 1.15);
            let f0b = f0a * rng.range(0.9, 1.1);
            let formants = [
                rng.range(300.0, 900.0),
                rng.range(900.0, 2500.0),
                rng.range(2500.0, 3500.0),
            ];
            let attack = FS * 15 / 1000;
            let release = FS * 40 / 1000;
            let mut phase = 0.0f64;
            let mut lp = 0.0f64;
            let mut hp_prev = 0.0f64;
            for i in 0..syl {
                let env = if i < attack {
                    0.5 - 0.5 * (std::f64::consts::PI * i as f64 / attack as f64).cos()
                } else if syl - i < release {
                    0.5 - 0.5 * (std::f64::consts::PI * (syl - i) as f64 / release as f64).cos()
                } else {
                    1.0
                };
                let s = if voiced {
                    let f0 = f0a + (f0b - f0a) * i as f64 / syl as f64;
                    phase += 2.0 * std::f64::consts::PI * f0 / FS as f64;
                    let mut v = 0.0;
                    let mut h = 1;
                    while (h as f64) * f0 < 7_000.0 {
                        let f = h as f64 * f0;
                        let g: f64 = formants
                            .iter()
                            .map(|&fm| 1.0 / (1.0 + ((f - fm) / (0.15 * fm)).powi(2)))
                            .sum::<f64>()
                            + 0.02;
                        v += g * (h as f64 * phase).sin() / (h as f64).sqrt();
                        h += 1;
                    }
                    0.08 * v
                } else {
                    // white → one-pole high-pass ≈ 2 kHz, low-pass ≈ 8 kHz
                    let w = rng.gauss();
                    let hp = w - hp_prev;
                    hp_prev = w;
                    lp += 0.65 * (hp - lp);
                    0.05 * lp
                };
                clean[p + i] = (s * env * amp) as f32;
            }
            p += syl + (rng.range(0.0, 0.06) * FS as f64) as usize;
        }
        phrases.push(Phrase {
            start,
            end: end.min(total),
        });
        pos = end + (rng.range(0.3, 2.5) * FS as f64) as usize;
    }
    // Normalise the talking parts to about -22 dBFS RMS
    let (mut e, mut n) = (0.0f64, 0usize);
    for ph in &phrases {
        for &s in &clean[ph.start..ph.end] {
            e += (s as f64) * (s as f64);
        }
        n += ph.end - ph.start;
    }
    let rms = (e / n.max(1) as f64).sqrt();
    let g = (10f64.powf(-22.0 / 20.0) / rms.max(1e-9)) as f32;
    for s in clean.iter_mut() {
        *s *= g;
    }
    Track {
        mic: clean.clone(),
        clean,
        phrases,
        clips: vec!["synthetic".into()],
    }
}

/// The echo scene's room: direct path plus an exponentially decaying noise
/// tail (amplitude falls 60 dB in `rt60` s), direct-to-reverberant 3 dB, the
/// whole response scaled to an energy gain of `gain_db`.
pub fn room_impulse(rt60: f64, gain_db: f64, rng: &mut Rng) -> Vec<f32> {
    let n = (rt60 * FS as f64) as usize;
    let mut h = vec![0.0f64; n.max(1)];
    h[0] = 1.0;
    let mut tail = 0.0;
    for (i, v) in h.iter_mut().enumerate().skip(1) {
        let t = i as f64 / FS as f64;
        *v = rng.gauss() * (-6.9078 * t / rt60).exp();
        tail += *v * *v;
    }
    // Tail energy = half the direct path's (DRR 3 dB)
    let k = (0.5 / tail.max(1e-12)).sqrt();
    for v in h.iter_mut().skip(1) {
        *v *= k;
    }
    let e: f64 = h.iter().map(|v| v * v).sum();
    let g = (10f64.powf(gain_db / 10.0) / e).sqrt();
    h.iter().map(|v| (v * g) as f32).collect()
}

/// A near-end talker for the echo scene: silent for `quiet` seconds (the
/// far end alone, for the canceller to converge and for ERLE), then talking.
pub fn delayed(track: Track, quiet: f64) -> Track {
    let cut = (quiet * FS as f64) as usize;
    let keep: Vec<Phrase> = track
        .phrases
        .iter()
        .filter(|p| p.start >= cut)
        .cloned()
        .collect();
    let mut clean = track.clean;
    let mut mic = track.mic;
    // Silence the speech before `cut`, keep any noise floor (mic - clean)
    for i in 0..cut.min(clean.len()) {
        mic[i] -= clean[i];
        clean[i] = 0.0;
    }
    // A phrase straddling the cut is removed whole
    if let Some(p) = track.phrases.iter().find(|p| p.start < cut && p.end > cut) {
        for i in cut..p.end {
            mic[i] -= clean[i];
            clean[i] = 0.0;
        }
    }
    Track {
        clean,
        mic,
        phrases: keep,
        clips: track.clips,
    }
}
