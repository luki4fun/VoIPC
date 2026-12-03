use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use ringbuf::traits::{Producer, Split};
use ringbuf::HeapRb;
use tracing::{error, info, warn};

use crate::device;
use crate::resample::Resampler;

/// The sample rate Opus expects. We prefer this on the capture device;
/// if unsupported, samples are resampled to 48kHz before hitting the ring.
const TARGET_SAMPLE_RATE: u32 = 48_000;

/// Handle to an active audio capture stream.
///
/// Captures PCM f32 samples from the microphone and writes them (always at
/// 48kHz mono) into a lock-free ring buffer that the encoder thread reads from.
pub struct CaptureStream {
    stream: cpal::Stream,
}

/// Size of the capture ring buffer in samples (~200ms at 48kHz).
pub const CAPTURE_BUFFER_SIZE: usize = 48_000 / 5;

/// Most channels the downmix looks at; a device with more has only its
/// first this many considered.
const DOWNMIX_CHANNELS: usize = 32;
/// A 10 ms block below this power (-120 dBFS: digital silence, a dither
/// LSB) is a dead channel: muted, unplugged, or a broken element.
const DEAD_POWER: f32 = 1e-12;
/// A channel carries a source once a 10 ms block reaches -90 dBFS. A microphone
/// set for speech lies above that even in a quiet room (its room noise sits
/// some 40-60 dB under the speech); an idle interface input, only its
/// preamp's hiss, lies at -100 to -115 dBFS.
const SOURCE_POWER: f32 = 1e-9;
/// ... and stops carrying one below -96 dBFS: 6 dB of hysteresis, so a
/// hiss near the bar never flips.
const SOURCE_LOST_POWER: f32 = 2.5e-10;
/// A channel that has carried a source for this long in a row (a click does
/// not) has spoken: it carries one for the rest of the stream, through every
/// pause, however quiet the microphone.
const SPOKEN_MS: u32 = 100;
/// A lower channel takes the voice back once it has carried a source for
/// this long in a row.
const REGAIN_HOLD_MS: u32 = 200;
/// A switch crossfades over 10 ms: two microphones never meet at the same
/// sample value.
const SWITCH_FADE_MS: u32 = 10;

/// A microphone's channels down to the one the voice is on (1.15, T2.9).
///
/// Until 1.14 the desktop kept channel 0 only: a microphone on input 2 of an
/// audio interface was silent, and a dead element 0 of an array silenced the
/// user. Averaging instead costs 6 dB wherever one input is unused (the
/// common audio interface), which then meets the voice gate's bar. So this
/// keeps ONE channel, unchanged in level: the first channel, in the
/// device's own order, that carries a source.
/// - Channel 0 to begin with, and whenever it carries a source: a mono
///   device seen as identical channels, a 2-input interface with the
///   microphone on input 1, a live array, play exactly as before.
/// - A channel that carries nothing (dead, or an idle input that has never
///   spoken in this stream) is left at once for the first one that does.
/// - A lower channel takes the voice back after carrying a source for
///   [`REGAIN_HOLD_MS`] in a row; a higher one never takes it from a channel
///   that carries a source, however loud. An instrument, a line feed or an
///   interface's loopback of what the computer plays sits on a later input
///   than the microphone, and never takes the call from it.
/// - A switch crossfades over 10 ms.
///
/// What it cannot tell apart: a microphone whose room noise lies under
/// -96 dBFS and has not spoken yet in this stream, beside a later input
/// that carries sound. That input is sent until the microphone has carried
/// speech for 200 ms; from then on, for the rest of the stream, the
/// microphone. An input 1 whose own idle hiss or hum lies above -90 dBFS
/// keeps the call, as in 1.14.
///
/// One per capture stream, kept across its callbacks; nothing carries from
/// one stream to the next.
pub struct InputDownmix {
    rate: f32,
    pick: usize,
    /// Per channel: the last 10 ms block's mean square, whether it is loud
    /// enough for a source (with hysteresis), for how many samples in a row
    /// it has been, and whether it has spoken in this stream.
    block: [f32; DOWNMIX_CHANNELS],
    loud: [bool; DOWNMIX_CHANNELS],
    run: [u32; DOWNMIX_CHANNELS],
    spoken: [bool; DOWNMIX_CHANNELS],
    /// The lower channel that has carried a source in a row, and for how
    /// many samples.
    regain: Option<(usize, u32)>,
    /// A switch under way: the channel faded from, and the samples done.
    fade: Option<(usize, u32)>,
}

impl InputDownmix {
    /// For a stream at `rate` Hz.
    pub fn new(rate: u32) -> Self {
        Self {
            rate: rate.max(1) as f32,
            pick: 0,
            block: [0.0; DOWNMIX_CHANNELS],
            loud: [false; DOWNMIX_CHANNELS],
            run: [0; DOWNMIX_CHANNELS],
            spoken: [false; DOWNMIX_CHANNELS],
            regain: None,
            fade: None,
        }
    }

    /// The channel the voice is taken from.
    pub fn channel(&self) -> usize {
        self.pick
    }

    /// `data` (`channels` interleaved) down to one channel, into `out`
    /// (cleared first).
    pub fn process(&mut self, data: &[f32], channels: usize, out: &mut Vec<f32>) {
        out.clear();
        if channels <= 1 {
            out.extend_from_slice(data);
            return;
        }
        let watched = channels.min(DOWNMIX_CHANNELS);
        // 10 ms blocks, so the decisions do not depend on the callback size
        let block = (self.rate as usize / 100).max(1) * channels;
        for chunk in data.chunks(block) {
            let n = chunk.len() / channels;
            if n == 0 {
                break;
            }
            self.measure(chunk, channels, watched, n);
            self.decide(watched, n as u32);
            let fade_len = (self.rate as u32 * SWITCH_FADE_MS / 1000).max(1);
            for frame in chunk.chunks_exact(channels) {
                let s = frame[self.pick];
                out.push(match self.fade.as_mut() {
                    Some((from, done)) => {
                        *done += 1;
                        let g = *done as f32 / fade_len as f32;
                        let mixed = frame[*from] * (1.0 - g) + s * g;
                        if *done >= fade_len {
                            self.fade = None;
                        }
                        mixed
                    }
                    None => s,
                });
            }
        }
    }

    /// Each watched channel's power over one block of `n` frames, and
    /// whether it carries a source.
    fn measure(&mut self, chunk: &[f32], channels: usize, watched: usize, n: usize) {
        let spoken_after = self.rate as u32 * SPOKEN_MS / 1000;
        for c in 0..watched {
            let power = chunk
                .iter()
                .skip(c)
                .step_by(channels)
                .map(|s| s * s)
                .sum::<f32>()
                / n as f32;
            self.block[c] = power;
            if power >= SOURCE_POWER {
                self.loud[c] = true;
            } else if power < SOURCE_LOST_POWER {
                self.loud[c] = false;
            }
            self.run[c] = if self.loud[c] {
                self.run[c].saturating_add(n as u32)
            } else {
                0
            };
            self.spoken[c] |= self.run[c] >= spoken_after;
        }
    }

    fn dead(&self, c: usize) -> bool {
        self.block[c] < DEAD_POWER
    }

    /// The channel carries a source: it is alive, and loud enough now, or
    /// has spoken in this stream.
    fn source(&self, c: usize) -> bool {
        !self.dead(c) && (self.loud[c] || self.spoken[c])
    }

    /// Keep the picked channel, or hand over to another, by the rules above.
    fn decide(&mut self, watched: usize, n: u32) {
        if self.pick >= watched {
            // Never: the channel count is the stream's own
            self.pick = 0;
        }
        let pick = self.pick;
        let to = match (0..watched).find(|&c| self.source(c)) {
            Some(to) if to != pick => to,
            _ => {
                self.regain = None;
                return;
            }
        };
        let switch = if !self.source(pick) {
            // It carries nothing anybody wants
            true
        } else {
            // A lower channel (the picked one carries a source, so the first
            // that does is at most it), back after a hold
            let held = match self.regain {
                Some((c, held)) if c == to => held + n,
                _ => n,
            };
            self.regain = Some((to, held));
            held >= self.rate as u32 * REGAIN_HOLD_MS / 1000
        };
        if switch {
            self.fade = Some((pick, 0));
            self.pick = to;
            self.regain = None;
        }
    }
}

/// Downmix (see [`InputDownmix`]), apply gain, resample to 48kHz if needed,
/// and push to the ring. `mono` samples must already be at the device rate;
/// pass `channels == 1` for input already down to one channel, which is
/// what the capture stream does through its own [`InputDownmix`]. Called
/// with more channels and no history, this takes the first channel that
/// carries a source in this buffer, by the same bar, else the first.
/// Returns the samples that fit (a full ring drops the newest); the voice
/// bench drives this too.
pub fn push_input(
    producer: &mut ringbuf::HeapProd<f32>,
    data: &[f32],
    channels: usize,
    gain: f32,
    resampler: &mut Option<Resampler>,
    mono: &mut Vec<f32>,
    resampled: &mut Vec<f32>,
) -> usize {
    let samples: &[f32] = if channels == 1 && gain == 1.0 {
        data
    } else if channels == 1 {
        mono.clear();
        mono.extend(data.iter().map(|s| s * gain));
        mono
    } else {
        // No history here: the first channel with a source in this buffer
        let frames = (data.len() / channels).max(1) as f32;
        let pick = (0..channels)
            .find(|&c| {
                data.iter()
                    .skip(c)
                    .step_by(channels)
                    .map(|s| s * s)
                    .sum::<f32>()
                    / frames
                    >= SOURCE_POWER
            })
            .unwrap_or(0);
        mono.clear();
        mono.extend(data.chunks(channels).map(|c| c[pick] * gain));
        mono
    };
    match resampler {
        Some(r) => {
            resampled.clear();
            r.process(samples, resampled);
            producer.push_slice(resampled)
        }
        None => producer.push_slice(samples),
    }
}

/// A host capture time further back than this is not believed (a host that
/// gives none reports its stream's zero instant).
const MAX_CAPTURE_LAG: Duration = Duration::from_millis(500);

/// When the first frame of a callback's buffer was captured: `lag` before
/// `now` (the host's callback-to-capture time), but never less than the
/// buffer's own length, since its first frame is at least that old; a lag
/// the host cannot really have is replaced by that length too.
pub fn first_captured(now: Instant, lag: Duration, frames: usize, rate: u32) -> Instant {
    let span = Duration::from_nanos(frames as u64 * 1_000_000_000 / rate.max(1) as u64);
    let lag = if lag > MAX_CAPTURE_LAG {
        span
    } else {
        lag.max(span)
    };
    now.checked_sub(lag).unwrap_or(now)
}

/// Start capturing audio from the given device (or default).
///
/// Returns the capture stream handle and a ring buffer consumer that
/// provides raw PCM f32 samples at 48kHz mono. `error_flag` is set when the
/// stream reports an error (e.g. the device disappeared) so the owner can
/// rebuild it. `gain` (f32 bits, 1.0 = unity) is read per callback so it
/// applies live.
pub fn start_capture(
    device_name: Option<&str>,
    error_flag: Arc<AtomicBool>,
    gain: Arc<std::sync::atomic::AtomicU32>,
) -> Result<(CaptureStream, ringbuf::HeapCons<f32>)> {
    open_capture(device_name, error_flag, gain, None)
}

/// [`start_capture`], and when each sample was captured: one stamp per
/// callback, pushed right after its samples (push-to-talk's capture-time
/// gate, `voice_send::PttGate`).
pub fn start_capture_timed(
    device_name: Option<&str>,
    error_flag: Arc<AtomicBool>,
    gain: Arc<std::sync::atomic::AtomicU32>,
) -> Result<(
    CaptureStream,
    ringbuf::HeapCons<f32>,
    crate::voice_send::StampReader,
)> {
    let (writer, reader) = crate::voice_send::capture_stamps();
    let (stream, consumer) = open_capture(device_name, error_flag, gain, Some(writer))?;
    Ok((stream, consumer, reader))
}

fn open_capture(
    device_name: Option<&str>,
    error_flag: Arc<AtomicBool>,
    gain: Arc<std::sync::atomic::AtomicU32>,
    mut stamps: Option<crate::voice_send::StampWriter>,
) -> Result<(CaptureStream, ringbuf::HeapCons<f32>)> {
    let device = device::get_input_device(device_name)?;
    let config = device.default_input_config()?;
    let channels = config.channels() as usize;
    let sample_format = device::pick_format(
        config.sample_format(),
        config.channels(),
        &device::offered_input(&device),
    )
    .ok_or_else(|| {
        anyhow::anyhow!(
            "the microphone offers no sample format this engine reads (its default is {:?})",
            config.sample_format()
        )
    })?;

    let rb = HeapRb::<f32>::new(CAPTURE_BUFFER_SIZE);
    let (mut producer, consumer) = rb.split();

    let default_rate = config.sample_rate();
    let actual_rate = if default_rate == TARGET_SAMPLE_RATE
        || device::input_supports_rate(
            &device,
            sample_format,
            config.channels(),
            TARGET_SAMPLE_RATE,
        ) {
        TARGET_SAMPLE_RATE
    } else {
        warn!(
            "input device does not support {}Hz, using {}Hz with resampling",
            TARGET_SAMPLE_RATE, default_rate
        );
        default_rate
    };
    let stream_config = StreamConfig {
        channels: config.channels(),
        sample_rate: actual_rate,
        buffer_size: cpal::BufferSize::Default,
    };

    info!(
        device = device::device_name(&device).unwrap_or_default(),
        sample_rate = actual_rate,
        channels,
        format = ?sample_format,
        "starting audio capture"
    );

    let mut resampler = (actual_rate != TARGET_SAMPLE_RATE)
        .then(|| Resampler::new(actual_rate, TARGET_SAMPLE_RATE));
    let mut mono: Vec<f32> = Vec::new();
    let mut resampled: Vec<f32> = Vec::new();
    // The voice's channel of a multichannel microphone (T2.9), and the
    // callback's own buffer for it
    let mut downmix = InputDownmix::new(actual_rate);
    let mut picked: Vec<f32> = Vec::new();

    let error_cb = {
        let flag = error_flag.clone();
        move |err| {
            error!("audio capture error: {}", err);
            flag.store(true, Ordering::Relaxed);
        }
    };

    // When the callback's first frame was captured, from the host's own
    // timestamps (taken before the samples go in, stamped after them)
    let captured = move |info: &cpal::InputCallbackInfo, frames: usize| {
        let ts = info.timestamp();
        first_captured(
            Instant::now(),
            ts.callback.duration_since(ts.capture),
            frames,
            actual_rate,
        )
    };

    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            stream_config,
            move |data: &[f32], info: &cpal::InputCallbackInfo| {
                let at = captured(info, data.len() / channels.max(1));
                let g = f32::from_bits(gain.load(Ordering::Relaxed));
                let data = if channels == 1 {
                    data
                } else {
                    downmix.process(data, channels, &mut picked);
                    &picked
                };
                let n = push_input(
                    &mut producer,
                    data,
                    1,
                    g,
                    &mut resampler,
                    &mut mono,
                    &mut resampled,
                );
                if let Some(s) = stamps.as_mut() {
                    s.stamp(at, n);
                }
            },
            error_cb,
            None,
        )?,
        SampleFormat::I16 => {
            let mut converted: Vec<f32> = Vec::new();
            device.build_input_stream(
                stream_config,
                move |data: &[i16], info: &cpal::InputCallbackInfo| {
                    let at = captured(info, data.len() / channels.max(1));
                    converted.clear();
                    converted.extend(data.iter().map(|&s| s as f32 / i16::MAX as f32));
                    let data = if channels == 1 {
                        &converted
                    } else {
                        downmix.process(&converted, channels, &mut picked);
                        &picked
                    };
                    let g = f32::from_bits(gain.load(Ordering::Relaxed));
                    let n = push_input(
                        &mut producer,
                        data,
                        1,
                        g,
                        &mut resampler,
                        &mut mono,
                        &mut resampled,
                    );
                    if let Some(s) = stamps.as_mut() {
                        s.stamp(at, n);
                    }
                },
                error_cb,
                None,
            )?
        }
        format => anyhow::bail!("unsupported sample format: {:?}", format),
    };

    stream.play()?;

    Ok((CaptureStream { stream }, consumer))
}

impl CaptureStream {
    /// Pause the capture stream (e.g., when PTT is released).
    pub fn pause(&self) -> Result<()> {
        self.stream.pause()?;
        Ok(())
    }

    /// Resume the capture stream (e.g., when PTT is pressed).
    pub fn play(&self) -> Result<()> {
        self.stream.play()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// A stand-in for speech: a 300 Hz tone at `amp`, `on` ms on and `off`
    /// ms off from `from` seconds on (silent before), over white noise at
    /// `noise` (both linear peak values), `secs` long; `seed` keeps
    /// channels' noise apart.
    fn speech(
        amp: f32,
        noise: f32,
        secs: f32,
        seed: u32,
        from: f32,
        on: u32,
        off: u32,
    ) -> Vec<f32> {
        let mut x = seed.wrapping_mul(2_654_435_761).max(1);
        let from = (from * RATE as f32) as usize;
        let (on, cycle) = (
            on as usize * RATE as usize / 1000,
            (on + off) as usize * RATE as usize / 1000,
        );
        (0..(secs * RATE as f32) as usize)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let n = (x as f32 / u32::MAX as f32 * 2.0 - 1.0) * noise;
                let speaking = i >= from && (i - from) % cycle < on;
                let tone = (i as f32 * 2.0 * std::f32::consts::PI * 300.0 / RATE as f32).sin();
                n + if speaking { amp * tone } else { 0.0 }
            })
            .collect()
    }

    /// [`speech`] from the first sample, 250 ms on and 250 ms off.
    fn talker(amp: f32, noise: f32, secs: f32, seed: u32) -> Vec<f32> {
        speech(amp, noise, secs, seed, 0.0, 250, 250)
    }

    /// An idle interface input: its preamp's hiss at `dbfs` (mean square).
    fn hiss(dbfs: f32, secs: f32, seed: u32) -> Vec<f32> {
        // Uniform noise of peak a has a mean square of a^2/3
        let peak = (3.0 * 10f32.powf(dbfs / 10.0)).sqrt();
        speech(0.0, peak, secs, seed, 0.0, 1, 1)
    }

    fn interleave(chans: &[Vec<f32>]) -> Vec<f32> {
        let n = chans[0].len();
        (0..n)
            .flat_map(|i| chans.iter().map(move |c| c[i]))
            .collect()
    }

    /// Run `data` through one downmix in `callback`-frame callbacks; the
    /// output and the picked channel after each callback.
    fn run(chans: &[Vec<f32>], callback: usize) -> (Vec<f32>, Vec<usize>) {
        let data = interleave(chans);
        let mut d = InputDownmix::new(RATE);
        let (mut all, mut out, mut picks) = (Vec::new(), Vec::new(), Vec::new());
        for cb in data.chunks(callback * chans.len()) {
            d.process(cb, chans.len(), &mut out);
            all.extend_from_slice(&out);
            picks.push(d.channel());
        }
        (all, picks)
    }

    /// The picked channel at `secs` into a run of 480-frame callbacks.
    fn at(picks: &[usize], secs: f32) -> usize {
        picks[(secs * 100.0) as usize]
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// The common audio interface: the microphone on input 1, input 2 unused
    /// (digital silence, or its own faint hiss). Exactly as before: input 1,
    /// bit for bit, and no -6 dB.
    #[test]
    fn a_two_input_interface_with_one_unused_input_plays_as_before() {
        let mic = talker(0.1, 3e-4, 5.0, 1);
        for unused in [vec![0.0; mic.len()], hiss(-115.0, 5.0, 2)] {
            let (out, picks) = run(&[mic.clone(), unused], 480);
            assert_eq!(out, mic, "input 1, unchanged");
            assert!(picks.iter().all(|&p| p == 0));
        }
    }

    /// A louder hum or hiss on the other input (a line source, a noisy
    /// unused preamp) never takes over from the microphone, not even after
    /// a long silence.
    #[test]
    fn a_louder_hum_never_takes_over_in_a_pause() {
        let mut mic = talker(0.1, 3e-4, 4.0, 3);
        mic.extend(talker(0.0, 3e-4, 60.0, 4)); // a minute of silence
        mic.extend(talker(0.1, 3e-4, 2.0, 5));
        let hum: Vec<f32> = (0..mic.len())
            .map(|i| 0.01 * (i as f32 * 2.0 * std::f32::consts::PI * 50.0 / RATE as f32).sin())
            .collect();
        let (out, picks) = run(&[mic.clone(), hum], 1024);
        assert!(picks.iter().all(|&p| p == 0), "switched to the hum");
        assert_eq!(out, mic);
    }

    /// Review F1: a line source on input 2 (an instrument, a console feed,
    /// the interface's loopback of what the computer plays) whose peaks are
    /// 14 dB above the speech never takes the call from the microphone on
    /// input 1, while the user talks or in their pauses, whatever the line
    /// does when idle. Until the fix it was sent from 5.19 s to 52 s.
    #[test]
    fn a_louder_line_on_input_two_never_takes_the_call() {
        let secs = 30.0;
        let mic = talker(0.05, 3e-4, secs, 50);
        // The line plays from 5 s to 15 s; idle, it is digital silence, a
        // preamp's hiss, or a noise floor well above the bar
        for idle in [None, Some(-100.0), Some(-75.0)] {
            let noise = idle.map_or_else(|| vec![0.0; mic.len()], |db| hiss(db, secs, 52));
            let line: Vec<f32> = speech(0.25, 0.0, secs, 51, 5.0, 900, 100)
                .iter()
                .enumerate()
                .zip(noise)
                .map(|((i, s), h)| if i < 15 * RATE as usize { s + h } else { h })
                .collect();
            let (out, picks) = run(&[mic.clone(), line], 480);
            assert!(
                picks.iter().all(|&p| p == 0),
                "idle line {idle:?}: switched"
            );
            assert_eq!(out, mic);
        }
        // Nor before the user has said a word: the microphone's room noise
        // at speech gain (-75 dBFS) is a source
        let quiet_user = speech(0.05, 3e-4, 10.0, 53, 6.0, 250, 250);
        let line = speech(0.25, 0.0, 10.0, 54, 0.0, 900, 100);
        let (_, picks) = run(&[quiet_user, line], 480);
        assert!(picks.iter().all(|&p| p == 0), "switched before speech");
    }

    /// The microphone on input 2 of an audio interface was silent until
    /// 1.15: now it is heard from its first block, at its own level.
    #[test]
    fn a_microphone_on_input_two_is_heard() {
        let mic = talker(0.1, 3e-4, 3.0, 6);
        let (out, picks) = run(&[vec![0.0; mic.len()], mic.clone()], 480);
        assert_eq!(picks[0], 1);
        // the first block fades in over 10 ms, then it is input 2 exactly
        assert_eq!(&out[480..], &mic[480..]);
    }

    /// Review F4: the microphone on input 2 while input 1 is idle but
    /// powered (its preamp's hiss at -105 or -100 dBFS, not digital
    /// silence), as at every push-to-talk press (a fresh downmix): heard
    /// from the first block when its own room noise is a source, else from
    /// the first block of speech, in every speech rhythm. Until the fix the
    /// first 190 ms of every press was input 1's hiss, and fast speech
    /// (120 ms syllables, 60 ms gaps) was never picked.
    #[test]
    fn a_microphone_on_input_two_is_heard_beside_an_idle_input() {
        for idle in [-105.0, -100.0] {
            for (on, off) in [(250, 250), (200, 100), (400, 100), (120, 60)] {
                for from in [0.0, 0.3] {
                    // Room noise at speech gain: a source from the start
                    let mic = speech(0.05, 3e-4, 3.0, 60, from, on, off);
                    let (out, picks) = run(&[hiss(idle, 3.0, 61), mic.clone()], 480);
                    assert!(
                        picks.iter().all(|&p| p == 1),
                        "{idle} dBFS, {on}/{off} from {from}"
                    );
                    assert_eq!(&out[480..], &mic[480..]);
                    // A microphone that delivers digital silence between
                    // words: from the first block of speech
                    let mic = speech(0.05, 0.0, 3.0, 62, from, on, off);
                    let (out, picks) = run(&[hiss(idle, 3.0, 63), mic.clone()], 480);
                    let onset = (from * 100.0) as usize;
                    assert!(
                        picks[onset..].iter().all(|&p| p == 1),
                        "{idle} dBFS, {on}/{off} from {from}: {:?}",
                        &picks[onset..onset + 5]
                    );
                    let s = (onset + 1) * 480;
                    assert_eq!(&out[s..], &mic[s..]);
                }
            }
        }
    }

    /// What the rule cannot tell apart: a microphone whose room noise is
    /// under -96 dBFS, before its first word, beside a sounding line on
    /// input 2. The line is sent until the user has spoken for at most
    /// 300 ms; then the microphone, for the rest of the stream, through every
    /// pause (it has spoken).
    #[test]
    fn a_quiet_microphone_takes_the_call_back_once_it_speaks() {
        let secs = 20.0;
        let user = speech(0.05, 1e-5, secs, 70, 2.0, 250, 250);
        let line = speech(0.25, 3e-4, secs, 71, 0.0, 900, 100);
        let (out, picks) = run(&[user.clone(), line], 480);
        assert_eq!(at(&picks, 1.0), 1, "the line, before the first word");
        let back = picks.iter().position(|&p| p == 0).expect("taken back");
        assert!(
            (200..=230).contains(&back),
            "taken back {} ms after the first word",
            back as i32 * 10 - 2000
        );
        assert!(picks[back..].iter().all(|&p| p == 0), "and kept");
        let tail = 5 * RATE as usize;
        assert_eq!(&out[tail..], &user[tail..]);
    }

    /// A 4-channel array, two elements dead: the first live one, at its own
    /// level (no averaging loss), though a later one is louder.
    #[test]
    fn an_array_with_dead_elements_takes_the_first_live_one_at_its_own_level() {
        let a = talker(0.1, 3e-4, 4.0, 7);
        let b: Vec<f32> = talker(0.1, 3e-4, 4.0, 8).iter().map(|s| s * 0.5).collect();
        let dead = vec![0.0; a.len()];
        let (out, picks) = run(&[dead.clone(), b.clone(), dead, a], 480);
        assert!(picks.iter().all(|&p| p == 1));
        let skip = RATE as usize / 2;
        let db = 20.0 * (rms(&out[skip..]) / rms(&b[skip..])).log10();
        assert!(db.abs() < 0.01, "level off by {db} dB");
    }

    /// Eight channels, the first dead, the rest live at seven levels: the
    /// first live one, whatever the callback size.
    #[test]
    fn eight_channels_one_dead_take_the_first_live_one() {
        let mut chans = vec![vec![0.0; RATE as usize * 3]];
        for c in 1..8 {
            let g = if c == 5 { 1.0 } else { 0.3 + 0.05 * c as f32 };
            chans.push(talker(0.1 * g, 3e-4, 3.0, 10 + c as u32));
        }
        for callback in [64, 441, 480, 1024, 4096] {
            let (out, picks) = run(&chans, callback);
            assert!(picks.iter().all(|&p| p == 1), "callback {callback}");
            assert_eq!(&out[480..], &chans[1][480..]);
        }
    }

    /// An element that dies mid-stream is left within a block for one that
    /// carries sound, without a click.
    #[test]
    fn a_channel_that_goes_dead_mid_stream_is_left_at_once() {
        let a = talker(0.14, 3e-4, 4.0, 20);
        // Out of phase with `a`, so a switch without a fade would step
        let mut b = vec![0.0; 37];
        b.extend(talker(0.1, 3e-4, 4.0, 21));
        b.truncate(a.len());
        let mut a_dies = a.clone();
        let death = RATE as usize * 2 + 1234;
        a_dies[death..].fill(0.0);
        let (out, picks) = run(&[a_dies, b.clone()], 480);
        assert_eq!(picks[death / 480 - 1], 0, "the first one, before");
        assert_eq!(picks[death / 480 + 2], 1, "within two blocks after");
        let from = (death / 480 + 2) * 480;
        assert_eq!(&out[from..], &b[from..], "and it is what plays");
        // From the death on, no step bigger than the live one's own: the
        // switch fades in instead of jumping to wherever its waveform is
        let worst = out[death + 1..]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        let own = b
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < own * 1.2, "a step of {worst} (own {own})");
    }

    /// Two live elements within 3 dB of each other, swapping which is louder
    /// every 10 s: the pick never flips.
    #[test]
    fn close_elements_do_not_flip() {
        let a = talker(0.1, 3e-4, 60.0, 30);
        let b: Vec<f32> = talker(0.1, 3e-4, 60.0, 31)
            .iter()
            .enumerate()
            .map(|(i, s)| {
                s * if (i / (RATE as usize * 10)).is_multiple_of(2) {
                    1.4
                } else {
                    0.72
                }
            })
            .collect();
        let (_, picks) = run(&[a, b], 480);
        let flips = picks.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(flips, 0);
    }

    /// Input 1 that comes alive again (its element back, a microphone
    /// plugged in) takes the voice back after 200 ms, through a 10 ms
    /// crossfade (no step, though the two are out of phase); a click on it
    /// does not.
    #[test]
    fn a_first_input_that_comes_back_takes_the_voice_back_smoothly() {
        let late = talker(0.1, 3e-4, 4.0, 40);
        let mut first = vec![0.0; RATE as usize];
        // A 30 ms click at 0.5 s
        for (i, s) in first
            .iter_mut()
            .enumerate()
            .skip(RATE as usize / 2)
            .take(1440)
        {
            *s = 0.2 * (i as f32 * 0.3).sin();
        }
        first.extend(&late[RATE as usize..]);
        let mut second = vec![0.0; 37];
        second.extend(talker(0.14, 3e-4, 4.0, 41));
        second.truncate(late.len());
        let (out, picks) = run(&[first.clone(), second.clone()], 480);
        assert!(picks[..100].iter().all(|&p| p == 1), "the click is ignored");
        assert_eq!(at(&picks, 1.15), 1, "not before the hold");
        assert_eq!(at(&picks, 1.25), 0, "back after it");
        let worst = out[RATE as usize..]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        let own = second
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < own * 1.1, "a step of {worst} (own {own})");
        let tail = 2 * RATE as usize;
        assert_eq!(&out[tail..], &first[tail..]);
    }

    /// Without history (`push_input` given several channels), the first
    /// channel with a source in the buffer, by the downmix's own bar.
    #[test]
    fn push_input_without_history_takes_the_first_channel_with_a_source() {
        use ringbuf::traits::{Consumer, Split};
        for (chans, want) in [
            ([vec![0.0; 100], vec![0.2; 100], vec![0.3; 100]], 0.2),
            ([vec![0.01; 100], vec![0.2; 100], vec![0.0; 100]], 0.01),
            ([vec![1e-6; 100], vec![0.0; 100], vec![0.3; 100]], 0.3),
        ] {
            let (mut prod, mut cons) = HeapRb::<f32>::new(4096).split();
            let data = interleave(&chans);
            let (mut mono, mut res) = (Vec::new(), Vec::new());
            assert_eq!(
                push_input(&mut prod, &data, 3, 1.0, &mut None, &mut mono, &mut res),
                100
            );
            let mut got = [0.0f32; 100];
            cons.pop_slice(&mut got);
            assert!(got.iter().all(|&s| s == want), "want {want}");
        }
    }
}
