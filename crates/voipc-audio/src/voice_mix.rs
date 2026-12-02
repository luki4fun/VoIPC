//! The voice mixer's core: one remote stream's lane, and the arithmetic of the
//! device-clocked mix loop.
//!
//! The app's `voice_mixer_task` (client/src-tauri/src/network.rs) and the voice
//! bench (`examples/voice_bench`) both run this code, so what the bench
//! measures is what ships. What lives here:
//! - [`Lane`]: one remote stream (a talker's voice, or a screen share's audio):
//!   its jitter buffer and decoder, the drain after an end of transmission,
//!   FEC/PLC concealment, surplus shedding with its crossfade, and the lane's
//!   render chain.
//! - [`Playout`]: the playback ring's cushion, sized from the device's own
//!   callbacks over a rolling statistics window; the output limiter; the
//!   hand-over of what plays to the echo canceller; the per-channel
//!   resampling into the device ring.
//! - [`wake`]: what the loop waits for before it mixes the next frame.
//!
//! What stays in the app: sockets and decryption, the device and its
//! restarts, settings and volumes, spatial placement, effects and layers,
//! deafen, the settings panel's test voice, meters and events.
//!
//! Time is read through a [`Clock`] (the app's [`WallClock`], or the bench's
//! virtual one), and waiting is the driver's: [`wake`] says what to wait for,
//! the app sleeps on tokio, the bench advances its event queue.

use std::time::{Duration, Instant};

use ringbuf::traits::{Observer, Producer};

use crate::clock::{Clock, WallClock};
use crate::decoder::Decoder;
use crate::jitter::{JitterBuffer, JitterFrame, PopKind, LOSS_DEPTH};
use crate::mixer::{crossfade_into, Limiter, SourceChain};
use crate::resample::Resampler;

/// Least cushion kept in the playback ring, in 20ms frames. Also what is
/// used until the device has said how much it takes at once. 60ms matches
/// what the old timer-driven mixer held while audio was flowing, so this
/// is not a latency change — it is the same depth, never allowed to drain.
/// Kept at 3 with the mixer on its own thread (1.15): a smaller floor only
/// pays on 10 ms (WASAPI) and Oboe callbacks, and needs those devices'
/// scheduling measured first (the 0.10.0 crack class).
pub const MIN_FILL_FRAMES: usize = 3;
/// Runaway guard, and it must stay below the ring's 10-frame capacity: a
/// cushion that could not fit another whole frame would have `push_slice`
/// write half of one, and half a stereo frame swaps the channels for the
/// rest of the session.
pub const MAX_FILL_FRAMES: usize = 8;
/// How long to wait for the device before looking around anyway: a dead
/// device stops calling back, and a restart request still has to be seen.
pub const WAKE_TIMEOUT: Duration = Duration::from_millis(20);
/// How often the device's appetite is re-read.
pub const STATS_WINDOW: Duration = Duration::from_secs(1);
/// Sources with no packets for this long are dropped (also covers user leave).
pub const SOURCE_IDLE_PRUNE: Duration = Duration::from_secs(60);
/// The jitter delay a new lane starts with, in 20 ms frames.
pub const LANE_START_DELAY: usize = 2;
/// Samples a lane fades over where it stops or starts mid-waveform (2 ms):
/// a step to or from zero is a click. The browser mixer's `FADE`.
pub const LANE_FADE: usize = 96;
/// A lane whose last sample is below this stops without a fade tail: the
/// step is under -80 dBFS.
const FADE_FLOOR: f32 = 1e-4;
/// How far back (in frames, 20 s) a voice sequence still counts as "before"
/// another for the end-of-transmission ordering. Further apart, the two are
/// unrelated (a counter that restarted), and nothing is dropped or ignored.
const SEQ_WINDOW: u32 = 1000;

/// The loss depth of a talker whose packets carry DRED (1.15.0, T3.3): one
/// frame deeper than [`LOSS_DEPTH`], so that after a run of lost frames the
/// first packet behind it is there before the run's first frame is due, and
/// its DRED rebuilds the run instead of the concealment guessing it.
pub const DRED_LOSS_DEPTH: usize = LOSS_DEPTH + 1;
/// The furthest back a lost frame is rebuilt from a later packet's DRED, in
/// frames (the sender's `encoder::DRED_DURATION` writes up to 250 ms, but a
/// constant-size packet seldom has room for that much; a hole older than
/// this is long concealed).
const DRED_MAX_FRAMES: u32 = 10;

/// `a` is `b` or comes after it, by less than [`SEQ_WINDOW`] (wrap-safe).
fn at_or_after(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) < SEQ_WINDOW
}

/// What a lane did while making a frame, for the caller's statistics. Every
/// method defaults to nothing; the app counts played and lost frames, the
/// bench everything.
pub trait LaneEvents {
    /// A frame decoded from its own packet.
    fn ready(&mut self) {}
    /// A frame concealed: `kind` is how the jitter buffer found it missing,
    /// `fec` whether a later packet rebuilt it (the next one's in-band FEC,
    /// or DRED) or else PLC concealed it.
    fn lost(&mut self, _kind: PopKind, _fec: bool) {}
    /// Of the frames `lost` reported rebuilt, this one came from a later
    /// packet's DRED (reported right after its `lost`).
    fn dred(&mut self) {}
    /// A stall ran past the bridge and the jitter buffer re-armed.
    fn rebuffer(&mut self) {}
    /// An end of transmission's tail drained and the jitter buffer was reset.
    fn eot_reset(&mut self) {}
    /// A standing surplus: one frame of two is shed.
    fn surplus(&mut self) {}
    /// Of a surplus pair, the second (louder) frame was the one kept.
    fn surplus_kept_second(&mut self) {}
}

impl LaneEvents for () {}

/// One frame out of a [`Lane`].
pub enum LaneFrame {
    /// Nothing to play: still buffering, a stall past the bridge, or (with
    /// `drained`) the tail of a transmission has just played out. The caller
    /// closes the lane's chain (`lane.chain.stop(.., drained, ..)`).
    Silent { drained: bool },
    /// A decoded or concealed 20 ms mono frame, any shed crossfade applied.
    Pcm(Vec<f32>),
    /// The decoder failed on this frame; nothing is played for it.
    Error(anyhow::Error),
}

/// One remote audio stream feeding the mixer: voice per session, or a
/// screen-share audio stream.
pub struct Lane<C: Clock + Clone = WallClock> {
    clock: C,
    jitter: JitterBuffer<C>,
    decoder: Decoder,
    /// EndOfTransmission seen — the mixer resets the jitter buffer once the
    /// buffered tail has fully drained (an immediate reset would clip it).
    eot_received: bool,
    /// The pending end of transmission said where the next phrase starts:
    /// only then is what waits for a full cushion known to be the ended
    /// phrase's own, so only then does it play at once. An unsequenced end
    /// (a 1.14 sender) can arrive after the next phrase's first packet, and
    /// ending that phrase's wait would play it with no cushion and drain it.
    eot_sequenced: bool,
    /// The sequence the talker's next phrase starts at, from the last end of
    /// transmission that carried one: voice before it belongs to a phrase
    /// that has ended. Kept after the drain (stragglers, repeats).
    phrase_end: Option<u32>,
    /// The newest voice sequence pushed (wrap-safe), to tell a stale end of
    /// transmission from a current one.
    newest: Option<u32>,
    /// Nothing played last frame: the next frame fades in.
    gap: bool,
    /// The last sample this lane played (mono, before its chain): where a
    /// fade-out starts.
    last: f32,
    /// A fade-out tail just played; the `Silent` it stood in for is owed.
    stop_owed: Option<bool>,
    last_activity: Instant,
    /// This lane's whole chain — effect, room, gains — so the next frame
    /// carries on from where the last one left off instead of stepping.
    pub chain: SourceChain,
    /// The frame a surplus shed dropped after the one it kept, to be faded
    /// into the frame that follows (H3-10).
    shed: Option<Vec<f32>>,
    /// Conceal a lost frame from the next packet's FEC when it is there.
    /// Always on in the app; only the bench's negative control turns it off.
    fec: bool,
    /// The sequence of the packet whose DRED the decoder holds, and how
    /// many samples back it reaches (0: it carries none). A run of lost
    /// frames is rebuilt from one parse of the packet behind it.
    dred_from: Option<(u32, i32)>,
}

impl Lane {
    /// A new lane on the wall clock.
    pub fn new() -> anyhow::Result<Self> {
        Self::with_clock(WallClock)
    }
}

impl<C: Clock + Clone> Lane<C> {
    /// [`Lane::new`] on the given clock.
    pub fn with_clock(clock: C) -> anyhow::Result<Self> {
        Ok(Self {
            jitter: JitterBuffer::with_clock(LANE_START_DELAY, clock.clone()),
            decoder: Decoder::new()?,
            eot_received: false,
            eot_sequenced: false,
            phrase_end: None,
            newest: None,
            gap: true,
            last: 0.0,
            stop_owed: None,
            last_activity: clock.now(),
            chain: SourceChain::default(),
            shed: None,
            fec: true,
            dred_from: None,
            clock,
        })
    }

    /// A voice packet from the receive path. A packet of a new phrase calls
    /// a pending drain off. With an end of transmission that said where the
    /// next phrase starts, an older packet is the ended phrase's own: it
    /// plays with its phrase while the drain is pending (the end overtook
    /// it), and is dropped once the phrase has drained, rather than left
    /// waiting to play in front of the next one.
    pub fn push_voice(&mut self, sequence: u32, opus: Vec<u8>) {
        self.last_activity = self.clock.now();
        let ended = self
            .phrase_end
            .is_some_and(|end| end != sequence && at_or_after(end, sequence));
        if ended {
            if !self.eot_received {
                return;
            }
        } else {
            self.eot_received = false;
        }
        if self
            .newest
            .is_none_or(|n| at_or_after(sequence, n) || !at_or_after(n, sequence))
        {
            self.newest = Some(sequence);
        }
        self.jitter.push(sequence, opus);
    }

    /// A screen-share audio packet: as voice, without touching the
    /// end-of-transmission flag (a share never sends one).
    pub fn push_screen(&mut self, sequence: u32, opus: Vec<u8>) {
        self.jitter.push(sequence, opus);
        self.last_activity = self.clock.now();
    }

    /// The sender said its phrase ended, without saying where (a 1.14
    /// desktop sender): reset once the buffered tail played, and any voice
    /// packet after it calls that off. The decoder stays alive for
    /// continuity across bursts.
    pub fn end_of_transmission(&mut self) {
        self.eot_received = true;
        self.eot_sequenced = false;
    }

    /// The sender said its phrase ended and that its next phrase starts at
    /// `next_sequence` (1.15 senders and every browser; 0 means "not said",
    /// as [`Lane::end_of_transmission`]). Senders repeat it, so it is taken
    /// once: a copy of the one already taken is ignored, and so is one that
    /// is stale because voice of the next phrase is already here (a late
    /// copy must not cut the next phrase short). Returns whether it was
    /// taken: only then is the talker's speaking indicator turned off.
    pub fn end_of_transmission_at(&mut self, next_sequence: u32) -> bool {
        if next_sequence == 0 {
            self.end_of_transmission();
            return true;
        }
        if self.phrase_end == Some(next_sequence)
            || self.newest.is_some_and(|n| at_or_after(n, next_sequence))
        {
            return false;
        }
        self.phrase_end = Some(next_sequence);
        self.eot_received = true;
        self.eot_sequenced = true;
        true
    }

    /// The jitter buffer's loss depth (see [`JitterBuffer::set_loss_depth`]):
    /// the hook a talker's redundancy (DRED, T3.3) deepens it through.
    pub fn set_loss_depth(&mut self, frames: usize) {
        self.jitter.set_loss_depth(frames);
    }

    /// Whether a packet came within [`SOURCE_IDLE_PRUNE`]; the mixer drops
    /// lanes that did not.
    pub fn is_active(&self) -> bool {
        self.clock.now().duration_since(self.last_activity) < SOURCE_IDLE_PRUNE
    }

    /// This lane's jitter buffer (statistics).
    pub fn jitter(&self) -> &JitterBuffer<C> {
        &self.jitter
    }

    /// The bench's negative control only: conceal every lost frame with PLC,
    /// even when the next packet's FEC is there. The app never calls this.
    #[doc(hidden)]
    pub fn set_fec(&mut self, on: bool) {
        self.fec = on;
    }

    /// The next 20 ms of this lane, for the mixer's frame.
    pub fn next_frame(&mut self, events: &mut impl LaneEvents) -> LaneFrame {
        // The frame after a fade-out tail: the stop it stood in for
        if let Some(drained) = self.stop_owed.take() {
            return LaneFrame::Silent { drained };
        }
        if self.eot_received && self.eot_sequenced {
            // Nothing follows a sequenced end (anything older than where the
            // next phrase starts is its phrase's own, anything newer called
            // it off): what waits for a full cushion plays now
            self.jitter.end_buffering();
        }
        // End of transmission: the buffered tail has drained
        let drained = self.eot_received && self.jitter.is_empty();
        if drained {
            self.jitter.reset();
            self.eot_received = false;
            events.eot_reset();
        }
        let Some(frame) = (if drained { None } else { self.jitter.pop() }) else {
            if !drained && self.jitter.last_pop() == PopKind::Rebuffer {
                events.rebuffer();
            }
            self.shed = None; // nothing follows it now
            return self.stop(drained);
        };
        let mut pcm = match self.decode(frame, events) {
            Ok(pcm) => pcm,
            Err(e) => {
                self.gap = true; // nothing plays for it: the next frame fades in
                self.last = 0.0;
                return LaneFrame::Error(e);
            }
        };
        if let Some(dropped) = self.shed.take() {
            crossfade_into(&dropped, &mut pcm);
        }
        // A stream that never pauses has no reset to lose latency at, so a
        // standing surplus is shed here instead. Both frames are decoded so
        // Opus runs on, and the cut lands on the quieter one — faded from the
        // frame that would have played, so the joint does not click: at once
        // when the second frame is kept, at the start of the next one when
        // the first is.
        if self.jitter.take_surplus() {
            events.surplus();
            if let Some(Ok(mut next)) = self.jitter.pop().map(|f| self.decode(f, events)) {
                let energy = |pcm: &[f32]| pcm.iter().map(|s| s * s).sum::<f32>();
                if energy(&next) > energy(&pcm) {
                    crossfade_into(&pcm, &mut next);
                    pcm = next;
                    events.surplus_kept_second();
                } else {
                    self.shed = Some(next);
                }
            }
        }
        // Starting after silence: the first sample is wherever the waveform is
        if std::mem::take(&mut self.gap) {
            let n = LANE_FADE.min(pcm.len());
            for (i, s) in pcm[..n].iter_mut().enumerate() {
                *s *= i as f32 / LANE_FADE as f32;
            }
        }
        self.last = pcm.last().copied().unwrap_or(0.0);
        LaneFrame::Pcm(pcm)
    }

    /// Nothing to play this frame. A lane that was playing stops
    /// mid-waveform, and a step to zero is a click: it plays one more frame,
    /// a [`LANE_FADE`]-sample decay from its last sample (through its own
    /// chain, so the tail has the lane's gain, pan and effect), and the
    /// `Silent` is owed to the next frame.
    fn stop(&mut self, drained: bool) -> LaneFrame {
        let was_playing = !std::mem::replace(&mut self.gap, true);
        let last = std::mem::take(&mut self.last);
        if was_playing && last.abs() > FADE_FLOOR {
            let mut tail = vec![0.0; voipc_protocol::voice::OPUS_FRAME_SIZE];
            for (i, s) in tail[..LANE_FADE].iter_mut().enumerate() {
                *s = last * (1.0 - (i + 1) as f32 / LANE_FADE as f32);
            }
            self.stop_owed = Some(drained);
            return LaneFrame::Pcm(tail);
        }
        LaneFrame::Silent { drained }
    }

    /// One frame out of the jitter buffer, concealed if it was lost: FEC from
    /// the next packet when it is here, else PLC.
    fn decode(
        &mut self,
        frame: JitterFrame,
        events: &mut impl LaneEvents,
    ) -> anyhow::Result<Vec<f32>> {
        match frame {
            JitterFrame::Ready(data) => {
                events.ready();
                self.decoder.decode(&data)
            }
            JitterFrame::Lost => {
                let kind = self.jitter.last_pop();
                // The next packet carries in-band FEC for the lost frame
                if let Some(next) = self.jitter.peek_next().filter(|_| self.fec) {
                    events.lost(kind, true);
                    return self.decoder.decode_fec(next);
                }
                // A later packet's DRED reaches back over a run of them
                if kind == PopKind::LostGap && self.fec {
                    if let Some(pcm) = self.dred_frame() {
                        events.lost(kind, true);
                        events.dred();
                        return Ok(pcm);
                    }
                }
                events.lost(kind, false);
                self.decoder.decode_lost()
            }
        }
    }

    /// The lost frame just popped, rebuilt from the DRED of the first packet
    /// buffered after it, when that packet carries DRED reaching back to it.
    /// The packet is parsed once for the whole run; what the parse finds
    /// sets this talker's loss depth ([`DRED_LOSS_DEPTH`] with DRED,
    /// [`LOSS_DEPTH`] without), so a talker who protects its stream gets the
    /// playout depth that lets the protection arrive in time, and one who
    /// stops gets the default back at its next run of losses.
    fn dred_frame(&mut self) -> Option<Vec<f32>> {
        // Voice only: a screen share's audio never carries DRED
        self.newest?;
        let (seq, back, packet) = self.jitter.first_after_lost()?;
        // One back is the next packet, whose in-band FEC was looked for
        if !(2..=DRED_MAX_FRAMES).contains(&back) {
            return None;
        }
        let offset = (back as usize * voipc_protocol::voice::OPUS_FRAME_SIZE) as i32;
        let reach = match self.dred_from {
            Some((from, reach)) if from == seq => reach,
            _ => {
                // The oldest frame of the run comes first, so this parse
                // reaches as far back as the rest of the run needs
                let reach = self.decoder.dred_parse(packet, offset).unwrap_or(0);
                self.dred_from = Some((seq, reach));
                self.jitter.set_loss_depth(if reach > 0 {
                    DRED_LOSS_DEPTH
                } else {
                    LOSS_DEPTH
                });
                reach
            }
        };
        if offset > reach {
            return None;
        }
        self.decoder.decode_dred(offset).ok()
    }
}

/// Frames the device output fades over where it stops or resumes
/// mid-waveform (2 ms at 48 kHz), as a lane does.
pub const DEVICE_FADE: usize = 96;
/// Frames a short read fades what it did get over (as before 1.15).
const PARTIAL_FADE: usize = 32;

/// The playback device's side of never cracking: what one stream's callback
/// keeps between its calls so its output never steps.
/// - A read that comes up short fades what it did get to zero.
/// - A read that finds the ring empty while sound was playing decays from the
///   last pair it gave the device over [`DEVICE_FADE`] frames.
/// - The first sound after a short read, and a fresh stream's first sound
///   (after its silent prime), fade in over [`DEVICE_FADE`] frames.
/// - Each hole is counted once, whether its first read was empty or partial.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputFade {
    /// The last pair the device was given.
    pub(crate) last: [f32; 2],
    /// Where the running decay started.
    pub(crate) hold: [f32; 2],
    /// Frames of the decay done; `DEVICE_FADE`: none running.
    pub(crate) decay: usize,
    /// Frames of the fade-in done; `DEVICE_FADE`: none owed. It starts at
    /// the first sample that is not silence.
    pub(crate) rise: usize,
    /// The last read came up short (its hole is counted).
    pub(crate) short: bool,
}

impl Default for OutputFade {
    /// A fresh stream: nothing played yet (a dry first read is not a hole),
    /// and its first sound fades in.
    fn default() -> Self {
        Self {
            last: [0.0; 2],
            hold: [0.0; 2],
            decay: DEVICE_FADE,
            rise: 0,
            short: true,
        }
    }
}

impl OutputFade {
    /// One callback: `stereo` (interleaved) holds the `read` frames the ring
    /// had, silence after them. Fades it in place and returns whether this
    /// read opened a hole (the playback underrun statistics count it).
    pub fn apply(&mut self, stereo: &mut [f32], read: usize) -> bool {
        let frames = stereo.len() / 2;
        let short = read < frames;
        let hole = short && (read > 0 || !self.short);
        if short && read > 0 {
            let n = read.min(PARTIAL_FADE);
            for i in 0..n {
                let g = 1.0 - (i + 1) as f32 / n as f32;
                let f = read - n + i;
                stereo[2 * f] *= g;
                stereo[2 * f + 1] *= g;
            }
        }
        if read == 0 && self.decay >= DEVICE_FADE && self.last != [0.0; 2] {
            self.hold = self.last;
            self.decay = 0;
        }
        for (f, pair) in stereo.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            if f < read && self.rise < DEVICE_FADE && (self.rise > 0 || *pair != [0.0; 2]) {
                let g = self.rise as f32 / DEVICE_FADE as f32;
                pair[0] *= g;
                pair[1] *= g;
                self.rise += 1;
            }
            if self.decay < DEVICE_FADE {
                self.decay += 1;
                let g = 1.0 - self.decay as f32 / DEVICE_FADE as f32;
                pair[0] += self.hold[0] * g;
                pair[1] += self.hold[1] * g;
            }
        }
        if frames > 0 {
            self.last = [stereo[2 * frames - 2], stereo[2 * frames - 1]];
        }
        if short {
            self.rise = 0;
        }
        self.short = short;
        hole
    }
}

/// What the mix loop waits for before its next frame (see [`wake`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// No playback stream: tick on the clock for this long, then mix anyway,
    /// so the jitter buffers still drain and a restart is still looked at.
    Tick(Duration),
    /// The ring is at its cushion: wait for the device's next callback, at
    /// most this long, then look again.
    Device(Duration),
    /// There is room under the cushion for another frame: mix it now.
    Mix,
}

/// Whether the device has taken enough for another frame to fit under
/// `cushion` (interleaved samples), given the ring's producer half if a
/// playback stream is open.
pub fn wake(producer: Option<&ringbuf::HeapProd<f32>>, cushion: usize) -> Wake {
    match producer.map(|p| p.occupied_len() < cushion) {
        None => Wake::Tick(WAKE_TIMEOUT),
        Some(true) => Wake::Mix,
        Some(false) => Wake::Device(WAKE_TIMEOUT),
    }
}

/// The device-clocked loop's state that is not the app's: the cushion and
/// the statistics window it is sized from, the output limiter, and the
/// resamplers for an output device that cannot run 48 kHz.
pub struct Playout<C: Clock = WallClock> {
    clock: C,
    out_rate: u32,
    /// One per channel, each carrying its own interpolation state
    resampler: Option<(Resampler, Resampler)>,
    limiter: Limiter,
    /// The device's appetite over the last two windows. Two rather than one
    /// so the reading survives a roll, and rolling rather than an all-time
    /// maximum so the outsized first callback of a stream is forgotten again.
    last_stats_roll: Instant,
    request_max: (u32, u32),
    /// The least cushion, in frames ([`MIN_FILL_FRAMES`]).
    min_fill: usize,
    chan_l: Vec<f32>,
    chan_r: Vec<f32>,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
    resampled: Vec<f32>,
}

impl Playout {
    /// The loop's state on the wall clock, before any stream is open.
    pub fn new() -> Self {
        Self::with_clock(WallClock)
    }
}

impl Default for Playout {
    fn default() -> Self {
        Self::new()
    }
}

impl<C: Clock> Playout<C> {
    /// [`Playout::new`] on the given clock.
    pub fn with_clock(clock: C) -> Self {
        Self {
            out_rate: 48_000,
            resampler: None,
            limiter: Limiter::default(),
            last_stats_roll: clock.now(),
            request_max: (0, 0),
            min_fill: MIN_FILL_FRAMES,
            chan_l: Vec::new(),
            chan_r: Vec::new(),
            out_l: Vec::new(),
            out_r: Vec::new(),
            resampled: Vec::new(),
            clock,
        }
    }

    /// The device stream's rate (48 kHz until a stream says otherwise).
    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// One 20 ms frame in the ring's units (×2: the ring carries interleaved
    /// stereo), at the stream's rate.
    pub fn frame_out(&self) -> usize {
        (self.out_rate as usize * 20) / 1000 * 2
    }

    /// A (re)opened playback stream at `out_rate`: the old device's appetite
    /// says nothing about the new one.
    pub fn stream_opened(&mut self, out_rate: u32) {
        self.out_rate = out_rate;
        self.resampler = (out_rate != 48_000).then(|| {
            (
                Resampler::new(48_000, out_rate),
                Resampler::new(48_000, out_rate),
            )
        });
        self.request_max = (0, 0);
        self.last_stats_roll = self.clock.now();
    }

    /// Whether a [`STATS_WINDOW`] has passed since the last roll.
    pub fn stats_due(&self) -> bool {
        self.clock.now().duration_since(self.last_stats_roll) >= STATS_WINDOW
    }

    /// Read (and reset) the process-wide playback statistics: the largest
    /// callback goes into the window, and the underruns since the last roll
    /// are returned. Only the stream the voice plays on may call this — the
    /// statistics are process-wide, and a read resets them.
    pub fn roll_stats(&mut self) -> u32 {
        self.last_stats_roll = self.clock.now();
        self.request_max = (crate::take_request_max(), self.request_max.0);
        crate::take_underruns()
    }

    /// Enough for the biggest callback this device has taken lately, and a
    /// frame in hand. cpal's ALSA backend swallows 40ms+ at a time, WASAPI
    /// about 10ms, so this is not a number worth guessing.
    ///
    /// Read as it happens (1.15, B1-F3): the callbacks of the statistics
    /// window still open count at once, so the mixer reads this at every
    /// wake. A device that takes 64 ms at a time used to underrun for its
    /// whole first second on the 60 ms floor; now only its first steady
    /// callback can come up short.
    ///
    /// Not the most there is until that first steady callback: the ring's
    /// excess over the real cushion drains while the mixer pops nothing, and
    /// a talker already sending keeps that backlog in the jitter buffer until
    /// their next end of transmission (+60 ms for the whole call on an
    /// always-on microphone, measured in the voice bench).
    pub fn cushion(&self) -> usize {
        let frame_out = self.frame_out();
        let seen = self
            .request_max
            .0
            .max(self.request_max.1)
            .max(crate::peek_request_max());
        (seen as usize + frame_out).clamp(self.min_fill * frame_out, MAX_FILL_FRAMES * frame_out)
    }

    /// The device's biggest callback lately, as time (zero until its first
    /// steady one): the longest a live device goes between two callbacks.
    pub fn biggest_callback(&self) -> Duration {
        let seen = self
            .request_max
            .0
            .max(self.request_max.1)
            .max(crate::peek_request_max());
        // Interleaved stereo samples at the stream's rate
        Duration::from_secs_f64(seen as f64 / (2.0 * self.out_rate.max(1) as f64))
    }

    /// Measurements only (the stress harness, the bench's floor-2 run): a
    /// least cushion other than [`MIN_FILL_FRAMES`]. The app never calls
    /// this.
    #[doc(hidden)]
    pub fn set_min_fill(&mut self, frames: usize) {
        self.min_fill = frames.clamp(1, MAX_FILL_FRAMES);
    }

    /// The end of every mixed frame, quiet ones included: the limiter (its
    /// release carries on between bursts), then — only while a stream is open
    /// — `reference` gets exactly what will play (the echo canceller's
    /// reference) and how much is still queued for the device ahead of it
    /// (48 kHz samples per channel: where the speaker is, for the canceller's
    /// clock measurement), and the frame goes into the ring, resampled per
    /// channel for a device that cannot run 48 kHz. Returns (pushed, offered)
    /// interleaved samples, or `None` with no stream.
    pub fn finish_frame(
        &mut self,
        stereo: &mut [f32],
        producer: Option<&mut ringbuf::HeapProd<f32>>,
        reference: impl FnOnce(&[f32], usize),
    ) -> Option<(usize, usize)> {
        self.limiter.process(stereo, 2);
        let p = producer?;
        reference(
            stereo,
            p.occupied_len() / 2 * 48_000 / self.out_rate.max(1) as usize,
        );
        match self.resampler.as_mut() {
            Some((rl, rr)) => {
                // Resample each channel on its own state, then re-interleave
                self.chan_l.clear();
                self.chan_r.clear();
                for pair in stereo.as_chunks::<2>().0 {
                    self.chan_l.push(pair[0]);
                    self.chan_r.push(pair[1]);
                }
                self.out_l.clear();
                self.out_r.clear();
                rl.process(&self.chan_l, &mut self.out_l);
                rr.process(&self.chan_r, &mut self.out_r);
                self.resampled.clear();
                for (l, r) in self.out_l.iter().zip(self.out_r.iter()) {
                    self.resampled.push(*l);
                    self.resampled.push(*r);
                }
                Some((p.push_slice(&self.resampled), self.resampled.len()))
            }
            None => Some((p.push_slice(stereo), stereo.len())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::TestClock;
    use crate::encoder::Encoder;
    use ringbuf::traits::Split;

    /// Counts what a lane reports.
    #[derive(Default)]
    struct Tally {
        ready: u32,
        fec: u32,
        dred: u32,
        plc: u32,
        stall: u32,
        rebuffers: u32,
        eot_resets: u32,
        surplus: u32,
    }
    impl LaneEvents for Tally {
        fn dred(&mut self) {
            self.dred += 1;
        }
        fn ready(&mut self) {
            self.ready += 1;
        }
        fn lost(&mut self, kind: PopKind, fec: bool) {
            if kind == PopKind::StallPlc {
                self.stall += 1;
            }
            if fec {
                self.fec += 1;
            } else {
                self.plc += 1;
            }
        }
        fn rebuffer(&mut self) {
            self.rebuffers += 1;
        }
        fn eot_reset(&mut self) {
            self.eot_resets += 1;
        }
        fn surplus(&mut self) {
            self.surplus += 1;
        }
    }

    fn packets(n: usize) -> Vec<Vec<u8>> {
        let mut enc = Encoder::new().unwrap();
        (0..n)
            .map(|i| {
                let pcm: Vec<f32> = (0..960)
                    .map(|k| 0.3 * ((i * 960 + k) as f32 * 0.03).sin())
                    .collect();
                enc.encode(&pcm).unwrap()
            })
            .collect()
    }

    fn is_pcm(f: &LaneFrame) -> bool {
        matches!(f, LaneFrame::Pcm(p) if p.len() == 960)
    }

    /// A fade-out tail: a decay over the first `LANE_FADE` samples, then zeros.
    fn is_tail(f: &LaneFrame) -> bool {
        matches!(f, LaneFrame::Pcm(p) if p.len() == 960
            && p[LANE_FADE - 1] == 0.0
            && p[LANE_FADE..].iter().all(|&s| s == 0.0)
            && p[0] != 0.0)
    }

    /// The frame a lane plays, or None for nothing (silent).
    fn pcm(f: LaneFrame) -> Option<Vec<f32>> {
        match f {
            LaneFrame::Pcm(p) => Some(p),
            _ => None,
        }
    }

    /// Distinct packets: frame `i` is a tone whose pitch says which it was.
    fn tones(n: usize) -> Vec<Vec<u8>> {
        let mut enc = Encoder::new().unwrap();
        (0..n)
            .map(|i| {
                let f = 0.01 + 0.004 * i as f32;
                let pcm: Vec<f32> = (0..960).map(|k| 0.3 * (k as f32 * f).sin()).collect();
                enc.encode(&pcm).unwrap()
            })
            .collect()
    }

    /// A lane that stops mid-waveform fades out from its last sample over
    /// 2 ms, through one more frame, and owes the stop to the frame after;
    /// the first frame after the gap fades in from zero.
    #[test]
    fn a_lane_fades_out_and_back_in() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        let p = packets(6);
        lane.push_voice(0, p[0].clone());
        lane.push_voice(1, p[1].clone());
        let first = pcm(lane.next_frame(&mut t)).unwrap();
        assert_eq!(first[0], 0.0, "a lane starts from zero");
        let second = pcm(lane.next_frame(&mut t)).unwrap();
        let last = second[959];
        assert!(last.abs() > 0.01, "the test needs a stop mid-waveform");
        lane.end_of_transmission_at(2);
        let tail = pcm(lane.next_frame(&mut t)).unwrap();
        assert!((tail[0] - last * (1.0 - 1.0 / LANE_FADE as f32)).abs() < 1e-6);
        for w in tail[..LANE_FADE].windows(2) {
            assert!(w[1].abs() <= w[0].abs(), "the decay only falls");
        }
        assert!(tail[LANE_FADE - 1..].iter().all(|&s| s == 0.0));
        assert!(matches!(
            lane.next_frame(&mut t),
            LaneFrame::Silent { drained: true }
        ));
        assert!(matches!(
            lane.next_frame(&mut t),
            LaneFrame::Silent { drained: false }
        ));
        // The next phrase: its first frame ramps in from zero over 2 ms
        lane.push_voice(3, p[3].clone());
        lane.push_voice(4, p[4].clone());
        let unfaded = {
            let mut d = Decoder::new().unwrap();
            for q in &p[..2] {
                d.decode(q).unwrap();
            }
            d.decode(&p[3]).unwrap()
        };
        let start = pcm(lane.next_frame(&mut t)).unwrap();
        assert_eq!(start[0], 0.0);
        for i in 1..LANE_FADE {
            let want = unfaded[i] * i as f32 / LANE_FADE as f32;
            assert!((start[i] - want).abs() < 1e-6, "sample {i}");
        }
        assert_eq!(start[LANE_FADE..], unfaded[LANE_FADE..]);
    }

    /// A sequenced end of transmission is taken once: its repeats change
    /// nothing, and a copy that arrives after the next phrase began is stale
    /// and must not cut that phrase short.
    #[test]
    fn eot_repeats_and_stale_copies_are_ignored() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        let p = packets(8);
        lane.push_voice(10, p[0].clone());
        lane.push_voice(11, p[1].clone());
        assert!(lane.end_of_transmission_at(12));
        assert!(!lane.end_of_transmission_at(12), "a repeat is not news");
        while !matches!(lane.next_frame(&mut t), LaneFrame::Silent { drained: true }) {}
        assert!(!lane.end_of_transmission_at(12), "nor after the drain");
        assert_eq!(t.eot_resets, 1);
        // The next phrase starts; a late copy of the old end lands in it
        lane.push_voice(12, p[2].clone());
        assert!(
            !lane.end_of_transmission_at(12),
            "stale: its phrase is here"
        );
        lane.push_voice(13, p[3].clone());
        for _ in 0..2 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
        }
        lane.push_voice(14, p[4].clone());
        assert!(is_pcm(&lane.next_frame(&mut t)));
        assert_eq!(t.eot_resets, 1, "the new phrase was not reset");
        assert_eq!(t.ready, 5);
    }

    /// An end of transmission that overtook its phrase's last packet: the
    /// packet still plays with its phrase (it does not call the drain off).
    #[test]
    fn a_packet_behind_its_own_eot_plays_with_its_phrase() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        let p = packets(3);
        lane.push_voice(0, p[0].clone());
        lane.push_voice(1, p[1].clone());
        assert!(lane.end_of_transmission_at(3));
        lane.push_voice(2, p[2].clone());
        for _ in 0..3 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
        }
        assert!(is_tail(&lane.next_frame(&mut t)));
        assert!(matches!(
            lane.next_frame(&mut t),
            LaneFrame::Silent { drained: true }
        ));
        assert_eq!((t.ready, t.eot_resets), (3, 1));
    }

    /// FA-1 F2, the three cases that used to strand frames in front of the
    /// next phrase. (1) a tap shorter than the jitter target plays at once
    /// (the end of transmission ends the wait for a full cushion); (2) a
    /// packet that arrives after its phrase drained is dropped, not played
    /// before the next phrase; (3) the next phrase starts with its own first
    /// frame.
    #[test]
    fn nothing_is_stranded_in_front_of_the_next_phrase() {
        let p = tones(8);
        let decoded = |seqs: &[usize]| {
            let mut d = Decoder::new().unwrap();
            seqs.iter()
                .map(|&i| d.decode(&p[i]).unwrap())
                .last()
                .unwrap()
        };
        // (1) one frame at target 2, then the end
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        lane.push_voice(0, p[0].clone());
        assert!(matches!(lane.next_frame(&mut t), LaneFrame::Silent { .. }));
        assert!(lane.end_of_transmission_at(1));
        assert!(is_pcm(&lane.next_frame(&mut t)), "the tap plays now");
        assert_eq!(t.ready, 1);
        assert!(is_tail(&lane.next_frame(&mut t)));
        assert!(matches!(
            lane.next_frame(&mut t),
            LaneFrame::Silent { drained: true }
        ));
        // (2) the old phrase's straggler after the drain, then (3) the next
        lane.push_voice(0, p[0].clone());
        lane.push_voice(2, p[2].clone());
        lane.push_voice(3, p[3].clone());
        let first = pcm(lane.next_frame(&mut t)).unwrap();
        let want = decoded(&[0, 2]);
        assert_eq!(
            first[LANE_FADE..],
            want[LANE_FADE..],
            "starts at the new phrase"
        );
        assert_eq!(t.ready, 2);
    }

    /// FA-3 F6 / B3-F4 on the real lane: phrase ends over a 10 % lossy,
    /// reordering link. One unsequenced end (1.14) against three sequenced
    /// copies 20 ms apart (1.15): the copies end every phrase on its end
    /// instead of on concealment into the pause, and no late copy cuts a
    /// phrase that already started.
    #[test]
    fn three_sequenced_eots_survive_a_lossy_link() {
        let run = |copies: u32, sequenced: bool| {
            let clock = TestClock::new();
            let mut lane = Lane::with_clock(clock.clone()).unwrap();
            let mut t = Tally::default();
            let p = packets(1);
            let mut rng = 0x2545_f491_u64;
            let mut rand = move || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng % 1000
            };
            // (arrival ms, Some(seq) voice / None(next) end)
            let mut wire: Vec<(u64, Result<u32, u32>)> = Vec::new();
            let mut seq = 0u32;
            let mut ms = 0u64;
            let phrases = 40;
            for _ in 0..phrases {
                for _ in 0..30 {
                    if rand() >= 100 {
                        wire.push((ms + 40 + rand() % 30, Ok(seq)));
                    }
                    seq += 1;
                    ms += 20;
                }
                for k in 0..copies {
                    if rand() >= 100 {
                        let next = if sequenced { seq } else { 0 };
                        wire.push((ms + 20 * k as u64 + 40 + rand() % 30, Err(next)));
                    }
                }
                ms += 20 * (10 + rand() % 30);
            }
            wire.sort_by_key(|w| w.0);
            let mut w = wire.into_iter().peekable();
            for now in (0..ms + 500).step_by(20) {
                while let Some(&(at, item)) = w.peek() {
                    if at > now {
                        break;
                    }
                    w.next();
                    match item {
                        Ok(s) => lane.push_voice(s, p[0].clone()),
                        Err(next) => {
                            lane.end_of_transmission_at(next);
                        }
                    }
                }
                let _ = lane.next_frame(&mut t);
                clock.advance(Duration::from_millis(20));
            }
            (t.stall, t.eot_resets, t.rebuffers, t.ready)
        };
        let (stall1, ends1, rebuf1, ready1) = run(1, false);
        let (stall3, ends3, rebuf3, ready3) = run(3, true);
        println!(
            "1 unsequenced: stall {stall1} ends {ends1} rebuffers {rebuf1} played {ready1}; \
             3 sequenced: stall {stall3} ends {ends3} rebuffers {rebuf3} played {ready3}"
        );
        // Every phrase ended on its own end, once: no copy reset a phrase
        // that had started (a reset is the only way an end cuts one)
        assert_eq!(ends3, 40, "phrases ended on their end");
        assert!(ends3 > ends1 && rebuf3 < rebuf1 && stall3 < stall1);
        // The unsequenced run plays a few more frames: a tail packet that
        // overtook nothing but its own deadline calls the end off and is
        // bridged, or strands before the next phrase (FA-1 F2). The
        // sequenced end drops it once its phrase has drained.
        assert!(ready1 - ready3 < 20);
    }

    /// A 1.14 sender's end of transmission (no sequence): any voice packet
    /// after it calls the drain off, as before.
    #[test]
    fn an_unsequenced_eot_is_called_off_by_any_packet() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        let p = packets(3);
        lane.push_voice(0, p[0].clone());
        lane.push_voice(1, p[1].clone());
        assert!(lane.end_of_transmission_at(0), "0 = not said");
        lane.push_voice(2, p[2].clone());
        for _ in 0..3 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
        }
        assert_eq!(t.eot_resets, 0);
    }

    /// A 1.14 talker's end (no sequence) that a reordering link delivers
    /// after the next phrase's first packet: it must not end that phrase's
    /// wait for a full cushion. Ending it would play the first frame alone,
    /// drain and reset the lane, and leave a 40 ms hole before the second.
    #[test]
    fn a_late_unsequenced_eot_keeps_the_next_phrases_cushion() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        let p = packets(14);
        // A phrase whose end is late: it plays, stalls and re-buffers
        lane.push_voice(0, p[0].clone());
        lane.push_voice(1, p[1].clone());
        while !matches!(lane.next_frame(&mut t), LaneFrame::Silent { .. }) {}
        assert_eq!(t.rebuffers, 1);
        // The next phrase's first packet, then the old phrase's end
        lane.push_voice(10, p[10].clone());
        lane.end_of_transmission();
        assert!(
            matches!(lane.next_frame(&mut t), LaneFrame::Silent { .. }),
            "still waiting for a full cushion"
        );
        for seq in 11..14 {
            lane.push_voice(seq, p[seq as usize].clone());
            assert!(is_pcm(&lane.next_frame(&mut t)), "frame {}", seq - 1);
        }
        assert_eq!((t.eot_resets, t.ready), (0, 5), "no drain, no hole");
    }

    /// An end of transmission waits for the buffered tail: every frame sent
    /// before it plays, then the lane goes silent with `drained` and resets.
    #[test]
    fn eot_drains_the_tail_then_resets() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        for (seq, p) in packets(4).into_iter().enumerate() {
            lane.push_voice(seq as u32, p);
        }
        lane.end_of_transmission();
        for _ in 0..4 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
        }
        assert!(is_tail(&lane.next_frame(&mut t)), "the tail fades out");
        assert!(matches!(
            lane.next_frame(&mut t),
            LaneFrame::Silent { drained: true }
        ));
        assert_eq!((t.ready, t.eot_resets, t.stall), (4, 1, 0));
        // Reset: the next phrase buffers again from scratch
        assert!(matches!(
            lane.next_frame(&mut t),
            LaneFrame::Silent { drained: false }
        ));
    }

    /// A packet after the EOT is a new phrase: the drain is called off, and
    /// the stream plays on without a reset.
    #[test]
    fn a_packet_after_eot_calls_the_drain_off() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        let p = packets(3);
        lane.push_voice(0, p[0].clone());
        lane.push_voice(1, p[1].clone());
        lane.end_of_transmission();
        lane.push_voice(2, p[2].clone());
        for _ in 0..3 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
        }
        assert_eq!(t.eot_resets, 0);
    }

    /// Without an EOT, a dry buffer is bridged with three concealed frames,
    /// then the lane re-arms (a rebuffer, not a drain).
    #[test]
    fn a_stall_is_bridged_then_rebuffers() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        for (seq, p) in packets(2).into_iter().enumerate() {
            lane.push_voice(seq as u32, p);
        }
        for _ in 0..2 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
        }
        for _ in 0..3 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
        }
        assert!(
            is_tail(&lane.next_frame(&mut t)),
            "the concealment fades out"
        );
        assert!(matches!(
            lane.next_frame(&mut t),
            LaneFrame::Silent { drained: false }
        ));
        assert_eq!((t.stall, t.plc, t.rebuffers), (3, 3, 1));
    }

    /// A lost frame with the next packet buffered is rebuilt from its FEC;
    /// with FEC switched off (the bench's control) it is PLC.
    #[test]
    fn a_gap_is_concealed_with_fec_when_the_next_packet_is_there() {
        for fec in [true, false] {
            let mut lane = Lane::with_clock(TestClock::new()).unwrap();
            lane.set_fec(fec);
            let mut t = Tally::default();
            let p = packets(3);
            lane.push_voice(0, p[0].clone());
            lane.push_voice(2, p[2].clone());
            for _ in 0..3 {
                assert!(is_pcm(&lane.next_frame(&mut t)));
            }
            assert_eq!((t.ready, t.fec, t.plc), (2, fec as u32, !fec as u32));
        }
    }

    /// Speech-like packets of a talker in the given protection step.
    fn voice(n: usize, step: crate::encoder::Protection) -> Vec<Vec<u8>> {
        let mut enc = Encoder::new().unwrap();
        enc.set_protection(step).unwrap();
        let mut t = 0usize;
        (0..n)
            .map(|_| {
                let pcm: Vec<f32> = (0..960)
                    .map(|_| {
                        t += 1;
                        let x = t as f32 / 48_000.0 * 140.0 * std::f32::consts::TAU;
                        0.2 * (x.sin() + 0.5 * (2.0 * x).sin() + 0.25 * (3.0 * x).sin())
                    })
                    .collect();
                enc.encode(&pcm).unwrap()
            })
            .collect()
    }

    /// A run of lost frames from a talker who sends DRED: the frames older
    /// than the one the next packet's in-band FEC covers are rebuilt from
    /// the first packet after the run, the run is parsed once, and the
    /// talker gets the deeper loss depth. A talker without DRED keeps the
    /// default depth, and its run is concealed as before.
    #[test]
    fn a_run_of_losses_is_rebuilt_from_dred() {
        use crate::encoder::Protection;
        let protected = voice(80, Protection::Dred);
        for step in [Protection::Dred, Protection::Fec] {
            let mut lane = Lane::with_clock(TestClock::new()).unwrap();
            let mut t = Tally::default();
            let p = voice(80, step);
            // DRED's reach varies from packet to packet (decoder.rs tests):
            // the run ends where the packet after it reaches back over it
            let mut probe = crate::decoder::Decoder::new().unwrap();
            let after = (43..70)
                .find(|&i| probe.dred_parse(&protected[i], 2880).unwrap() >= 2880)
                .unwrap();
            // One packet a frame; the three before `after` never arrive
            for (i, pkt) in p.iter().enumerate() {
                if !(after - 3..after).contains(&i) {
                    lane.push_voice(i as u32, pkt.clone());
                }
                let f = lane.next_frame(&mut t);
                assert!(i == 0 || is_pcm(&f), "frame {i}");
            }
            let dred = step == Protection::Dred;
            // Two frames bridge the stall; then 40 and 41 from 43's DRED (or
            // concealed), 42 from 43's in-band FEC
            assert_eq!(t.stall, 2);
            assert_eq!(
                (t.fec, t.dred, t.plc),
                (1 + 2 * dred as u32, 2 * dred as u32, 2 + 2 * !dred as u32)
            );
            let depth = if dred { DRED_LOSS_DEPTH } else { LOSS_DEPTH };
            assert_eq!(lane.jitter().loss_depth(), depth);
        }
    }

    /// A standing surplus of more than two frames over the target for a
    /// second sheds one frame, and only one.
    #[test]
    fn a_standing_surplus_sheds_one_frame_a_second() {
        let mut lane = Lane::with_clock(TestClock::new()).unwrap();
        let mut t = Tally::default();
        let p = packets(1);
        // Target 2, so 6 buffered is 4 over: deep from the first pop
        for seq in 0..6u32 {
            lane.push_voice(seq, p[0].clone());
        }
        for seq in 6..55u32 {
            assert!(is_pcm(&lane.next_frame(&mut t)));
            lane.push_voice(seq, p[0].clone());
        }
        assert_eq!(t.surplus, 0, "not before 50 deep pops");
        // The 50th deep pop: two frames taken for one played
        assert!(is_pcm(&lane.next_frame(&mut t)));
        assert_eq!(t.surplus, 1);
        assert_eq!(lane.jitter().len(), 4);
        assert_eq!(lane.jitter().counts().sheds_due, 1);
    }

    /// A lane with no packet for a minute is due for pruning.
    #[test]
    fn a_lane_goes_idle_after_a_minute() {
        let clock = TestClock::new();
        let mut lane = Lane::with_clock(clock.clone()).unwrap();
        lane.push_voice(0, packets(1).remove(0));
        clock.advance(SOURCE_IDLE_PRUNE - Duration::from_millis(1));
        assert!(lane.is_active());
        clock.advance(Duration::from_millis(1));
        assert!(!lane.is_active());
    }

    /// The cushion: three frames until the device has spoken, then its
    /// biggest callback plus a frame, never above eight frames; a stream
    /// switch forgets the old device.
    #[test]
    fn the_cushion_follows_the_device() {
        let _guard = crate::PLAYBACK_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        crate::reset_playback_stats();
        let clock = TestClock::new();
        let mut p = Playout::with_clock(clock.clone());
        assert_eq!(p.cushion(), MIN_FILL_FRAMES * 1920);
        // 1536 frames a callback: under three frames, the floor holds
        p.request_max = (1536 * 2, 0);
        assert_eq!(p.cushion(), MIN_FILL_FRAMES * 1920);
        // 3072 frames: that and a frame (the larger of the two windows)
        p.request_max = (1536 * 2, 3072 * 2);
        assert_eq!(p.cushion(), 3072 * 2 + 1920);
        p.request_max = (0, 48_000);
        assert_eq!(p.cushion(), MAX_FILL_FRAMES * 1920);
        p.stream_opened(44_100);
        assert_eq!(p.frame_out(), 1764);
        assert_eq!(p.cushion(), MIN_FILL_FRAMES * 1764);
        crate::note_request(3072 * 2);
        assert_eq!(
            p.cushion(),
            3072 * 2 + 1764,
            "a new device's first steady callback"
        );
        assert!(!p.stats_due());
        clock.advance(STATS_WINDOW);
        assert!(p.stats_due());
        crate::reset_playback_stats();
    }

    /// B1-F3: the device's appetite counts from the callback that showed it,
    /// not from the next statistics roll, and the roll then carries it.
    #[test]
    fn the_cushion_learns_the_callback_size_at_once() {
        let _guard = crate::PLAYBACK_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        crate::reset_playback_stats();
        let clock = TestClock::new();
        let mut p = Playout::with_clock(clock.clone());
        p.stream_opened(48_000);
        // A 64 ms device: the first steady callback sizes the cushion now
        crate::note_request(3072 * 2);
        assert_eq!(p.cushion(), 3072 * 2 + 1920);
        // The roll keeps it for the next window, though nothing new came
        clock.advance(STATS_WINDOW);
        assert_eq!(p.roll_stats(), 0);
        assert_eq!(p.cushion(), 3072 * 2 + 1920);
        // A smaller device later: forgotten after two quiet windows
        crate::note_request(480 * 2);
        clock.advance(STATS_WINDOW);
        let _ = p.roll_stats();
        assert_eq!(
            p.cushion(),
            3072 * 2 + 1920,
            "the previous window still counts"
        );
        clock.advance(STATS_WINDOW);
        crate::note_request(480 * 2);
        let _ = p.roll_stats();
        assert_eq!(p.cushion(), MIN_FILL_FRAMES * 1920);
        // The floor is a measurement knob, nothing else
        p.set_min_fill(2);
        assert_eq!(p.cushion(), 2 * 1920);
        crate::reset_playback_stats();
    }

    /// A ring that runs dry while sound plays decays from the last pair over
    /// 2 ms (counted once, however many reads the hole lasts), and the sound
    /// that comes back fades in from zero.
    #[test]
    fn the_device_output_decays_into_a_hole_and_fades_back_in() {
        let mut f = OutputFade::default();
        let mut warm = vec![0.5f32; 2 * 200];
        assert!(!f.apply(&mut warm, 200));
        assert_eq!(
            warm[2 * DEVICE_FADE..],
            vec![0.5; 2 * (200 - DEVICE_FADE)][..]
        );
        let mut empty = vec![0.0f32; 2 * 64];
        assert!(
            f.apply(&mut empty, 0),
            "an empty read after sound is a hole"
        );
        assert!((empty[0] - 0.5 * (1.0 - 1.0 / DEVICE_FADE as f32)).abs() < 1e-6);
        let mut empty2 = vec![0.0f32; 2 * 64];
        assert!(!f.apply(&mut empty2, 0), "the same hole, not another");
        assert!(
            empty2[2 * (DEVICE_FADE - 64 - 1)] == 0.0,
            "the decay ends at zero"
        );
        assert!(empty2.iter().all(|&s| s.abs() <= empty[2 * 63]));
        let mut back = vec![0.5f32; 2 * 200];
        assert!(!f.apply(&mut back, 200));
        assert_eq!(back[0], 0.0);
        for i in 1..DEVICE_FADE {
            assert!((back[2 * i] - 0.5 * i as f32 / DEVICE_FADE as f32).abs() < 1e-6);
        }
        assert_eq!(back[2 * DEVICE_FADE], 0.5);
    }

    /// A fresh stream plays its silent prime, then fades its first sound in;
    /// a dry ring on a fresh stream is no hole.
    #[test]
    fn a_fresh_stream_fades_in_after_its_prime() {
        let mut f = OutputFade::default();
        let mut dry = vec![0.0f32; 2 * 32];
        assert!(!f.apply(&mut dry, 0));
        let mut buf = vec![0.0f32; 2 * 300];
        for s in &mut buf[2 * 100..] {
            *s = -0.25;
        }
        assert!(!f.apply(&mut buf, 300));
        assert!(buf[..2 * 101].iter().all(|&s| s == 0.0));
        assert!((buf[2 * 150] - -0.25 * 50.0 / DEVICE_FADE as f32).abs() < 1e-6);
        assert_eq!(buf[2 * 299], -0.25);
    }

    /// The loop mixes while there is room under the cushion, waits for the
    /// device at the cushion, and ticks on the clock with no stream.
    #[test]
    fn wake_follows_the_ring() {
        let (mut prod, _cons) = ringbuf::HeapRb::<f32>::new(64).split();
        assert_eq!(wake(None, 8), Wake::Tick(WAKE_TIMEOUT));
        assert_eq!(wake(Some(&prod), 8), Wake::Mix);
        prod.push_slice(&[0.0; 8]);
        assert_eq!(wake(Some(&prod), 8), Wake::Device(WAKE_TIMEOUT));
    }

    /// The reference sees the frame only while a stream is open, after the
    /// limiter; a 44.1 kHz device gets resampled frames.
    #[test]
    fn finish_frame_feeds_the_reference_and_the_ring() {
        let mut p = Playout::with_clock(TestClock::new());
        let mut stereo = vec![0.25f32; 1920];
        let mut seen = 0;
        assert_eq!(p.finish_frame(&mut stereo, None, |_, _| seen += 1), None);
        assert_eq!(seen, 0);
        let (mut prod, _cons) = ringbuf::HeapRb::<f32>::new(1 << 14).split();
        assert_eq!(
            p.finish_frame(&mut stereo, Some(&mut prod), |r, q| {
                assert_eq!(q, 0); // nothing queued ahead yet
                seen += r.len()
            }),
            Some((1920, 1920))
        );
        assert_eq!(seen, 1920);
        // the frame just pushed is queued ahead of the next one
        p.finish_frame(&mut stereo, Some(&mut prod), |_, q| assert_eq!(q, 960));
        p.stream_opened(44_100);
        let (pushed, offered) = p
            .finish_frame(&mut stereo, Some(&mut prod), |_, _| {})
            .unwrap();
        assert_eq!(pushed, offered);
        assert!(offered % 2 == 0 && offered < 1920);
    }
}
