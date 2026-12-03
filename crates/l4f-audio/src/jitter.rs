use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::clock::{Clock, WallClock};

/// Frame ready to be decoded from the jitter buffer.
pub enum JitterFrame {
    /// Opus data available for this sequence number.
    Ready(Vec<u8>),
    /// Packet was lost — caller should use FEC from the next packet
    /// (see [`JitterBuffer::peek_next`]) or `decoder.decode_lost()` for PLC.
    Lost,
}

/// Largest sequence gap bridged with PLC frames; beyond this we resync
/// to the buffered data instead (guards against a sender counter jump
/// producing billions of PLC frames).
const MAX_PLC_RUN: u32 = 50;
/// Consecutive late-discarded packets before assuming the sender restarted
/// its sequence counter (e.g. lost EndOfTransmission) and resyncing.
const MAX_LATE_DISCARDS: u32 = 25;
/// Frames of concealment played while waiting for a packet that has not
/// arrived yet. A network hiccup shorter than this is stretched over rather
/// than cut: the stream keeps playing, the late packet is still played when
/// it lands, and the cushion is permanently deeper by the size of the hiccup.
/// Beyond it the pause is treated as the speaker having stopped.
const MAX_STALL_PLC: u8 = 3;
const MIN_TARGET_DELAY: usize = 2;
const MAX_TARGET_DELAY: usize = 8;
const MAX_BUFFER_CAP: usize = 32;
/// Trouble-free time before the adaptive delay decays one step.
const DECAY_QUIET: Duration = Duration::from_secs(10);
/// Minimum time between adaptive-delay growth steps.
const GROW_COOLDOWN: Duration = Duration::from_secs(1);
/// Frames above the target a stream may hold standing before one is shed.
/// Bursty senders and device-clocked pulls swing the depth by a frame or
/// two on their own; only a surplus beyond that is latency nobody asked for.
const SHED_MARGIN: usize = 2;
/// Consecutive pops (50 = 1 s) the surplus must stand before a frame is shed,
/// and so the most that is ever shed: one frame a second.
const SHED_AFTER: u8 = 50;
/// The target a lane is held at while it is losing packets (see
/// [`JitterBuffer::set_loss_depth`]): one frame of look-ahead over the
/// floor, so the packet behind a lost one is there in time to carry its FEC.
pub const LOSS_DEPTH: usize = 3;

/// Which way the last [`JitterBuffer::pop`] went. Statistics only: the buffer
/// never reads it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopKind {
    /// Still filling (or nothing to play): `None`.
    Buffering,
    /// The expected packet was there.
    Ready,
    /// The expected packet is missing and a later one is buffered: real loss.
    LostGap,
    /// The gap was too large to conceal: skipped to the buffered data with
    /// one concealed frame.
    LostResync,
    /// Nothing buffered and the packet not here yet: a concealed stall frame.
    StallPlc,
    /// The stall ran past the bridge: buffering re-armed, `None`.
    Rebuffer,
}

/// What a jitter buffer has done since it was made (statistics only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JitterCounts {
    /// Packets that arrived after their frame had been played or concealed.
    pub late_discards: u64,
    /// Runs of late packets long enough to assume a sender restart.
    pub late_resyncs: u64,
    /// The oldest packets dropped because the buffer was over its cap.
    pub overflow_evictions: u64,
    /// Steps the target delay grew.
    pub grows: u64,
    /// Steps the target delay decayed.
    pub decays: u64,
    /// Standing surpluses reported by [`JitterBuffer::take_surplus`].
    pub sheds_due: u64,
}

/// Per-user jitter buffer that reorders packets and detects losses.
///
/// Buffers incoming Opus packets (keyed by sequence number) and delivers
/// them in order. Introduces a small adaptive delay (`target_delay` frames)
/// to absorb network jitter: it grows when packets arrive too late to play
/// and decays after a quiet period. Missing packets are reported as
/// [`JitterFrame::Lost`] so the caller can invoke FEC or packet loss
/// concealment.
///
/// Its timing rules read `C` ([`WallClock`] in the app, a virtual clock in the
/// voice bench).
pub struct JitterBuffer<C: Clock = WallClock> {
    clock: C,
    /// Buffered packets: sequence number → opus data.
    buffer: BTreeMap<u32, Vec<u8>>,
    /// Next sequence number we expect to emit.
    next_seq: Option<u32>,
    /// How many frames to accumulate before starting playback.
    target_delay: usize,
    /// True while accumulating the initial burst of packets.
    buffering: bool,
    /// Maximum number of frames to buffer before force-draining.
    max_buffer: usize,
    /// Consecutive packets discarded as late (sender-restart detection).
    late_discards: u32,
    /// Last time the adaptive delay changed or lateness was observed.
    last_change: Option<Instant>,
    /// Consecutive concealment frames played while the buffer sat empty.
    plc_run: u8,
    /// Fewest frames still waiting whenever a packet arrived during playback
    /// this phrase: whether the cushion ever had to be spent down to nothing.
    min_depth: Option<usize>,
    /// Consecutive pops that left more than `SHED_MARGIN` frames above target.
    deep_pops: u8,
    /// The target losses grow it to and hold it at (`LOSS_DEPTH` unless a
    /// depth rule set another).
    loss_depth: usize,
    /// Statistics: never read by the buffer itself.
    last_pop: PopKind,
    counts: JitterCounts,
}

impl JitterBuffer {
    /// Create a new jitter buffer on the wall clock.
    ///
    /// `target_delay` is the number of 20ms frames to buffer before playback
    /// begins (e.g. 3 = 60ms). A higher value absorbs more jitter but adds
    /// latency; it adapts upward under observed lateness (up to 160ms).
    pub fn new(target_delay: usize) -> Self {
        Self::with_clock(target_delay, WallClock)
    }
}

impl<C: Clock> JitterBuffer<C> {
    /// [`JitterBuffer::new`] on the given clock.
    pub fn with_clock(target_delay: usize, clock: C) -> Self {
        // `max_buffer` comes from it, and 0 there evicts every packet on arrival
        let target_delay = target_delay.clamp(1, MAX_TARGET_DELAY);
        Self {
            clock,
            buffer: BTreeMap::new(),
            next_seq: None,
            target_delay,
            buffering: true,
            max_buffer: (target_delay * 4).min(MAX_BUFFER_CAP),
            late_discards: 0,
            last_change: None,
            plc_run: 0,
            min_depth: None,
            deep_pops: 0,
            loss_depth: LOSS_DEPTH,
            last_pop: PopKind::Buffering,
            counts: JitterCounts::default(),
        }
    }

    /// Time since `t` on this buffer's clock (`Instant::elapsed` on the wall clock).
    fn since(&self, t: Instant) -> Duration {
        self.clock.now().duration_since(t)
    }

    /// A packet arrived too late to play: grow the delay (rate-limited).
    fn note_trouble(&mut self) {
        match self.last_change {
            Some(t) if self.since(t) < GROW_COOLDOWN => {}
            _ => {
                let before = self.target_delay;
                self.target_delay = (self.target_delay + 1).min(MAX_TARGET_DELAY);
                if self.target_delay != before {
                    self.counts.grows += 1;
                }
            }
        }
        self.last_change = Some(self.clock.now());
        self.max_buffer = (self.target_delay * 4).min(MAX_BUFFER_CAP);
    }

    /// A packet was lost and the one behind it came too late to carry its FEC
    /// in time: the frame was concealed twice, once while waiting and once
    /// from the FEC. One frame of look-ahead closes that, so the target grows
    /// to `loss_depth` and is held there while losses go on (the quiet decay
    /// takes it back after them). Never above it: lateness grows the target
    /// further, losses do not.
    fn note_loss_stall(&mut self) {
        if self.target_delay < self.loss_depth {
            self.note_trouble();
        } else if self.target_delay == self.loss_depth {
            self.last_change = Some(self.clock.now());
        }
    }

    /// On (re-)entering buffering: shrink the delay after a quiet period, but
    /// only if the phrase just played never needed all of it. Bursty senders
    /// and device-clocked receivers run a 2-frame cushion dry early in most
    /// phrases; decaying anyway would drop the 3rd frame every other phrase
    /// only for lateness to grow it straight back.
    fn maybe_decay(&mut self) {
        let spare = self.min_depth.take().is_some_and(|d| d >= 1);
        if spare
            && self.target_delay > MIN_TARGET_DELAY
            && self
                .last_change
                .is_none_or(|t| self.since(t) >= DECAY_QUIET)
        {
            self.target_delay -= 1;
            self.counts.decays += 1;
            self.last_change = Some(self.clock.now());
            self.max_buffer = (self.target_delay * 4).min(MAX_BUFFER_CAP);
        }
    }

    /// Enqueue an incoming Opus packet.
    pub fn push(&mut self, sequence: u32, opus_data: Vec<u8>) {
        if let Some(next) = self.next_seq {
            // Discard packets we've already played past (wraparound-safe)
            let distance = next.wrapping_sub(sequence);
            if distance > 0 && distance < 1000 {
                self.late_discards += 1;
                self.counts.late_discards += 1;
                if self.late_discards >= MAX_LATE_DISCARDS {
                    // Sustained lateness = sender restarted its counter
                    // (e.g. its EndOfTransmission was lost). Resync.
                    self.late_discards = 0;
                    self.next_seq = None;
                    self.buffering = true;
                    self.counts.late_resyncs += 1;
                } else {
                    if distance <= MAX_PLC_RUN {
                        // Genuinely late recent packet: buffer was too shallow.
                        self.note_trouble();
                    }
                    return;
                }
            } else {
                self.late_discards = 0;
            }
        }

        // Measured at arrival, not after pops: every phrase's tail drains to
        // zero, so only what was left when the next packet landed shows
        // whether the cushion had a frame to spare.
        if !self.buffering {
            let depth = self.buffer.len();
            self.min_depth = Some(self.min_depth.map_or(depth, |d| d.min(depth)));
        }
        self.buffer.insert(sequence, opus_data);

        // Prevent unbounded growth; fast-forward past dropped frames so the
        // backlog is skipped instead of played as a run of PLC frames. While
        // re-buffering after a stall (`next_seq` still names the frame that
        // stalled), a burst is the backlog arriving all at once (a held link,
        // a flushed queue): keep its newest target + 1 frames and play from
        // there, not 4 x target behind live speech. A fresh start (a new
        // lane, a phrase after an end of transmission) keeps its first
        // frames: those are the start of somebody's sentence.
        let cap = if self.buffering && self.next_seq.is_some() {
            (self.target_delay + 1).min(self.max_buffer)
        } else {
            self.max_buffer
        };
        while self.buffer.len() > cap {
            self.buffer.pop_first();
            // Buffering starts from the oldest frame kept anyway; moving
            // next_seq here would read a reordered packet of the same burst
            // as lateness and grow the target for nothing.
            if !self.buffering {
                self.next_seq = self.buffer.keys().next().copied();
            }
            self.counts.overflow_evictions += 1;
        }
    }

    /// Try to pop the next frame for decoding.
    ///
    /// Returns `Some(JitterFrame::Ready(data))` if the next expected packet is available,
    /// `Some(JitterFrame::Lost)` if the packet is missing but we have later packets
    /// (caller should use FEC/PLC), or `None` if still buffering / no data available.
    /// [`JitterBuffer::last_pop`] says which way it went.
    pub fn pop(&mut self) -> Option<JitterFrame> {
        self.last_pop = PopKind::Buffering;
        if self.buffering {
            if self.buffer.len() >= self.target_delay {
                self.buffering = false;
                // Start from the smallest sequence in the buffer
                if let Some(&first_seq) = self.buffer.keys().next() {
                    self.next_seq = Some(first_seq);
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }

        let next = self.next_seq?;

        if let Some(data) = self.buffer.remove(&next) {
            if self.plc_run > 0 {
                // It arrived, just late: the cushion was too shallow for this
                // link, so the next burst starts one frame deeper.
                self.note_trouble();
                self.plc_run = 0;
            }
            self.next_seq = Some(next.wrapping_add(1));
            self.deep_pops = if self.buffer.len() > self.target_delay + SHED_MARGIN {
                self.deep_pops.saturating_add(1)
            } else {
                0
            };
            self.last_pop = PopKind::Ready;
            Some(JitterFrame::Ready(data))
        } else if !self.buffer.is_empty() {
            if self.plc_run > 0 {
                self.note_loss_stall();
            }
            self.plc_run = 0;
            let smallest = *self.buffer.keys().next().expect("buffer not empty");
            let gap = smallest.wrapping_sub(next);
            if gap > MAX_PLC_RUN {
                // Discontinuity too large to conceal (e.g. sender counter
                // jump): skip straight to the buffered data, marking it
                // with a single PLC frame.
                self.next_seq = Some(smallest);
                self.last_pop = PopKind::LostResync;
                return Some(JitterFrame::Lost);
            }
            // We have later packets but not the one we need — it's lost
            self.next_seq = Some(next.wrapping_add(1));
            self.last_pop = PopKind::LostGap;
            Some(JitterFrame::Lost)
        } else if self.plc_run < MAX_STALL_PLC {
            // The packet is not here *yet*. Conceal this frame and keep
            // next_seq where it is, so a hiccup shorter than MAX_STALL_PLC is
            // stretched over instead of played as a hole with hard edges —
            // and the late packet is still played when it lands.
            self.plc_run += 1;
            self.last_pop = PopKind::StallPlc;
            Some(JitterFrame::Lost)
        } else {
            // Long enough that the speaker has stopped, not stalled. Re-arm
            // buffering so playback resumes with a full jitter cushion instead
            // of repeated micro-drops; next_seq is kept so stale stragglers
            // are still discarded. This is the end of a phrase just like an
            // end-of-transmission, and streams that never send one (screen
            // audio, always-on voice, browser VAD) only ever end here, so
            // the delay decays here too or it stays at its peak for good.
            self.plc_run = 0;
            self.buffering = true;
            self.maybe_decay();
            self.last_pop = PopKind::Rebuffer;
            None
        }
    }

    /// Opus data for the packet after a [`JitterFrame::Lost`], if buffered.
    /// That packet carries in-band FEC for the lost frame.
    pub fn peek_next(&self) -> Option<&[u8]> {
        self.buffer.get(&self.next_seq?).map(|v| v.as_slice())
    }

    /// Right after a [`JitterFrame::Lost`] with a later packet buffered
    /// ([`PopKind::LostGap`]): the first buffered packet's sequence, how many
    /// frames after the lost one it is (1: the next packet, whose in-band FEC
    /// [`JitterBuffer::peek_next`] gives), and its data. Deep redundancy
    /// (DRED) in that packet can reach further back than one frame.
    pub fn first_after_lost(&self) -> Option<(u32, u32, &[u8])> {
        let lost = self.next_seq?.wrapping_sub(1);
        let (&seq, data) = self.buffer.iter().next()?;
        Some((seq, seq.wrapping_sub(lost), data.as_slice()))
    }

    /// The talker said its phrase ended: frames waiting for a full cushion
    /// play now, with their phrase. Nothing will follow them, so waiting
    /// would only strand them in front of the next phrase.
    pub fn end_buffering(&mut self) {
        if self.buffering {
            if let Some(&first) = self.buffer.keys().next() {
                self.buffering = false;
                self.next_seq = Some(first);
            }
        }
    }

    /// The depth rule for loss: the target a loss-stall grows the buffer to
    /// and holds it at (frames, kept within the target's own bounds). The one
    /// place a loss-driven depth lives: [`LOSS_DEPTH`] by default; a talker
    /// whose packets carry deep redundancy (DRED, T3.3) sets it one deeper so
    /// the redundancy arrives in time.
    pub fn set_loss_depth(&mut self, frames: usize) {
        self.loss_depth = frames.clamp(MIN_TARGET_DELAY, MAX_TARGET_DELAY);
    }

    /// See [`JitterBuffer::set_loss_depth`].
    pub fn loss_depth(&self) -> usize {
        self.loss_depth
    }

    /// Whether the buffer is waiting for a cushion (a phrase start, or a
    /// stall past the bridge) rather than playing.
    pub fn is_buffering(&self) -> bool {
        self.buffering
    }

    /// Reset the buffer state (e.g. on EndOfTransmission).
    /// The learned adaptive delay is kept across talk bursts.
    pub fn reset(&mut self) {
        self.buffer.clear();
        self.next_seq = None;
        self.buffering = true;
        self.late_discards = 0;
        self.plc_run = 0;
        self.deep_pops = 0;
        self.maybe_decay();
    }

    /// Whether a standing surplus asks the caller to play one frame fewer;
    /// true at most once per `SHED_AFTER` pops. A continuous stream never
    /// reaches `reset`, so latency added by a burst or a bridged stall would
    /// otherwise stay for good. The caller pops the extra frame itself: it
    /// has the decoded audio to pick the quieter of the two to drop.
    pub fn take_surplus(&mut self) -> bool {
        let due = self.deep_pops >= SHED_AFTER;
        if due {
            self.deep_pops = 0;
            self.counts.sheds_due += 1;
        }
        due
    }

    /// Number of packets currently buffered.
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// Whether the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// The adaptive target delay, in frames.
    pub fn target(&self) -> usize {
        self.target_delay
    }

    /// Which way the last [`JitterBuffer::pop`] went.
    pub fn last_pop(&self) -> PopKind {
        self.last_pop
    }

    /// What this buffer has done so far.
    pub fn counts(&self) -> &JitterCounts {
        &self.counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pretend the quiet/cooldown windows have fully elapsed.
    fn force_quiet(jb: &mut JitterBuffer) {
        jb.last_change = None;
    }

    #[test]
    fn in_order_delivery() {
        let mut jb = JitterBuffer::new(2);

        jb.push(0, vec![10]);
        assert!(jb.pop().is_none()); // len=1 < target=2

        jb.push(1, vec![11]);
        // len=2 >= target=2, buffering ends, next_seq starts at 0
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![10]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![11]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
        // Empty: the stall is concealed before playback gives up
        for _ in 0..MAX_STALL_PLC {
            assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        }
        assert!(jb.pop().is_none());
    }

    #[test]
    fn detects_packet_loss() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(2, vec![12]); // seq 1 is missing

        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![10]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
        // seq 1 is missing, but seq 2 exists → Lost
        match jb.pop().unwrap() {
            JitterFrame::Lost => {} // correct
            JitterFrame::Ready(_) => panic!("expected Lost"),
        }
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![12]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
    }

    #[test]
    fn discards_late_packets() {
        let mut jb = JitterBuffer::new(1);
        jb.push(5, vec![50]);

        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![50]),
            JitterFrame::Lost => panic!("expected Ready"),
        }

        // Push a packet older than next_seq (6) — should be discarded
        jb.push(3, vec![30]);
        // The buffer is empty, so the next pops conceal the stall and only
        // then fall through to rebuffering
        for _ in 0..MAX_STALL_PLC {
            assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        }
        assert!(jb.pop().is_none());
    }

    #[test]
    fn reset_clears_state() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(1, vec![11]);
        jb.reset();

        assert!(jb.is_empty());
        assert!(jb.pop().is_none());

        // Should work again after reset
        jb.push(100, vec![100]);
        jb.push(101, vec![101]);
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![100]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
    }

    #[test]
    fn out_of_order_reordering() {
        let mut jb = JitterBuffer::new(3);
        // Packets arrive out of order
        jb.push(2, vec![12]);
        jb.push(0, vec![10]);
        jb.push(1, vec![11]);

        // Should deliver in order: 0, 1, 2
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![10]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![11]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![12]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
    }

    #[test]
    fn underrun_rebuffers_then_resumes() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(1, vec![11]);
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        // The stall is concealed first, then the buffer re-arms
        for _ in 0..MAX_STALL_PLC {
            assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        }
        assert!(jb.pop().is_none()); // underrun → re-enters buffering

        // One packet is not enough to leave buffering again
        jb.push(2, vec![12]);
        assert!(jb.pop().is_none());

        // Second packet completes the cushion; playback resumes in order
        jb.push(3, vec![13]);
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![12]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
    }

    #[test]
    fn overflow_fast_forwards_without_plc_run() {
        let mut jb = JitterBuffer::new(2); // max_buffer = 8
        for seq in 0..10u32 {
            jb.push(seq, vec![seq as u8]);
        }
        // Oldest two were dropped; playback starts at the fast-forwarded seq
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![2]),
            JitterFrame::Lost => panic!("expected Ready after fast-forward"),
        }
        // Rest drains with no Lost frames
        for seq in 3..10u32 {
            match jb.pop().unwrap() {
                JitterFrame::Ready(d) => assert_eq!(d, vec![seq as u8]),
                JitterFrame::Lost => panic!("unexpected Lost at seq {seq}"),
            }
        }
    }

    #[test]
    fn giant_gap_resyncs_quickly() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(1, vec![11]);
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));

        // Sender jumps far ahead (or wrapped backwards): resync in ≤2 pops
        jb.push(5000, vec![50]);
        jb.push(5001, vec![51]);
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost))); // marks the gap
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![50]),
            JitterFrame::Lost => panic!("expected Ready after resync"),
        }
    }

    #[test]
    fn sustained_late_discards_resync() {
        let mut jb = JitterBuffer::new(2);
        jb.push(100, vec![1]);
        jb.push(101, vec![2]);
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));

        // Sender restarted at 0 (lost EOT): everything looks "late" at first,
        // but sustained discards trigger a resync.
        for seq in 0..MAX_LATE_DISCARDS {
            jb.push(seq, vec![seq as u8]);
        }
        jb.push(MAX_LATE_DISCARDS, vec![MAX_LATE_DISCARDS as u8]);
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![(MAX_LATE_DISCARDS - 1) as u8]),
            JitterFrame::Lost => panic!("expected Ready after resync"),
        }
    }

    #[test]
    fn peek_next_after_lost_returns_fec_source() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(2, vec![12]); // seq 1 missing
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        // The packet after the loss carries FEC for it
        assert_eq!(jb.peek_next(), Some(&[12u8][..]));
        assert_eq!(jb.first_after_lost(), Some((2, 1, &[12u8][..])));
    }

    #[test]
    fn first_after_lost_names_how_far_back_a_run_reaches() {
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(4, vec![14]); // 1, 2 and 3 missing
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        assert_eq!(jb.peek_next(), None);
        assert_eq!(jb.first_after_lost(), Some((4, 3, &[14u8][..])));
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        assert_eq!(jb.first_after_lost(), Some((4, 2, &[14u8][..])));
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        assert_eq!(jb.peek_next(), Some(&[14u8][..]));
        assert_eq!(jb.first_after_lost(), Some((4, 1, &[14u8][..])));
    }

    #[test]
    fn a_short_stall_is_bridged_and_the_late_packet_still_plays() {
        // The hole this closes: one delayed packet used to end the burst, so
        // playback stopped dead and restarted 40ms later with a hard edge.
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(1, vec![11]);
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        let delay_before = jb.target_delay;

        // Two ticks with nothing there: concealed, and still expecting seq 2
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        assert_eq!(jb.next_seq, Some(2), "the late packet was given up on");

        // It lands late and is played, not skipped
        force_quiet(&mut jb);
        jb.push(2, vec![12]);
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![12]),
            JitterFrame::Lost => panic!("the late packet was dropped"),
        }
        assert_eq!(
            jb.target_delay,
            delay_before + 1,
            "a bridged stall must deepen the cushion"
        );
    }

    #[test]
    fn a_stall_that_runs_out_rebuffers_without_growing() {
        // A speaker who simply stopped is not a network problem: conceal the
        // tail, then go quiet, and leave the cushion where it was.
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![10]);
        jb.push(1, vec![11]);
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        let delay_before = jb.target_delay;

        for _ in 0..MAX_STALL_PLC {
            assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        }
        assert!(jb.pop().is_none(), "the concealment never ends");
        assert!(jb.pop().is_none(), "and stays ended");
        assert_eq!(jb.target_delay, delay_before, "a pause is not lateness");

        // Speaking again resumes normally
        force_quiet(&mut jb);
        jb.push(2, vec![12]);
        jb.push(3, vec![13]);
        match jb.pop().unwrap() {
            JitterFrame::Ready(d) => assert_eq!(d, vec![12]),
            JitterFrame::Lost => panic!("expected Ready"),
        }
    }

    #[test]
    fn adaptive_delay_grows_capped_and_decays() {
        let mut jb = JitterBuffer::new(2);
        for _ in 0..2 * MAX_TARGET_DELAY {
            force_quiet(&mut jb);
            jb.note_trouble();
        }
        assert_eq!(jb.target_delay, MAX_TARGET_DELAY);
        assert_eq!(jb.max_buffer, MAX_BUFFER_CAP);

        // Decays one step per buffering entry once quiet, down to the floor
        for expected in (MIN_TARGET_DELAY..MAX_TARGET_DELAY).rev() {
            force_quiet(&mut jb);
            jb.min_depth = Some(1);
            jb.reset();
            assert_eq!(jb.target_delay, expected);
        }
        force_quiet(&mut jb);
        jb.min_depth = Some(1);
        jb.reset();
        assert_eq!(jb.target_delay, MIN_TARGET_DELAY); // floor holds
    }

    #[test]
    fn only_a_phrase_with_a_frame_to_spare_decays() {
        let mut jb = JitterBuffer::new(3);
        for seq in 0..3 {
            jb.push(seq, vec![seq as u8]);
        }
        for _ in 0..3 {
            assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        }
        jb.push(3, vec![3]); // lands on an empty buffer: the cushion ran dry
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        force_quiet(&mut jb);
        jb.reset();
        assert_eq!(jb.target_delay, 3, "a phrase that used it all keeps it");

        for seq in 10..13 {
            jb.push(seq, vec![seq as u8]);
        }
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        jb.push(13, vec![13]); // two still waiting
        for _ in 0..3 {
            assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        }
        force_quiet(&mut jb);
        jb.reset();
        assert_eq!(jb.target_delay, 2, "a phrase with a frame to spare decays");
    }

    /// Play `jb` dry from `seq` on: a cushion's worth of frames, then the
    /// buffer is empty. Returns the sequence after them.
    fn play_dry(jb: &mut JitterBuffer, seq: u32) -> u32 {
        let n = jb.target() as u32;
        for s in seq..seq + n {
            jb.push(s, vec![s as u8]);
        }
        for _ in 0..n {
            assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        }
        seq + n
    }

    /// A lost packet whose successor came one tick too late (a stall frame,
    /// then the gap): one frame of look-ahead is what FEC needed, so the
    /// target grows to the loss depth, holds there while losses go on, and
    /// never passes it on losses alone.
    #[test]
    fn a_loss_stall_grows_the_target_to_the_loss_depth_and_no_further() {
        let mut jb = JitterBuffer::new(2);
        let mut seq = 0;
        for round in 0..4 {
            let lost = play_dry(&mut jb, seq);
            // `lost` is lost: the buffer is empty when it is due
            assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
            assert_eq!(jb.last_pop(), PopKind::StallPlc);
            jb.push(lost + 1, vec![3]);
            force_quiet(&mut jb);
            assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
            assert_eq!(jb.last_pop(), PopKind::LostGap);
            assert_eq!(jb.target(), LOSS_DEPTH, "round {round}");
            assert!(jb.last_change.is_some(), "held while losses go on");
            assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
            jb.reset();
            seq += 10;
        }
        // The depth rule's hook (DRED, T3.3): one deeper
        jb.set_loss_depth(4);
        let lost = play_dry(&mut jb, seq);
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        jb.push(lost + 1, vec![3]);
        force_quiet(&mut jb);
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        assert_eq!(jb.target(), 4);
        // A plain gap (the next packet was there in time) is FEC's own job
        let mut jb = JitterBuffer::new(2);
        jb.push(0, vec![0]);
        jb.push(2, vec![2]);
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
        assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        assert_eq!(jb.target(), 2);
    }

    /// After a stall past the bridge the backlog arrives at once: the buffer
    /// keeps its newest target + 1 frames, and a reordered packet of the same
    /// burst is not read as lateness. A fresh phrase keeps its first frames.
    #[test]
    fn a_backlog_after_a_rebuffer_keeps_the_newest_target_plus_one() {
        let mut jb = JitterBuffer::new(2);
        play_dry(&mut jb, 0);
        for _ in 0..MAX_STALL_PLC {
            assert!(matches!(jb.pop(), Some(JitterFrame::Lost)));
        }
        assert!(jb.pop().is_none());
        assert!(jb.is_buffering());
        for seq in (2..20u32).chain([9]) {
            jb.push(seq, vec![seq as u8]);
        }
        assert_eq!(jb.len(), 3);
        assert_eq!(jb.target(), 2, "a reordered backlog packet is not lateness");
        for want in 17..20u8 {
            match jb.pop() {
                Some(JitterFrame::Ready(d)) => assert_eq!(d, vec![want]),
                _ => panic!("expected {want}"),
            }
        }
        // A fresh start keeps what it got (up to 4 x target)
        let mut jb = JitterBuffer::new(2);
        for seq in 0..6u32 {
            jb.push(seq, vec![seq as u8]);
        }
        assert_eq!(jb.len(), 6);
    }

    /// An end of transmission ends the wait for a full cushion.
    #[test]
    fn end_buffering_plays_what_is_there() {
        let mut jb = JitterBuffer::new(3);
        jb.push(7, vec![7]);
        assert!(jb.pop().is_none());
        jb.end_buffering();
        assert!(matches!(jb.pop(), Some(JitterFrame::Ready(d)) if d == vec![7]));
        jb.end_buffering(); // playing: nothing to end
        assert!(!jb.is_buffering());
    }

    #[test]
    fn a_standing_surplus_is_shed_a_frame_a_second() {
        let mut jb = JitterBuffer::new(2);
        for seq in 0..7 {
            jb.push(seq, vec![seq as u8]);
        }
        for seq in 7..7 + SHED_AFTER as u32 {
            assert!(!jb.take_surplus());
            assert!(matches!(jb.pop(), Some(JitterFrame::Ready(_))));
            jb.push(seq, vec![seq as u8]);
        }
        assert!(jb.take_surplus());
        assert!(!jb.take_surplus(), "once per second, not every pop");
    }
}
