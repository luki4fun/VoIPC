use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::format::{OPUS_BITRATE, OPUS_FRAME_SIZE, OPUS_SAMPLE_RATE};
use anyhow::Result;
use audiopus::coder::Encoder as OpusEncoder;
use audiopus::{Application, Channels, SampleRate, Signal};

/// The loss the encoder's in-band FEC is tuned for, in percent. Chosen on
/// the pinned libopus 1.6.1 by the voice bench (1.15.0).
pub const FEC_EXPECTED_LOSS_PERC: u8 = 5;

/// The burst-protection step's bitrate (1.15.0, T3.3): constant like the
/// default step's, so its packets have one length too
/// ([`DRED_PACKET_BYTES`]). DRED's bits come out of it: in a constant-size
/// packet DRED gets what the main codec leaves, so the bitrate decides how
/// much of a burst it rebuilds. The voice bench's pick on the pinned 1.6.1
/// (bursts of 5 % loss, paired against the default step): 48 kbps +0.08 PESQ,
/// 64 kbps +0.21, 72 kbps +0.29, 80 kbps +0.31, 96 kbps +0.33; 80 is where it
/// stops paying and no random-loss row is worse any more.
pub const DRED_BITRATE: i32 = 80_000;
/// The loss the encoder plans for in the burst-protection step, in percent.
/// libopus sizes DRED's share of the bitrate from it (with in-band FEC on,
/// `min(70 %, 3 x this)` of what is above 20 kbps), and the in-band FEC too.
/// 15 by the bench: at 5 DRED gets too few bytes (a third of the gain), at
/// 25 the main codec too few (every random-loss row worse).
pub const DRED_LOSS_PERC: u8 = 15;
/// How far back DRED reaches (`OPUS_SET_DRED_DURATION`, in 10 ms frames):
/// 250 ms. In a constant-size packet the bytes run out before that (the
/// bench measures 250 ms, 500 ms and 1 s alike), and 100 ms rebuilds half as
/// much.
pub const DRED_DURATION: i32 = 25;
/// Every voice packet's Opus payload in the burst-protection step: the
/// second of the two lengths a voice packet can have, against the default
/// step's `OPUS_CBR_PACKET_BYTES`.
pub const DRED_PACKET_BYTES: usize = DRED_BITRATE as usize * 20 / 1000 / 8;

/// How a voice stream is protected against loss. There are two steps, and
/// which one is in use depends on reports of network loss only, never on
/// the audio, so the two packet lengths say nothing about what is said.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Protection {
    /// The default, and what a talker sends with no report at all: 48 kbps,
    /// in-band FEC (LBRR), which rebuilds a single lost frame from the next
    /// packet. Every packet `OPUS_CBR_PACKET_BYTES` long.
    #[default]
    Fec = 0,
    /// Burst protection, while a report says a path is lossy:
    /// [`DRED_BITRATE`] with DRED (deep redundancy: the last
    /// [`DRED_DURATION`] x 10 ms coded again in each packet, so a listener
    /// rebuilds a run of lost frames from the first packet after it) as well
    /// as the in-band FEC. Every packet [`DRED_PACKET_BYTES`] long. Only a
    /// desktop or Android listener decodes DRED; to the browser, and to
    /// libopus before 1.5, it is padding.
    Dred = 1,
}

/// The encoder settings of one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepParams {
    pub bitrate: i32,
    pub loss_perc: u8,
    /// `OPUS_SET_DRED_DURATION`, in 10 ms frames; 0 is off.
    pub dred_duration: i32,
}

impl Protection {
    pub fn params(self) -> StepParams {
        match self {
            Self::Fec => StepParams {
                bitrate: OPUS_BITRATE,
                loss_perc: FEC_EXPECTED_LOSS_PERC,
                dred_duration: 0,
            },
            Self::Dred => StepParams {
                bitrate: DRED_BITRATE,
                loss_perc: DRED_LOSS_PERC,
                dred_duration: DRED_DURATION,
            },
        }
    }

    fn from_u8(v: u8) -> Self {
        if v == Self::Dred as u8 {
            Self::Dred
        } else {
            Self::Fec
        }
    }
}

/// The step a talker's policy picked, shared with its encoder, which reads
/// it once per frame. Clones share it.
#[derive(Clone, Debug, Default)]
pub struct ProtectionHandle(Arc<AtomicU8>);

impl ProtectionHandle {
    pub fn get(&self) -> Protection {
        Protection::from_u8(self.0.load(Ordering::Relaxed))
    }

    pub fn set(&self, step: Protection) {
        self.0.store(step as u8, Ordering::Relaxed);
    }
}

/// One report on the talker's paths, once a second while it is on air: the
/// relay's `VoiceLossSummary` (protocol 27), or on an older relay the
/// talker's own QUIC path statistics (uplink only). Counts only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LossReport {
    /// Of the talker's voice packets, how many per thousand did not reach
    /// the relay.
    pub uplink_permille: u16,
    /// How many receive the talker's voice.
    pub listeners: u32,
    /// Of those, how many lost at least [`LOSSY_PERMILLE`] on the way from
    /// the relay.
    pub lossy_listeners: u32,
    /// The worst of the listeners' downlink loss, per thousand.
    pub worst_downlink_permille: u16,
}

/// A path that loses this many packets per thousand is lossy (3 %). A relay
/// that counts lossy listeners for [`LossReport`] has to use the same line;
/// the app checks that at compile time.
pub const LOSSY_PERMILLE: u16 = 30;
/// Up to this many listeners the worst one decides; above it, a tenth of
/// them must be lossy, so one broken link cannot spend a big room's
/// bandwidth for good.
pub const WORST_DECIDES_UP_TO: u32 = 10;
/// How long burst protection stays on after the last report that asked for
/// it, so a link that bursts every few seconds stays protected. Also the
/// bound on how often the step can change, whatever the reports say: at
/// most up and down once in this time.
pub const PROTECT_HOLD: Duration = Duration::from_secs(10);

impl LossReport {
    /// Whether this report asks for burst protection: the talker's own
    /// uplink is lossy (it is in front of every listener), or the worst of
    /// a few listeners is, or a tenth of many.
    pub fn asks_protection(&self) -> bool {
        if self.uplink_permille >= LOSSY_PERMILLE {
            return true;
        }
        if self.listeners <= WORST_DECIDES_UP_TO {
            self.worst_downlink_permille >= LOSSY_PERMILLE
        } else {
            self.lossy_listeners.saturating_mul(10) >= self.listeners
        }
    }
}

/// The two-step switch (1.15.0, T3.3): burst protection on at the first
/// report that asks for it, off once [`PROTECT_HOLD`] passed with none.
/// The reports come from the relay, which can lie both ways; that only
/// moves the talker between two steps that are each safe on their own
/// (each has one packet length, under the voice budget), at most once each
/// way per [`PROTECT_HOLD`].
#[derive(Clone, Debug, Default)]
pub struct ProtectionPolicy {
    step: Protection,
    /// When a report last asked for protection.
    asked: Option<Instant>,
}

impl ProtectionPolicy {
    /// A report arrived at `now`: the step to use from here.
    pub fn report(&mut self, report: &LossReport, now: Instant) -> Protection {
        if report.asks_protection() {
            self.asked = Some(now);
            self.step = Protection::Dred;
        } else {
            self.settle(now);
        }
        self.step
    }

    /// No report (the talker is off air, or the relay sends none): protection
    /// that is no longer asked for ends at `now`.
    pub fn settle(&mut self, now: Instant) -> Protection {
        if self
            .asked
            .is_none_or(|t| now.saturating_duration_since(t) >= PROTECT_HOLD)
        {
            self.step = Protection::Fec;
        }
        self.step
    }

    pub fn step(&self) -> Protection {
        self.step
    }
}

/// Wraps the Opus encoder with our application-specific settings.
pub struct Encoder {
    inner: OpusEncoder,
    /// The protection step the encoder is set to.
    step: Protection,
    /// Where the step comes from, read per frame; `None`: the default step.
    follow: Option<ProtectionHandle>,
    /// A step libopus refused, not tried again while it is the one asked for.
    refused: Option<Protection>,
}

impl Encoder {
    /// Create a new Opus encoder configured for voice communication.
    pub fn new() -> Result<Self> {
        let mut encoder = OpusEncoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)?;

        encoder.set_bitrate(audiopus::Bitrate::BitsPerSecond(OPUS_BITRATE))?;
        // Constant bitrate: every voice packet has the same length, speech or
        // pause, so the length the relay (and anyone on the path) sees says
        // nothing about what is said (variable sizes let a replayed sentence
        // be recognised, 1.15.0). OPUS_BITRATE over a 20 ms frame is
        // `OPUS_CBR_PACKET_BYTES`.
        encoder.set_vbr(false)?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(FEC_EXPECTED_LOSS_PERC)?;
        encoder.set_signal(Signal::Voice)?;
        // No DTX: it handed quiet speech (soft word ends, short gaps) to the
        // listener's comfort noise, and its 1-byte packets marked every pause
        encoder.set_dtx(false)?;

        Ok(Self {
            inner: encoder,
            step: Protection::Fec,
            follow: None,
            refused: None,
        })
    }

    /// Follow `handle`'s protection step from the next frame on (a voice
    /// encoder; `new` alone stays on the default step).
    pub fn following(mut self, handle: ProtectionHandle) -> Self {
        self.follow = Some(handle);
        self
    }

    /// The protection step the encoder is set to.
    pub fn protection(&self) -> Protection {
        self.step
    }

    /// Switch to another protection step, from the next frame on. Each step
    /// is constant-bitrate, so every packet has that step's one length.
    pub fn set_protection(&mut self, step: Protection) -> Result<()> {
        if step != self.step {
            self.apply_step(step.params())?;
            self.step = step;
        }
        Ok(())
    }

    /// The voice bench only: a burst-protection step with other parameters,
    /// to choose the constants. The app never calls this.
    #[doc(hidden)]
    pub fn set_step_params(&mut self, params: StepParams) -> Result<()> {
        self.apply_step(params)?;
        self.step = if params.dred_duration > 0 {
            Protection::Dred
        } else {
            Protection::Fec
        };
        Ok(())
    }

    fn apply_step(&mut self, p: StepParams) -> Result<()> {
        self.inner
            .set_bitrate(audiopus::Bitrate::BitsPerSecond(p.bitrate))?;
        self.inner.set_packet_loss_perc(p.loss_perc)?;
        self.inner.set_encoder_ctl_request(
            audiopus::ffi::OPUS_SET_DRED_DURATION_REQUEST,
            p.dred_duration,
        )?;
        Ok(())
    }

    /// Create a new Opus encoder configured for desktop/screen share audio.
    ///
    /// Uses `Application::Audio` mode (optimized for music and mixed content)
    /// rather than `Voip` mode. Mono 48kHz at the specified bitrate.
    pub fn new_screen_audio(bitrate: i32) -> Result<Self> {
        let mut encoder =
            OpusEncoder::new(SampleRate::Hz48000, Channels::Mono, Application::Audio)?;

        encoder.set_bitrate(audiopus::Bitrate::BitsPerSecond(bitrate))?;

        Ok(Self {
            inner: encoder,
            step: Protection::Fec,
            follow: None,
            refused: None,
        })
    }

    /// Encode a frame of PCM f32 samples into Opus.
    ///
    /// `pcm` must contain exactly `OPUS_FRAME_SIZE` (960) samples.
    /// Returns the encoded Opus data.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>> {
        if pcm.len() != OPUS_FRAME_SIZE {
            anyhow::bail!(
                "PCM frame must be exactly {} samples, got {}",
                OPUS_FRAME_SIZE,
                pcm.len()
            );
        }

        if let Some(want) = self.follow.as_ref().map(ProtectionHandle::get) {
            if want != self.step && self.refused != Some(want) {
                if let Err(e) = self.set_protection(want) {
                    // Back to the step it was on (a step's settings are
                    // applied one by one), and not asked again until the
                    // policy moves: every packet keeps one of the two lengths
                    tracing::warn!("voice protection step {want:?} not applied: {e}");
                    self.refused = Some(want);
                    let _ = self.apply_step(self.step.params());
                }
            } else if want == self.step {
                self.refused = None;
            }
        }
        // Opus output buffer — 512 bytes handles higher bitrates (e.g. 64kbps screen audio)
        let mut output = vec![0u8; 512];
        let len = self.inner.encode_float(pcm, &mut output)?;
        output.truncate(len);
        Ok(output)
    }

    /// Returns the expected number of input samples per frame.
    pub fn frame_size(&self) -> usize {
        OPUS_FRAME_SIZE
    }

    /// Returns the expected sample rate.
    pub fn sample_rate(&self) -> u32 {
        OPUS_SAMPLE_RATE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::OPUS_CBR_PACKET_BYTES;

    /// One 20 ms frame of a test signal at sample offset `n0`.
    fn frame(kind: &str, n0: usize, seed: &mut u32) -> Vec<f32> {
        (0..OPUS_FRAME_SIZE)
            .map(|i| {
                let t = (n0 + i) as f32 / OPUS_SAMPLE_RATE as f32;
                let mut noise = || {
                    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (*seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
                };
                match kind {
                    "silence" => 0.0,
                    // a voiced vowel-like tone with a 4 Hz syllable envelope
                    "voiced" => {
                        let env = 0.5 + 0.5 * (std::f32::consts::TAU * 4.0 * t).sin();
                        env * 0.3
                            * ((std::f32::consts::TAU * 140.0 * t).sin()
                                + 0.5 * (std::f32::consts::TAU * 280.0 * t).sin()
                                + 0.25 * (std::f32::consts::TAU * 2_400.0 * t).sin())
                    }
                    "fricative" => 0.2 * noise(),
                    "quiet" => 0.001 * noise(),
                    "clipped" => (std::f32::consts::TAU * 300.0 * t).sin().signum(),
                    _ => unreachable!(),
                }
            })
            .collect()
    }

    /// The packet-size side channel is closed: speech, quiet speech sounds,
    /// pauses and digital silence all encode to one length (no DTX packets,
    /// no variable bitrate), so a packet's length tells the relay nothing
    /// about what was said.
    #[test]
    fn every_voice_packet_has_the_same_length() {
        let mut enc = Encoder::new().unwrap();
        let mut seed = 1u32;
        let mut n = 0usize;
        let mut sizes = std::collections::BTreeMap::<usize, usize>::new();
        // A talk with pauses: each segment ~0.4 s, many transitions
        for round in 0..6 {
            for kind in [
                "voiced",
                "silence",
                "fricative",
                "quiet",
                "voiced",
                "clipped",
                "silence",
            ] {
                for _ in 0..(20 + round) {
                    let pkt = enc.encode(&frame(kind, n, &mut seed)).unwrap();
                    *sizes.entry(pkt.len()).or_default() += 1;
                    n += OPUS_FRAME_SIZE;
                }
            }
        }
        assert_eq!(
            sizes.keys().copied().collect::<Vec<_>>(),
            vec![OPUS_CBR_PACKET_BYTES],
            "packet lengths seen (length: count): {sizes:?}"
        );
    }

    /// The talk of `every_voice_packet_has_the_same_length`, frame by frame.
    fn talk(rounds: usize) -> Vec<Vec<f32>> {
        let mut seed = 1u32;
        let mut n = 0usize;
        let mut out = Vec::new();
        for round in 0..rounds {
            for kind in [
                "voiced",
                "silence",
                "fricative",
                "quiet",
                "voiced",
                "clipped",
                "silence",
            ] {
                for _ in 0..(20 + round) {
                    out.push(frame(kind, n, &mut seed));
                    n += OPUS_FRAME_SIZE;
                }
            }
        }
        out
    }

    /// The burst-protection step closes the side channel the same way: one
    /// length for speech, quiet sounds, pauses and silence, with DRED in it.
    #[test]
    fn every_dred_packet_has_the_same_length() {
        let mut enc = Encoder::new().unwrap();
        enc.set_protection(Protection::Dred).unwrap();
        let mut sizes = std::collections::BTreeMap::<usize, usize>::new();
        let mut with_dred = 0;
        let mut dec = crate::decoder::Decoder::new().unwrap();
        for pcm in talk(6) {
            let pkt = enc.encode(&pcm).unwrap();
            *sizes.entry(pkt.len()).or_default() += 1;
            if dec.dred_parse(&pkt, 4 * OPUS_FRAME_SIZE as i32).unwrap() > 0 {
                with_dred += 1;
            }
            dec.decode(&pkt).unwrap();
        }
        assert_eq!(
            sizes.keys().copied().collect::<Vec<_>>(),
            vec![DRED_PACKET_BYTES],
            "packet lengths seen (length: count): {sizes:?}"
        );
        // It does carry DRED: the frames with sound in them (the encoder
        // leaves it out of silence; the length stays)
        assert!(with_dred > 500, "{with_dred} of 1029 packets carry DRED");
    }

    /// Switching between the steps (as a policy fed by loss reports does)
    /// never makes a third length, and each packet's length is the length
    /// of the step it was encoded in, whatever the audio: which of the two
    /// lengths the relay sees depends on the reports only.
    #[test]
    fn a_packets_length_is_its_steps_whatever_is_said() {
        let handle = ProtectionHandle::default();
        let mut enc = Encoder::new().unwrap().following(handle.clone());
        let mut seed = 7u32;
        let mut counts = std::collections::BTreeMap::<(Protection, usize), usize>::new();
        for (i, pcm) in talk(6).iter().enumerate() {
            // Reports at random moments, unrelated to the audio
            if i % 13 == 0 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                handle.set(if seed >> 31 == 1 {
                    Protection::Dred
                } else {
                    Protection::Fec
                });
            }
            let step = handle.get();
            let pkt = enc.encode(pcm).unwrap();
            assert_eq!(enc.protection(), step);
            *counts.entry((step, pkt.len())).or_default() += 1;
        }
        let lengths: Vec<_> = counts.keys().copied().collect();
        assert_eq!(
            lengths,
            vec![
                (Protection::Fec, OPUS_CBR_PACKET_BYTES),
                (Protection::Dred, DRED_PACKET_BYTES)
            ],
            "(step, length): count {counts:?}"
        );
    }

    #[test]
    fn a_report_asks_for_protection_by_its_counts() {
        let r = |up, n, lossy, worst| LossReport {
            uplink_permille: up,
            listeners: n,
            lossy_listeners: lossy,
            worst_downlink_permille: worst,
        };
        // Nothing lost, or less than 3 %
        assert!(!r(0, 1, 0, 0).asks_protection());
        assert!(!r(29, 5, 0, 29).asks_protection());
        // The talker's own uplink is in front of every listener
        assert!(r(30, 0, 0, 0).asks_protection());
        assert!(r(30, 50, 0, 0).asks_protection());
        // Up to 10 listeners the worst one decides
        assert!(r(0, 2, 1, 30).asks_protection());
        assert!(r(0, 10, 1, 200).asks_protection());
        // Above 10, a tenth of them must be lossy
        assert!(!r(0, 50, 4, 500).asks_protection());
        assert!(r(0, 50, 5, 40).asks_protection());
        assert!(r(0, 11, 2, 40).asks_protection());
        assert!(!r(0, 11, 1, 1000).asks_protection());
    }

    #[test]
    fn protection_comes_at_once_and_goes_after_a_calm_hold() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let lossy = LossReport {
            uplink_permille: 60,
            listeners: 1,
            ..Default::default()
        };
        let calm = LossReport {
            listeners: 1,
            ..Default::default()
        };
        let mut p = ProtectionPolicy::default();
        assert_eq!(p.report(&calm, s(0)), Protection::Fec);
        assert_eq!(p.report(&lossy, s(1)), Protection::Dred);
        // A link that bursts every few seconds stays protected
        for n in 2..=8 {
            assert_eq!(p.report(&calm, s(n)), Protection::Dred);
        }
        assert_eq!(p.report(&lossy, s(9)), Protection::Dred);
        assert_eq!(p.report(&calm, s(18)), Protection::Dred);
        assert_eq!(p.report(&calm, s(19)), Protection::Fec);
        // No reports at all (off air, or a relay that sends none) ends it too
        assert_eq!(p.report(&lossy, s(30)), Protection::Dred);
        assert_eq!(p.settle(s(35)), Protection::Dred);
        assert_eq!(p.settle(s(40)), Protection::Fec);
    }

    /// A relay can lie both ways, and as often as it likes: whatever it
    /// sends, the step changes at most twice in any `PROTECT_HOLD`.
    #[test]
    fn a_hostile_relay_cannot_flap_the_step() {
        let t0 = Instant::now();
        let lossy = LossReport {
            uplink_permille: 1000,
            ..Default::default()
        };
        let calm = LossReport::default();
        // 100 reports a second for two minutes: the greedy liar (asks the
        // moment protection went off, calm otherwise), and random liars
        for liar in 0..4u32 {
            let mut p = ProtectionPolicy::default();
            let mut changes = Vec::new();
            let mut was = p.step();
            let mut seed = liar;
            for i in 0..12_000u64 {
                let now = t0 + Duration::from_millis(10 * i);
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let ask = match liar {
                    0 => p.step() == Protection::Fec,
                    n => seed >> (24 + 2 * n) == 0,
                };
                let step = p.report(if ask { &lossy } else { &calm }, now);
                if step != was {
                    changes.push(now);
                    was = step;
                }
            }
            if liar == 0 {
                assert!(changes.len() >= 20, "{} changes", changes.len());
            }
            for w in changes.windows(3) {
                assert!(
                    w[2] - w[0] >= PROTECT_HOLD,
                    "liar {liar}: three changes within {:?}",
                    w[2] - w[0]
                );
            }
        }
    }
}
