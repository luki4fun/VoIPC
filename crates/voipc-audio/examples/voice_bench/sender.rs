//! The send side of the bench: the app's capture loop as a driver around the
//! PRODUCT code, in virtual time.
//!
//! Product code driven here (crates/voipc-audio):
//! - `capture::push_input`: the capture callback (input gain, then the ring;
//!   a full ring drops the newest samples), a mono 48 kHz device;
//! - `voice_send::FrameAssembler`: whole 20 ms frames out of the ring;
//! - `voice_send::CaptureChain`: the echo canceller, RNNoise, the voice
//!   detector (-40 dB, 300 ms hold), our own lane (no effect, no muffle: the
//!   app's default), the mic limiter and the encoder.
//!
//! What this file still models, as the app's driver does (network.rs
//! `spawn_capture_encode_task`): the loop around the gate (`voice_send::
//! on_air`; never muted here) with the voice gate's pre-roll
//! (`voice_send::PreRoll`), the end of transmission on the closing edge,
//! the sequence counter, and the release's EOT (commands.rs).
//!
//! Push-to-talk per press (`--mode ptt-cold|ptt-warm`, one press per phrase,
//! main.rs `--ptt`), paired on the same scenes:
//! - `ptt-cold` is 1.14's product: each press opens the device after
//!   `open` ms and builds a new chain (canceller, RNNoise, encoder), the
//!   reference cleared as the capture task does at its start; every frame
//!   goes out until the release, which drops what is not processed yet and
//!   sends the EOT;
//! - `ptt-warm` is 1.15's: one chain for the session, the device open from
//!   the start, the product `PttGate` (key edges through a `KeyLog`, capture
//!   stamps per callback) and `process_gated`, its own EOT after the flush.
//!
//! Both deliver each capture callback when its last sample was captured
//! (the other modes keep the matrix's earlier timing, so their rows do not
//! move).
//!
//! NOT modelled, on purpose:
//! - AES-GCM (`media_encrypt`). AES-GCM is bit-exact: the receiver decrypts
//!   exactly the Opus bytes that were sealed, so it cannot change audio. The
//!   bench hands the Opus bytes over in the clear between its own two
//!   simulated ends; nothing leaves the process.
//! - Device errors, media-key waits, SDK events, the UI level meter.
//!
//! Timing: the capture callback delivers `period` samples per call at the
//! capture clock; the loop pops what is there and, short of a whole frame,
//! sleeps `CAPTURE_POLL` (5 ms) plus a seeded 50-500 µs scheduling overshoot.

use std::sync::Arc;

use ringbuf::traits::{Consumer, Split};
use ringbuf::HeapRb;
use voipc_audio::capture::{push_input, CAPTURE_BUFFER_SIZE};
use voipc_audio::echo::EchoReference;
use voipc_audio::voice_send::{
    capture_stamps, on_air, CaptureChain, FrameAssembler, FrameEncoder, KeyLog, MicControls,
    PreRoll, PttGate, SendMode, StampReader, StampWriter,
};

const FRAME: usize = voipc_protocol::voice::OPUS_FRAME_SIZE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Vad,
    Always,
    /// Push-to-talk held for the whole run: the same branch as always-on
    /// (network.rs:6959), plus the release's EOT at the end (commands.rs:1461).
    PttHeld,
    /// One press per phrase, 1.14's chain per press (module notes).
    PttCold,
    /// One press per phrase, 1.15's chain kept open (module notes).
    PttWarm,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "vad" => Self::Vad,
            "always" => Self::Always,
            "ptt" | "ptt-held" => Self::PttHeld,
            "ptt-cold" => Self::PttCold,
            "ptt-warm" => Self::PttWarm,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Vad => "vad",
            Self::Always => "always",
            Self::PttHeld => "ptt-held",
            Self::PttCold => "ptt-cold",
            Self::PttWarm => "ptt-warm",
        }
    }

    /// One press per phrase (main.rs `--ptt`).
    pub fn presses(self) -> bool {
        matches!(self, Self::PttCold | Self::PttWarm)
    }
}

/// Diagnostic what-ifs (NOT the product): `--diag no-dtx` encodes with the
/// app's settings except DTX (encoder.rs `Encoder::new` with
/// `set_dtx(false)`), `--diag no-aec` builds the chain without its echo
/// canceller. Off unless asked for; every counters.json records them under
/// args.diag.
#[derive(Clone, Copy, Default, Debug)]
pub struct Diag {
    pub no_dtx: bool,
    pub no_aec: bool,
    /// B3 negative control (receiver side, NOT the product): a lost frame is
    /// concealed with `decode_lost` (PLC) even when the next packet is there
    /// (`Lane::set_fec(false)`).
    pub no_fec: bool,
}

/// The protection step the sender runs (`--protect`, 1.15.0 T3.3): the
/// default step (`off`), the burst-protection step from the first frame
/// (`dred`, or with other parameters to choose them), or the app's policy
/// fed by a modelled relay summary each second (`auto`, see main.rs).
#[derive(Clone, Debug, Default)]
pub enum Protect {
    #[default]
    Off,
    Fixed(voipc_audio::encoder::StepParams),
    Auto(voipc_audio::encoder::ProtectionHandle),
}

impl Protect {
    pub fn parse(s: &str) -> Option<Self> {
        use voipc_audio::encoder::{Protection, StepParams};
        Some(match s {
            "off" => Self::Off,
            "dred" => Self::Fixed(Protection::Dred.params()),
            "auto" => Self::Auto(Default::default()),
            _ => {
                // dred:BITRATE:LOSS_PERC:DURATION_10MS
                let mut it = s.strip_prefix("dred:")?.split(':');
                let p = StepParams {
                    bitrate: it.next()?.parse().ok()?,
                    loss_perc: it.next()?.parse().ok()?,
                    dred_duration: it.next()?.parse().ok()?,
                };
                Self::Fixed(p)
            }
        })
    }

    pub fn name(&self) -> String {
        match self {
            Self::Off => "off".into(),
            Self::Fixed(p) => format!("dred:{}:{}:{}", p.bitrate, p.loss_perc, p.dred_duration),
            Self::Auto(_) => "auto".into(),
        }
    }
}

enum Enc {
    App(voipc_audio::encoder::Encoder),
    NoDtx(audiopus::coder::Encoder),
}

impl Enc {
    fn new(diag: Diag, protect: &Protect) -> Self {
        if !diag.no_dtx {
            let e = voipc_audio::encoder::Encoder::new().expect("opus encoder");
            return Enc::App(match protect {
                Protect::Off => e,
                Protect::Fixed(p) => {
                    let mut e = e;
                    e.set_step_params(*p).expect("protection step");
                    e
                }
                Protect::Auto(h) => e.following(h.clone()),
            });
        }
        use audiopus::{Application, Channels, SampleRate, Signal};
        let mut e =
            audiopus::coder::Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip)
                .expect("opus encoder");
        e.set_bitrate(audiopus::Bitrate::BitsPerSecond(
            voipc_protocol::voice::OPUS_BITRATE,
        ))
        .unwrap();
        e.set_inband_fec(true).unwrap();
        e.set_packet_loss_perc(15).unwrap();
        e.set_signal(Signal::Voice).unwrap();
        e.set_dtx(false).unwrap();
        Enc::NoDtx(e)
    }
}

impl FrameEncoder for Enc {
    fn encode(&mut self, pcm: &[f32]) -> anyhow::Result<Vec<u8>> {
        match self {
            Enc::App(e) => e.encode(pcm),
            Enc::NoDtx(e) => {
                let mut output = vec![0u8; 512];
                let len = e.encode_float(pcm, &mut output)?;
                output.truncate(len);
                Ok(output)
            }
        }
    }
}

pub enum Packet {
    Voice { seq: u32, data: Vec<u8> },
    Eot,
}

#[derive(Default, Debug, Clone)]
pub struct SCounters {
    pub frames_processed: u64,
    pub frames_sent: u64,
    pub eots: u64,
    pub vad_opens: u64,
    pub vad_closes: u64,
    pub capture_overflow_samples: u64,
    /// Samples above full scale after the input gain (before AEC).
    pub input_over_full_scale: u64,
    /// Frames the mic limiter turned down (any sample reduced).
    pub mic_limiter_frames: u64,
    pub bytes: u64,
    /// Packets of ≤ 2 bytes: Opus DTX frames.
    pub dtx_packets: u64,
    pub encode_errors: u64,
    /// Packets not of the default step's length: sent in the
    /// burst-protection step (`--protect`).
    pub dred_packets: u64,
    /// Packet lengths seen (length: count), for the size proof.
    pub sizes: std::collections::BTreeMap<usize, u64>,
    /// Push-to-talk per press: chains built (cold: one per press that
    /// opened), and presses that ended before the device opened.
    pub chains: u64,
    pub presses_unopened: u64,
}

/// The warm push-to-talk gate's state (the app's capture task holds the same).
struct Warm {
    t0: std::time::Instant,
    keys: KeyLog,
    gate: PttGate,
    writer: StampWriter,
    stamps: StampReader,
    edges: Vec<voipc_audio::voice_send::KeyEdge>,
}

pub struct Sender {
    mode: Mode,
    ns: bool,
    gain: f32,
    prod: ringbuf::HeapProd<f32>,
    cons: ringbuf::HeapCons<f32>,
    /// `push_input`'s scratch
    mono: Vec<f32>,
    resampled: Vec<f32>,
    frame: FrameAssembler,
    chain: CaptureChain<Enc>,
    was_on_air: bool,
    pre_roll: PreRoll,
    /// One frame's copy for [`Sender::send_one`].
    frame_scratch: Vec<f32>,
    seq: u32,
    vad_was: bool,
    pub c: SCounters,
    /// Per processed sample, for echo scenes: after the canceller, and what
    /// went into the encoder (zero while the gate was shut).
    pub record: bool,
    pub aec_out: Vec<f32>,
    pub sent: Vec<f32>,
    diag: Diag,
    /// The protection step every chain's encoder runs (`--protect`).
    protect: Protect,
    reference: Arc<EchoReference>,
    /// The next processed frame's first sample, in mic samples (cold: the
    /// device sees nothing while it is closed).
    pos: u64,
    /// Cold: the device is open, and it just opened.
    open: bool,
    reopened: bool,
    warm: Option<Warm>,
}

/// What the chain reads per frame: the app's defaults (VAD -50 dB, -40 with
/// noise suppression off; no lane effect), noise suppression as asked, and
/// the recording tap.
struct BenchMic<'a> {
    ns: bool,
    gain: f32,
    aec_out: Option<&'a mut Vec<f32>>,
}

impl MicControls for BenchMic<'_> {
    fn noise_suppression(&self) -> bool {
        self.ns
    }
    fn vad_threshold_db(&self) -> f32 {
        vad_threshold_db(self.ns)
    }
    fn input_gain(&self) -> f32 {
        self.gain
    }
    fn sender_lane(&self) -> u32 {
        0
    }
    fn after_echo(&mut self, pcm: &[f32]) {
        if let Some(rec) = self.aec_out.as_mut() {
            rec.extend_from_slice(pcm);
        }
    }
}

/// The app's default voice-activation threshold (client config.rs): -50 dB
/// with noise suppression on, 1.14's -40 with it off, which is where a fresh
/// install's threshold goes when noise suppression is switched off (W4R-3).
fn vad_threshold_db(ns: bool) -> f32 {
    if ns {
        -50.0
    } else {
        -40.0
    }
}

impl Sender {
    /// `reference` is what the near end's speakers play (the echo scene
    /// replays it in time); the chain cancels it unless `--diag no-aec`.
    pub fn new(
        mode: Mode,
        ns: bool,
        gain: f32,
        record: bool,
        diag: Diag,
        protect: &Protect,
        reference: Arc<EchoReference>,
    ) -> Self {
        let (prod, cons) = HeapRb::<f32>::new(CAPTURE_BUFFER_SIZE).split();
        let chain = Self::chain(diag, protect, &reference);
        let warm = (mode == Mode::PttWarm).then(|| {
            let (writer, stamps) = capture_stamps();
            let keys = KeyLog::new();
            Warm {
                t0: std::time::Instant::now(),
                gate: PttGate::new(keys.begin()),
                keys,
                writer,
                stamps,
                edges: Vec::new(),
            }
        });
        Self {
            mode,
            ns,
            gain,
            prod,
            cons,
            mono: Vec::new(),
            resampled: Vec::new(),
            frame: FrameAssembler::new(FRAME),
            chain,
            was_on_air: false,
            pre_roll: PreRoll::new(FRAME),
            frame_scratch: Vec::with_capacity(FRAME),
            seq: 0,
            vad_was: false,
            c: SCounters::default(),
            record,
            aec_out: Vec::new(),
            sent: Vec::new(),
            diag,
            protect: protect.clone(),
            reference,
            pos: 0,
            open: mode != Mode::PttCold,
            reopened: false,
            warm,
        }
    }

    /// What the capture task builds when it starts.
    fn chain(diag: Diag, protect: &Protect, reference: &Arc<EchoReference>) -> CaptureChain<Enc> {
        // every frame sets the threshold again from `BenchMic`
        let chain = CaptureChain::new(Enc::new(diag, protect), vad_threshold_db(true));
        if diag.no_aec {
            chain
        } else {
            chain.with_echo(reference.clone())
        }
    }

    fn at(&self, w: &Warm, ns: u64) -> std::time::Instant {
        let _ = self;
        w.t0 + std::time::Duration::from_nanos(ns)
    }

    /// Push-to-talk per press. Warm: the key's edge at `t_ns`. Cold: `down`
    /// is the device opening for a press (its new chain), `!down` the
    /// release, which ends the capture task and sends the EOT.
    pub fn key(&mut self, down: bool, t_ns: u64) -> Vec<Packet> {
        match self.mode {
            Mode::PttWarm => {
                let w = self.warm.as_ref().unwrap();
                w.keys.set_at(down, self.at(w, t_ns));
                Vec::new()
            }
            Mode::PttCold if down => {
                // spawn_capture_encode_task: a new chain, the reference
                // cleared, a ring that starts empty
                self.chain = Self::chain(self.diag, &self.protect, &self.reference);
                self.reference.clear();
                while self.cons.try_pop().is_some() {}
                self.frame.clear();
                self.open = true;
                self.reopened = true;
                self.was_on_air = false;
                self.c.chains += 1;
                Vec::new()
            }
            Mode::PttCold => {
                // stop_capture: the loop ends at the flag; what is not
                // processed yet is dropped; the EOT after the join
                if !std::mem::replace(&mut self.open, false) {
                    self.c.presses_unopened += 1;
                }
                if self.was_on_air {
                    self.was_on_air = false;
                }
                self.c.eots += 1;
                vec![Packet::Eot]
            }
            _ => Vec::new(),
        }
    }

    /// Keep the per-sample recordings on the mic timeline across what a
    /// closed device never saw.
    fn pad_records(&mut self, upto: u64) {
        if self.record {
            for r in [&mut self.aec_out, &mut self.sent] {
                if (r.len() as u64) < upto {
                    r.resize(upto as usize, 0.0);
                }
            }
        }
    }

    /// [`Sender::capture_callback_at`] without push-to-talk per press (the
    /// queue bench shares this file).
    #[allow(dead_code)]
    pub fn capture_callback(&mut self, data: &[f32]) {
        self.capture_callback_at(data, 0, 0)
    }

    /// The capture callback for a mono 48 kHz device (`push_input`): the
    /// ring at unity (the app's input gain is the chain's, behind the echo
    /// canceller: `BenchMic::input_gain`) (a full ring drops the newest samples). `first` is the
    /// mic index of `data[0]`, captured at `t_ns` (warm push-to-talk stamps
    /// it; a cold device that is closed drops it).
    pub fn capture_callback_at(&mut self, data: &[f32], first: u64, t_ns: u64) {
        if !self.open {
            return;
        }
        if std::mem::take(&mut self.reopened) {
            // the first samples after an open: frames count from here
            self.pos = first;
        }
        let g = self.gain;
        self.c.input_over_full_scale += data.iter().filter(|s| (*s * g).abs() > 1.0).count() as u64;
        let pushed = push_input(
            &mut self.prod,
            data,
            1,
            1.0,
            &mut None,
            &mut self.mono,
            &mut self.resampled,
        );
        self.c.capture_overflow_samples += (data.len() - pushed) as u64;
        if let Some(w) = self.warm.as_mut() {
            let at = w.t0 + std::time::Duration::from_nanos(t_ns);
            w.writer.stamp(at, pushed);
        }
    }

    /// One wake of the capture thread: process every whole frame that is
    /// there. Returns the packets sent, in order.
    pub fn poll(&mut self) -> Vec<Packet> {
        let mut out = Vec::new();
        while self.frame.fill(&mut self.cons) {
            self.process_frame(&mut out);
            self.frame.clear();
        }
        out // short of a frame: sleep CAPTURE_POLL
    }

    fn process_frame(&mut self, out: &mut Vec<Packet>) {
        self.c.frames_processed += 1;
        let start = self.pos;
        self.pad_records(start);
        self.pos += FRAME as u64;
        let pcm = self.frame.frame_mut();
        let mut mic = BenchMic {
            ns: self.ns,
            gain: self.gain,
            aec_out: self.record.then_some(&mut self.aec_out),
        };
        let f = match self.warm.as_mut() {
            // the app's order: the samples, then the key's edges, then the
            // gated chain
            Some(w) => {
                w.edges.clear();
                w.keys.take(&mut w.edges);
                for &e in &w.edges {
                    w.gate.edge(e);
                }
                self.chain
                    .process_gated(pcm, &mut mic, &mut w.gate, &mut w.stamps, start)
            }
            None => {
                let mut f = self.chain.process(pcm, &mut mic);
                // cold push-to-talk: the capture runs only while the key is down
                f.pressed = self.mode == Mode::PttCold;
                f
            }
        };
        let voice_detected = f.voice;
        if voice_detected != self.vad_was {
            if voice_detected {
                self.c.vad_opens += 1;
            } else {
                self.c.vad_closes += 1;
            }
            self.vad_was = voice_detected;
        }
        // The app's send gate (never muted here)
        let mode = match self.mode {
            Mode::PttHeld | Mode::Always => SendMode::AlwaysOn,
            Mode::Vad => SendMode::VoiceActivation,
            Mode::PttCold | Mode::PttWarm => SendMode::PushToTalk,
        };
        let on_air = on_air(mode, &f, false);
        // The voice gate's pre-roll: the frames from just before it opened
        // go out first, in order (voice-activated mode only)
        let mut burst: Vec<Vec<f32>> = Vec::new();
        for kept in self.pre_roll.step(mode, false, on_air, f.fx, pcm) {
            burst.push(std::mem::take(kept));
        }
        if !burst.is_empty() {
            if self.record {
                // they were recorded as not sent while the gate was shut
                let keep = self.sent.len() - burst.len() * FRAME;
                self.sent.truncate(keep);
            }
            for kept in &mut burst {
                self.send_one(kept, out);
            }
            self.pre_roll = PreRoll::new(FRAME);
        }
        if on_air != self.was_on_air {
            self.was_on_air = on_air;
            if !on_air {
                // the phrase ended, say so
                out.push(Packet::Eot);
                self.c.eots += 1;
            }
        }
        if !on_air {
            self.chain.hold(f.fx);
            if self.record {
                self.sent.extend(std::iter::repeat_n(0.0, FRAME));
            }
            return;
        }
        let mut frame = std::mem::take(&mut self.frame_scratch);
        frame.clear();
        frame.extend_from_slice(self.frame.frame_mut());
        self.send_one(&mut frame, out);
        self.frame_scratch = frame;
    }

    /// Limit, encode and send one frame that goes out.
    fn send_one(&mut self, pcm: &mut [f32], out: &mut Vec<Packet>) {
        let before: Vec<f32> = pcm.to_vec();
        self.chain.limit(pcm);
        if before.iter().zip(pcm.iter()).any(|(a, b)| a != b) {
            self.c.mic_limiter_frames += 1;
        }
        if self.record {
            self.sent.extend_from_slice(pcm);
        }
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        match self.chain.encode(pcm) {
            Ok(data) => {
                self.c.frames_sent += 1;
                self.c.bytes += data.len() as u64;
                *self.c.sizes.entry(data.len()).or_default() += 1;
                if data.len() != voipc_protocol::voice::OPUS_CBR_PACKET_BYTES {
                    self.c.dred_packets += 1;
                }
                if data.len() <= 2 {
                    self.c.dtx_packets += 1;
                }
                // (AES-GCM seal + open skipped: bit-exact, see module doc)
                out.push(Packet::Voice { seq, data });
            }
            Err(_) => self.c.encode_errors += 1,
        }
    }

    /// Releasing push-to-talk: commands.rs:1440-1465 sends an EOT after the
    /// capture task has stopped.
    pub fn release(&mut self) -> Option<Packet> {
        (self.mode == Mode::PttHeld).then(|| {
            self.c.eots += 1;
            Packet::Eot
        })
    }

    pub fn sequence(&self) -> u32 {
        self.seq
    }
}
