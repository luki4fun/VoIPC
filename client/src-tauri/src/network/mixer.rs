//! The voice mixer: every source's frames in, one playback stream out, the layers of one voice,
//! the voice-quality figures the connection bars show, and the page's commands for how we hear
//! each person (volume, effect) and for the call's stats.

use super::*;
use crate::app_state::{voice, AppState};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tauri::State;

/// One remote audio stream feeding the mixer: voice per session, or a
/// screen-share audio stream (keyed with [`SCREEN_AUDIO_FLAG`] set).
pub(super) struct MixSource {
    /// The stream itself — jitter buffer, decoder, the drain after an end of
    /// transmission, surplus shedding, this lane's chain — in l4f-audio, so
    /// the voice bench runs the same code. On the mixer thread's arrival
    /// clock (packets reach it through a hand-over queue).
    pub(super) lane: l4f_audio::voice_mix::Lane<l4f_audio::mix_thread::ArrivalClock>,
    /// Extra renders of this same voice, in the order the game listed them.
    /// Grown on demand: a chain carries about 22 kB of delay line, so nobody
    /// who is heard once pays for the three they are not.
    layers: Vec<LayerMix>,
    /// This frame's decode, made before the spatial state is locked for the
    /// render (see [`VoiceMixer`]'s `mix`).
    frame: Option<l4f_audio::voice_mix::LaneFrame>,
}

impl MixSource {
    /// A voice's lane, or (`screen_audio`) a share's sound's, which decodes and plays in
    /// stereo (row 5.3; an older sharer's mono packets play on both sides).
    pub(super) fn new(
        clock: &l4f_audio::mix_thread::ArrivalClock,
        screen_audio: bool,
    ) -> anyhow::Result<Self> {
        let lane = if screen_audio {
            l4f_audio::voice_mix::Lane::stereo_with_clock(clock.clone())?
        } else {
            l4f_audio::voice_mix::Lane::with_clock(clock.clone())?
        };
        Ok(Self {
            lane,
            layers: Vec::new(),
            frame: None,
        })
    }
}

/// The mixer's per-frame statistics: frames played and concealed, counted
/// as each lane decodes.
pub(super) struct PlayedLost<'a> {
    pub(super) played: &'a AtomicU32,
    pub(super) lost: &'a AtomicU32,
    /// The connection bars' counts, of voice lanes only.
    pub(super) quality: &'a VoiceQuality,
    /// A watched share's sound's counts, of screen-share audio lanes only.
    pub(super) share_sound: &'a ShareSoundCounts,
    /// The lane being decoded is a voice (not a screen-share audio) lane.
    pub(super) voice: bool,
}

impl l4f_audio::voice_mix::LaneEvents for PlayedLost<'_> {
    fn ready(&mut self) {
        self.played.fetch_add(1, Ordering::Relaxed);
        if self.voice {
            self.quality.frames.fetch_add(1, Ordering::Relaxed);
        } else {
            self.share_sound.frames.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn lost(&mut self, kind: l4f_audio::jitter::PopKind, fec: bool) {
        self.lost.fetch_add(1, Ordering::Relaxed);
        if self.voice {
            self.quality.count_lost(kind, fec);
        } else {
            self.share_sound.count_lost(kind, fec);
        }
    }

    fn dred(&mut self) {
        if self.voice {
            self.quality.dred.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn rebuffer(&mut self) {
        if self.voice {
            self.quality.rebuffers.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What the connection bars show (1.15.0), counted per frame of every voice
/// lane; screen-share audio is not the call. The bars colour by what is
/// heard, `concealed`, and show the network's loss beside it as a number, so
/// a frame the next packet's FEC rebuilt in full no longer reads as a hole
/// (it used to turn the bars yellow at 1 % of scattered loss with nothing
/// audible missing). Read by `get_voice_stats`.
#[derive(Default)]
pub struct VoiceQuality {
    /// Frames a voice lane played: decoded, rebuilt from FEC, or concealed.
    pub frames: AtomicU32,
    /// Of those, concealed (Opus PLC): a lost packet with no FEC to rebuild
    /// it from, and the frames that bridge a packet not here yet.
    pub concealed: AtomicU32,
    /// Of those, frames whose own packet the network lost (a later packet
    /// was already here), whether FEC rebuilt them or not.
    pub network_lost: AtomicU32,
    /// Of the lost frames, rebuilt from a later packet's DRED (1.15.0).
    pub dred: AtomicU32,
    /// Of the lost frames, rebuilt from a later packet: the next one's
    /// in-band FEC, or DRED (the call's stats panel, 1.15 T5.1).
    pub rebuilt: AtomicU32,
    /// Of the concealed frames, the ones that bridged a packet not here yet
    /// (nothing buffered): a stall, not a loss.
    pub stalls: AtomicU32,
    /// Stalls that ran past the bridge: the lane went quiet and buffered
    /// again.
    pub rebuffers: AtomicU32,
    /// Holes the playback device found in the ring (each once, empty reads
    /// after sound included): the crack people hear. Only the stream the
    /// call plays on counts them.
    pub underruns: AtomicU32,
    /// The deepest jitter buffer target of the voice lanes playing now, in
    /// frames (20 ms each); 0 while nobody is heard.
    pub jitter_frames: AtomicU32,
    /// Our own voice's burst protection (1.15.0, T3.3): the step the capture
    /// task's encoder follows, and the policy that picks it from the relay's
    /// `VoiceLossSummary` (protocol 27). An older relay sends none, and our
    /// voice keeps the default step there.
    pub protection: l4f_audio::encoder::ProtectionHandle,
    policy: std::sync::Mutex<l4f_audio::encoder::ProtectionPolicy>,
    /// The relay's last count of our voice lost on the way to it, per
    /// thousand, and when it came (`screenshare::epoch_ms`; 0: never).
    uplink_permille: AtomicU32,
    uplink_at_ms: AtomicU64,
    /// The same summary's listeners of our voice, and of those the ones
    /// with a lossy path from the relay (shown beside the uplink figure).
    listeners: AtomicU32,
    lossy_listeners: AtomicU32,
}

/// The uplink figure stands this long after the relay's last summary (sent
/// once a second while we talk): then nothing is shown, rather than an old
/// number.
pub(super) const UPLINK_FIGURE_MS: u64 = 3_000;

impl VoiceQuality {
    /// The relay's summary of our voice's last second (protocol 27): the
    /// uplink figure, and the step the encoder follows from now.
    ///
    /// Only this switches the step, so on a relay before 27 our voice never
    /// leaves the default one (review F4): that relay serves the 1.14 browser
    /// page, whose decoder finds no in-band FEC in a DRED-step packet and
    /// would conceal every single loss it now rebuilds. A 27 relay serves the
    /// page that reads it.
    pub(super) fn on_summary(&self, report: l4f_audio::encoder::LossReport, now_ms: u64) {
        self.uplink_permille
            .store(report.uplink_permille as u32, Ordering::Relaxed);
        self.listeners.store(report.listeners, Ordering::Relaxed);
        self.lossy_listeners
            .store(report.lossy_listeners, Ordering::Relaxed);
        self.uplink_at_ms.store(now_ms, Ordering::Relaxed);
        let mut policy = self.policy.lock().unwrap_or_else(PoisonError::into_inner);
        let was = policy.step();
        let step = policy.report(&report, std::time::Instant::now());
        self.protection.set(step);
        if step != was {
            info!(?step, ?report, "voice burst protection");
        }
    }

    /// Our voice lost on the way to the relay, whole percent, as the relay
    /// last counted it; `None` while no recent count came (an older relay, or
    /// we are not talking).
    pub fn uplink_percent(&self, now_ms: u64) -> Option<u32> {
        let at = self.uplink_at_ms.load(Ordering::Relaxed);
        (at != 0 && now_ms.saturating_sub(at) < UPLINK_FIGURE_MS)
            .then(|| (self.uplink_permille.load(Ordering::Relaxed) + 5) / 10)
    }

    /// The relay's last count of our voice's listeners: (listeners, of
    /// those with a lossy path), while the uplink figure stands.
    pub fn listeners(&self, now_ms: u64) -> Option<(u32, u32)> {
        self.uplink_percent(now_ms).map(|_| {
            (
                self.listeners.load(Ordering::Relaxed),
                self.lossy_listeners.load(Ordering::Relaxed),
            )
        })
    }

    pub(super) fn count_lost(&self, kind: l4f_audio::jitter::PopKind, fec: bool) {
        use l4f_audio::jitter::PopKind;
        self.frames.fetch_add(1, Ordering::Relaxed);
        if fec {
            self.rebuilt.fetch_add(1, Ordering::Relaxed);
        } else {
            self.concealed.fetch_add(1, Ordering::Relaxed);
            if kind == PopKind::StallPlc {
                self.stalls.fetch_add(1, Ordering::Relaxed);
            }
        }
        if matches!(kind, PopKind::LostGap | PopKind::LostResync) {
            self.network_lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// What a watched share's sound lost and concealed (row 6.1), counted per frame of its lanes,
/// as [`VoiceQuality`] counts the voices': the share's stats show it, and it stays out of the
/// call's (a film's sound is not the call). Read by `get_screen_share_stats`.
#[derive(Default)]
pub struct ShareSoundCounts {
    /// Frames the share's sound played: decoded, rebuilt, or concealed.
    pub frames: AtomicU32,
    /// Of those, frames whose own packet the network lost (a later one was already here).
    pub network_lost: AtomicU32,
    /// Of those, concealed (Opus PLC): lost with nothing to rebuild it from, or late.
    pub concealed: AtomicU32,
}

impl ShareSoundCounts {
    fn count_lost(&self, kind: l4f_audio::jitter::PopKind, fec: bool) {
        use l4f_audio::jitter::PopKind;
        self.frames.fetch_add(1, Ordering::Relaxed);
        if !fec {
            self.concealed.fetch_add(1, Ordering::Relaxed);
        }
        if matches!(kind, PopKind::LostGap | PopKind::LostResync) {
            self.network_lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One extra render of a source: the same decoded frame, mixed again through
/// its own chain, with its own placement, ear and delay.
#[derive(Default)]
pub(super) struct LayerMix {
    chain: l4f_audio::mixer::SourceChain,
    /// Frames held back by `delay_frames`; empty while the layer is not
    /// delayed, which is the common case and costs nothing.
    pub(super) ring: VecDeque<Vec<f32>>,
}

impl LayerMix {
    /// Put this frame into the delay line and take out whichever one is now
    /// due. `None` means nothing to play yet: the line is still filling, or —
    /// with `pcm` `None` — it has drained after the speaker stopped.
    ///
    /// A delay of zero keeps no line at all, so the overwhelmingly common
    /// layer costs one branch.
    pub(super) fn delayed(&mut self, pcm: Option<&[f32]>, delay_frames: u8) -> Option<Vec<f32>> {
        if delay_frames == 0 {
            self.ring.clear();
            return None;
        }
        if let Some(pcm) = pcm {
            self.ring.push_back(pcm.to_vec());
        }
        // A shorter delay takes effect now, not at the next pause. The line
        // pops exactly one frame per push, so without this it keeps whatever
        // length it grew to and the layer stays late for the rest of the
        // sentence. Dropping the surplus is a cut, which is what asking for a
        // shorter delay means.
        while self.ring.len() > delay_frames as usize + 1 {
            self.ring.pop_front();
        }
        if self.ring.len() > delay_frames as usize || (pcm.is_none() && !self.ring.is_empty()) {
            self.ring.pop_front()
        } else {
            None
        }
    }
}

/// Mix one source's extra renders into this frame, and say whether any of them
/// put anything there.
///
/// `pcm` is the frame just decoded, or `None` when the speaker has nothing to
/// play — a delayed layer still owes whatever is in its line, which is exactly
/// how a radio double outlives the voice that caused it.
#[allow(clippy::too_many_arguments)]
pub(super) fn mix_layers(
    layers: &mut Vec<LayerMix>,
    specs: &[l4f_audio::spatial::Source],
    sp: &crate::app_state::SpatialState,
    stereo: &mut [f32],
    pcm: Option<&[f32]>,
    vol: f32,
    drained: bool,
    deafened: bool,
    water: u8,
    reverb: u8,
    now: std::time::Instant,
) -> bool {
    // A game adds and drops layers between ticks. Resizing here is also what
    // frees the chains of a layer it dropped; its reverb tail goes with it,
    // which is the price of not keeping a chain per layer anyone ever had.
    if layers.len() != specs.len() {
        layers.resize_with(specs.len(), LayerMix::default);
    }
    let mut played = false;
    for (layer, spec) in layers.iter_mut().zip(specs) {
        let delayed = layer.delayed(pcm, spec.delay_frames);
        let frame = if spec.delay_frames == 0 {
            pcm
        } else {
            delayed.as_deref()
        };
        match frame {
            Some(f) if !deafened => {
                let g = sp.render_gains(spec, now);
                layer.chain.render(
                    stereo,
                    f,
                    (g.l * vol, g.r * vol),
                    g.lp_a,
                    spec.fx,
                    water,
                    reverb,
                );
                played = true;
            }
            // Nothing this frame: close the squelch and let the tail run.
            // Deafened decodes and drops, exactly as the base render does.
            _ => {
                let mut nothing: [f32; 0] = [];
                let out: &mut [f32] = if deafened { &mut nothing } else { stereo };
                if layer.chain.stop(out, spec.fx, drained, water, reverb) {
                    played = true;
                }
            }
        }
    }
    played
}

/// Set on the key of screen-share audio sources (session_ids are small counters).
pub(super) const SCREEN_AUDIO_FLAG: u32 = 0x8000_0000;

/// How long a share sound's place stays the place to hold a picture to (the browser's
/// `soundOffset` freshness).
const SHARE_SOUND_FRESH: std::time::Duration = std::time::Duration::from_secs(1);

/// Row 5.6: where each share's sound stands as this device plays it, for the desktop viewer's
/// hold of the picture (native-view.ts asks `share_sound_offset`): per sharer, the wall-clock
/// ms its frames leave the mix minus their sender ms (both apps stamp sound and picture on one
/// share clock), and when that was last seen. App-wide, as the share's volume: only the
/// call's connection plays a share's sound.
#[derive(Default)]
pub struct ShareSoundClock {
    at: std::sync::Mutex<HashMap<u32, (f64, std::time::Instant)>>,
}

impl ShareSoundClock {
    /// `sharer`'s sound sent at `sent_ms` leaves the mix at `leaves_ms` (wall clock).
    pub(super) fn heard(&self, sharer: u32, sent_ms: u32, leaves_ms: f64, now: std::time::Instant) {
        let mut at = self
            .at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        at.insert(sharer, (leaves_ms - f64::from(sent_ms), now));
    }

    /// Where `sharer`'s sound stands (wall-clock ms minus sender ms), if it played in the last
    /// second; the page bounds what it does with it (`heldToSound`: the stamps are hints).
    pub fn offset(&self, sharer: u32, now: std::time::Instant) -> Option<f64> {
        let at = self
            .at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        at.get(&sharer)
            .filter(|(_, seen)| now.saturating_duration_since(*seen) < SHARE_SOUND_FRESH)
            .map(|(offset, _)| *offset)
    }
}

/// The mixer's side of [`ShareSoundClock`]: the share frames this mix played from a packet,
/// told to the clock once the frame's place in the device queue is known (`played`).
#[derive(Default)]
pub(super) struct SharePlayed {
    /// Each share lane's sender time played last: a concealed frame repeats it and says nothing
    last: HashMap<u32, u32>,
    /// (sharer, sender ms) of the frames this mix played
    frames: Vec<(u32, u32)>,
}

impl SharePlayed {
    /// A new mix starts: frames of a mix nobody played out are not reported.
    pub(super) fn begin(&mut self) {
        self.frames.clear();
    }

    /// `sharer`'s lane now plays the frame sent at `playing` (`Lane::playing`).
    pub(super) fn note(&mut self, sharer: u32, playing: Option<u32>) {
        if let Some(sent) = playing {
            if self.last.insert(sharer, sent) != Some(sent) {
                self.frames.push((sharer, sent));
            }
        }
    }

    /// The mix went to the device with `queued` samples (48 kHz, per channel) ahead of it, at
    /// `now_ms` on the wall clock: its frames leave the mix that much later.
    pub(super) fn left(
        &mut self,
        queued: usize,
        now_ms: f64,
        clock: &ShareSoundClock,
        now: std::time::Instant,
    ) {
        let leaves = now_ms + queued as f64 * 1000.0 / 48_000.0;
        for (sharer, sent) in self.frames.drain(..) {
            clock.heard(sharer, sent, leaves, now);
        }
    }
}

/// Row 5.6: where `sharer`'s share sound stands as this device plays it: wall-clock ms its
/// frames leave the mix minus their sender ms; null when it did not play in the last second.
/// The desktop viewer holds the share's picture to it (native-view.ts, playout-rules.ts).
#[tauri::command]
pub async fn share_sound_offset(
    state: State<'_, AppState>,
    sharer: u32,
) -> Result<Option<f64>, String> {
    Ok(state
        .share_sound_clock
        .offset(sharer, std::time::Instant::now()))
}

pub(super) type MixSources = HashMap<u32, MixSource>;

/// Most sources the mixer holds at once — talkers and shares heard in the
/// last [`l4f_audio::voice_mix::SOURCE_IDLE_PRUNE`]. The session id a source is keyed by is not
/// covered by the media encryption, so a relay rewriting it could otherwise
/// make one valid packet into a decoder each, without end.
pub(super) const MAX_MIX_SOURCES: usize = 256;

/// True at most once a second per `last`: a line per packet is fifty a
/// second per speaker while a key is missing — every join, until it arrives.
pub(super) fn log_due(last: &mut Option<std::time::Instant>) -> bool {
    let now = std::time::Instant::now();
    if last.is_some_and(|t| now.duration_since(t) < std::time::Duration::from_secs(1)) {
        return false;
    }
    *last = Some(now);
    true
}

/// Whether the mixer is at [`MAX_MIX_SOURCES`]; says so once a second.
pub(super) fn full_sources(
    map: &HashMap<u32, MixSource>,
    log: &mut Option<std::time::Instant>,
) -> bool {
    let full = map.len() >= MAX_MIX_SOURCES;
    if full && log_due(log) {
        warn!(
            sources = map.len(),
            "mixer is full, dropping audio from a new source"
        );
    }
    full
}

/// The voice mixer of one connection, run by `l4f_audio::mix_thread` on a
/// thread of its own (1.15; a task on the shared runtime until then). The
/// thread owns the loop: device-clocked, it asks for a frame whenever the
/// playback ring has room, and opens, closes and rebuilds the playback
/// stream (on its device thread) when `playback_restart` is set (device
/// error or output device change). This is the frame: take what the receive
/// task handed over, pull, decode and mix one 20ms frame per source
/// (FEC/PLC on loss), with per-user and master gain, placement and effects.
///
/// Holds a stream only while this connection has voice, or runs the settings
/// panel's spatial test. One stream per open server was that many low-latency
/// streams on one device — on Android, battery and fast-track budget — and
/// every mixer drained the process-wide underrun statistics, stealing the
/// voice stream's readings. With no stream it keeps its 20 ms clock, so the
/// jitter buffers still drain.
///
/// Pulled by the device rather than driven by a timer: a 20ms `interval` and
/// the device clock drift against each other, and cpal's ALSA backend asks for
/// every free frame per wake (25ms periods, more when the thread woke late),
/// so a timer-fed ring sits one late tick away from a hole at all times. That
/// hole is zero-filled into the device buffer, which is the crack people hear.
pub(super) struct VoiceMixer {
    /// What the receive task handed over, in arrival order.
    pub(super) inbox: l4f_audio::mix_thread::HandoverRx,
    /// The lanes' clock: a packet's arrival time while it is pushed.
    pub(super) clock: l4f_audio::mix_thread::ArrivalClock,
    /// Per-user jitter buffers + decoders, and screen-share audio.
    pub(super) sources: MixSources,
    /// Ends of transmission a lane took: the receive task turns that
    /// talker's speaking indicator off.
    pub(super) eot_taken: mpsc::UnboundedSender<u32>,
    pub(super) is_deafened: Arc<AtomicBool>,
    pub(super) user_volumes: Arc<std::sync::Mutex<HashMap<u32, f32>>>,
    pub(super) user_fx: Arc<std::sync::Mutex<HashMap<u32, crate::app_state::LaneFx>>>,
    pub(super) source_levels: Arc<std::sync::Mutex<HashMap<u32, f32>>>,
    pub(super) spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    pub(super) master_volume: Arc<AtomicU32>,
    /// A share's sound's own volume (`AppState::share_volume`)
    pub(super) share_volume: Arc<AtomicU32>,
    /// Where each share's sound stands as it plays (row 5.6), for the desktop viewer's hold
    pub(super) share_sound_clock: Arc<ShareSoundClock>,
    /// This mix's share frames, told to `share_sound_clock` once their place in the queue is known
    pub(super) share_played: SharePlayed,
    pub(super) voice_frames_played: Arc<AtomicU32>,
    pub(super) voice_frames_lost: Arc<AtomicU32>,
    pub(super) voice_quality: Arc<VoiceQuality>,
    /// A watched share's sound's counts (`ShareHandles::share_sound`).
    pub(super) share_sound: Arc<ShareSoundCounts>,
    pub(super) app_handle: tauri::AppHandle,
    pub(super) is_voice: Arc<AtomicBool>,
    #[cfg(not(target_os = "android"))]
    pub(super) echo_reference: Arc<l4f_audio::echo::EchoReference>,
    pub(super) error_emitted: bool,
    pub(super) decode_log: Option<std::time::Instant>,
    pub(super) source_log: Option<std::time::Instant>,
    /// One frame of the settings panel's spatial test, when it runs
    pub(super) test_frame: Vec<f32>,
}

impl VoiceMixer {
    /// Push what the receive task handed over into the lanes, in arrival
    /// order and at its arrival time (the jitter buffer's timing rules read
    /// it), before the frame that plays it.
    pub(super) fn take_handover(&mut self) {
        use l4f_audio::mix_thread::Inbound;
        let Self {
            inbox,
            clock,
            sources,
            eot_taken,
            source_log,
            ..
        } = self;
        while let Some(arrival) = inbox.try_recv() {
            clock.at(arrival.at, || match arrival.item {
                Inbound::Voice {
                    key,
                    sequence,
                    opus,
                } => {
                    if let Some(src) = mix_source(sources, key, clock, source_log) {
                        src.lane.push_voice(sequence, opus);
                    }
                }
                Inbound::Screen {
                    key,
                    sequence,
                    opus,
                    sent_ms,
                } => {
                    if let Some(src) = mix_source(sources, key, clock, source_log) {
                        src.lane.push_screen_at(sequence, opus, sent_ms);
                    }
                }
                // Mark EOT — the lane resets the jitter buffer after draining
                // the buffered tail (an immediate reset would clip the end of
                // the last word). The decoder stays alive for continuity
                // across bursts. A repeated or stale copy is not news: the
                // lane ignores it, and so does the speaking indicator (a late
                // copy would blink a talker who already went on).
                Inbound::Eot { key, next } => {
                    let taken = sources
                        .get_mut(&key)
                        .is_none_or(|src| src.lane.end_of_transmission_at(next));
                    if taken {
                        let _ = eot_taken.send(key);
                    }
                }
            });
        }
    }
}

/// The source `key` (a session, or a screen share's flagged key), made on its
/// first packet, unless the mixer is full.
pub(super) fn mix_source<'a>(
    map: &'a mut MixSources,
    key: u32,
    clock: &l4f_audio::mix_thread::ArrivalClock,
    log: &mut Option<std::time::Instant>,
) -> Option<&'a mut MixSource> {
    if !map.contains_key(&key) && full_sources(map, log) {
        return None;
    }
    match map.entry(key) {
        std::collections::hash_map::Entry::Occupied(e) => Some(e.into_mut()),
        std::collections::hash_map::Entry::Vacant(v) => {
            match MixSource::new(clock, key & SCREEN_AUDIO_FLAG != 0) {
                Ok(s) => Some(v.insert(s)),
                Err(e) => {
                    warn!("Failed to create Opus decoder for source {key:#x}: {e}");
                    None
                }
            }
        }
    }
}

impl l4f_audio::mix_thread::MixHost for VoiceMixer {
    fn wanted(&mut self) -> bool {
        let testing = match self.spatial.lock() {
            Ok(s) => s.test.is_some(),
            Err(poisoned) => poisoned.into_inner().test.is_some(),
        };
        self.is_voice.load(Ordering::Relaxed) || testing
    }

    fn mix(&mut self, stereo: &mut [f32], wanted: bool) {
        use l4f_audio::voice_mix::LaneFrame;
        self.take_handover();

        // Pull, decode and mix one frame per source. Each source's gain ramp
        // state stays with its own chain — a per-frame gain step would click.
        // Silent while nobody listens here. Every lane's gain ramps to it over
        // one frame, so the old room fades out instead of being played on top
        // of the new one, and the stream closes on silence rather than being
        // cut from under live speech — that cut would click.
        let master = if wanted {
            f32::from_bits(self.master_volume.load(Ordering::Relaxed))
        } else {
            0.0
        };
        let deafened = self.is_deafened.load(Ordering::Relaxed);
        let share_volume = f32::from_bits(self.share_volume.load(Ordering::Relaxed));
        let volumes = self
            .user_volumes
            .lock()
            .map(|v| v.clone())
            .unwrap_or_default();
        let listener_fx = self.user_fx.lock().map(|v| v.clone()).unwrap_or_default();

        // Every lane's next frame first, before the spatial state is locked:
        // the drain after an end of transmission, the pop, FEC/PLC, and
        // surplus shedding (l4f-audio's Lane, shared with the voice bench).
        // The receive task locks the spatial state for every position beacon,
        // and must not wait behind the decodes (1.15, review F3).
        self.sources.retain(|_, s| s.lane.is_active());
        {
            // Played and concealed frames, counted as each lane decodes
            let mut played_lost = PlayedLost {
                played: &self.voice_frames_played,
                lost: &self.voice_frames_lost,
                quality: &self.voice_quality,
                share_sound: &self.share_sound,
                voice: true,
            };
            // The deepest voice lane's target, for the call's stats panel
            let mut jitter_frames = 0;
            self.share_played.begin();
            for (&key, src) in self.sources.iter_mut() {
                played_lost.voice = key & SCREEN_AUDIO_FLAG == 0;
                src.frame = Some(src.lane.next_frame(&mut played_lost));
                if played_lost.voice {
                    jitter_frames = jitter_frames.max(src.lane.jitter().target());
                } else {
                    // Which sender time of the share's sound this frame plays (row 5.6)
                    self.share_played
                        .note(key & !SCREEN_AUDIO_FLAG, src.lane.playing());
                }
            }
            self.voice_quality
                .jitter_frames
                .store(jitter_frames as u32, Ordering::Relaxed);
        }

        // Then the render, under the spatial state: placements, effects and
        // layers. Its writers (room drags, SDK updates, beacons) hold it for
        // microseconds; the render holds it for the gains and the chains,
        // never across a decode.
        let mut sp = match self.spatial.lock() {
            Ok(s) => s,
            Err(poisoned) => poisoned.into_inner(),
        };
        let sdk_room = sp.sdk_room();

        // Rebuilt from scratch each frame: an entry left behind by a pruned
        // source would light a meter for somebody who is no longer here.
        let mut levels: Vec<(u32, f32)> = Vec::new();
        // One clock for the whole frame: every glide is read against it
        let now = std::time::Instant::now();
        {
            for (&key, src) in self.sources.iter_mut() {
                let is_screen_audio = key & SCREEN_AUDIO_FLAG != 0;
                let user_id = key & !SCREEN_AUDIO_FLAG;
                // This lane's own controls, or the game's while it drives the
                // mix; a screen share is never given an effect.
                let local = if is_screen_audio || sp.sdk_active {
                    None
                } else {
                    listener_fx.get(&user_id).copied()
                };
                let fx = if is_screen_audio {
                    l4f_audio::spatial::Effect::None
                } else {
                    local.map_or_else(|| sp.effect_for(user_id), |l| l.effect)
                };
                // A game that says the listener is in a cave puts every lane in
                // it; otherwise each lane carries its own.
                let (water, reverb) = match sdk_room {
                    Some(room) if !is_screen_audio => room,
                    _ => local.map_or((0, 0), |l| (l.water, l.reverb)),
                };

                // The lane's next frame, decoded above
                let pcm = match src
                    .frame
                    .take()
                    .unwrap_or(LaneFrame::Silent { drained: false })
                {
                    // Nothing to play: a radio closes its squelch, at once on
                    // an end-of-transmission and after a pause otherwise
                    LaneFrame::Silent { drained } => {
                        let mut nothing: [f32; 0] = [];
                        let out: &mut [f32] = if deafened { &mut nothing } else { stereo };
                        src.lane.chain.stop(out, fx, drained, water, reverb);
                        if src.lane.channels() == 2 {
                            continue; // a share's stereo sound has no layers
                        }
                        // A delayed layer still owes what is in its line: the
                        // radio double outlives the voice that caused it.
                        let vol =
                            lane_volume(is_screen_audio, user_id, &volumes, share_volume) * master;
                        mix_layers(
                            &mut src.layers,
                            sp.layers_for(user_id),
                            &sp,
                            stereo,
                            None,
                            vol,
                            drained,
                            deafened,
                            water,
                            reverb,
                            now,
                        );
                        continue;
                    }
                    LaneFrame::Error(e) => {
                        if log_due(&mut self.decode_log) {
                            warn!("Opus decode error from source {:#x}: {}", key, e);
                        }
                        continue;
                    }
                    LaneFrame::Pcm(pcm) => pcm,
                };
                // A frame to play means no end of transmission drained here
                let drained = false;
                if deafened {
                    continue; // decoded to keep the Opus state, then dropped
                }

                let vol = lane_volume(is_screen_audio, user_id, &volumes, share_volume) * master;
                let g = sp.gains_for(user_id, is_screen_audio, now);
                if src.lane.channels() == 2 {
                    // A share's stereo sound: each side to its own, the placement a balance;
                    // no effect, muffle or layer (a share is not a voice)
                    src.lane
                        .chain
                        .render_stereo(stereo, &pcm, (g.l * vol, g.r * vol));
                    continue;
                }
                // The listener's own muffle is the filter only, never a level
                // cut: the volume slider sits right beside it in the panel.
                let lp_a = match local {
                    Some(l) if l.muffle > 0 => {
                        g.lp_a.min(l4f_audio::spatial::muffle_lp_a(l.muffle))
                    }
                    _ => g.lp_a,
                };
                src.lane.chain.render(
                    stereo,
                    &pcm,
                    (g.l * vol, g.r * vol),
                    lp_a,
                    fx,
                    water,
                    reverb,
                );
                // Then again, once per extra way this voice is being heard.
                // The meter stays on the base render: one person, one strip.
                mix_layers(
                    &mut src.layers,
                    sp.layers_for(user_id),
                    &sp,
                    stereo,
                    Some(&pcm),
                    vol,
                    drained,
                    deafened,
                    water,
                    reverb,
                    now,
                );
                if !is_screen_audio {
                    levels.push((user_id, src.lane.chain.mix.level));
                }
            }
        }

        if let Ok(mut map) = self.source_levels.lock() {
            map.clear();
            map.extend(levels.iter().copied());
        }

        // The settings panel's spatial test: a synthetic voice on the test
        // orbit, rendered by the same gains() and the same ramped mix as a
        // real speaker. Always relative to the default listener — the test is
        // about the headphones, not about where the user stands in the room —
        // and it honours the spatial-audio toggle, so flipping that while it
        // runs is the A/B comparison.
        let spatial_enabled = sp.enabled;
        let mut test_finished = false;
        if let Some(test) = sp.test.as_mut() {
            if deafened {
                // Phase frozen: undeafening resumes without a click
                test_finished = test.stopping;
            } else {
                self.test_frame
                    .resize(l4f_audio::format::OPUS_FRAME_SIZE, 0.0);
                l4f_audio::spatial::test_voice_frame(test.sample, &mut self.test_frame);
                test.sample += self.test_frame.len() as u64;
                let (target, lp_a) = test.frame_target(
                    spatial_enabled,
                    master,
                    test.started.elapsed().as_secs_f32(),
                );
                l4f_audio::mixer::mix_source_stereo(
                    stereo,
                    &self.test_frame,
                    &mut test.mix,
                    target,
                    lp_a,
                );
                test_finished = test.stopping;
            }
        }
        if test_finished {
            sp.test = None;
        }
        drop(sp);
    }

    /// The echo canceller gets exactly what plays — from the mixer that is
    /// feeding a device: every connection runs one.
    fn played(&mut self, _played: &[f32], queued: usize) {
        #[cfg(not(target_os = "android"))]
        self.echo_reference.push_stereo_queued(_played, queued);
        // This frame leaves the mix once what is queued ahead of it has played (row 5.6)
        self.share_played.left(
            queued,
            crate::screenshare::epoch_ms() as f64,
            &self.share_sound_clock,
            std::time::Instant::now(),
        );
    }

    fn opened(&mut self, rate: u32) {
        // New speakers have their own latency (and the old ring's unplayed
        // cushion sits in the reference): the echo canceller measures and
        // learns afresh (op F11; FA-2 F4)
        #[cfg(not(target_os = "android"))]
        self.echo_reference.clear();
        info!("playback stream (re)started at {}Hz", rate);
        if self.error_emitted {
            self.error_emitted = false;
            let _ = self.app_handle.emit(
                "audio-device-restored",
                serde_json::json!({ "device": "speaker" }),
            );
        }
    }

    fn underruns(&mut self, gaps: u32) {
        self.voice_quality
            .underruns
            .fetch_add(gaps, Ordering::Relaxed);
    }

    fn open_failed(&mut self, error: &anyhow::Error) {
        warn!("playback restart failed (retrying): {}", error);
        if !self.error_emitted {
            self.error_emitted = true;
            let _ = self.app_handle.emit(
                "audio-device-error",
                serde_json::json!({
                    "device": "speaker",
                    "error": error.to_string(),
                    "retrying": true,
                }),
            );
        }
    }
}

/// (played, lost, voice frames, concealed, network-lost, uplink percent)
type VoiceStats = (u32, u32, u32, u32, u32, Option<u32>);

/// Voice receive stats since connect: (frames_played, frames_lost) of every
/// lane, screen-share audio included, as before 1.15.0 (the self-test's lanes
/// read these two); then the connection bars' counts of voice lanes only:
/// (voice frames, of those concealed, of those lost by the network), see
/// `network::VoiceQuality`; then our own voice's loss on the way to the server,
/// percent (1.15.0). The UI polls this and judges 2 s windows.
#[tauri::command]
pub async fn get_voice_stats(state: State<'_, AppState>) -> Result<VoiceStats, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let q = &connection.voice_quality;
    Ok((
        connection.voice_frames_played.load(Ordering::Relaxed),
        connection.voice_frames_lost.load(Ordering::Relaxed),
        q.frames.load(Ordering::Relaxed),
        q.concealed.load(Ordering::Relaxed),
        q.network_lost.load(Ordering::Relaxed),
        // Our voice lost on the way to the server, percent, as the relay counts it
        // (protocol 27); none from an older relay or while we are not talking
        q.uplink_percent(crate::screenshare::epoch_ms()),
    ))
}

/// The call's numbers for the stats panel (1.15 T5.1): counts since this
/// connection was made, all from this device; nothing here goes on the wire.
#[derive(serde::Serialize, Debug, Default, PartialEq, Eq)]
pub struct CallStats {
    /// Voice frames played: decoded, rebuilt, or concealed.
    pub frames: u32,
    /// Of those, frames whose own packet the network lost.
    pub network_lost: u32,
    /// Lost frames rebuilt from the next packet's in-band FEC.
    pub fec: u32,
    /// Lost frames rebuilt from a later packet's DRED.
    pub dred: u32,
    /// Lost frames concealed (Opus PLC), stalls not included.
    pub plc: u32,
    /// Frames concealed while a late packet was not here yet.
    pub stall: u32,
    /// Stalls that ran past the bridge (the lane buffered again).
    pub rebuffers: u32,
    /// Holes the playback device found (each once, empty reads included).
    pub underruns: u32,
    /// The deepest voice lane's jitter buffer target now, in milliseconds.
    pub jitter_ms: u32,
    /// Our voice lost on the way to the server, percent; none from an older
    /// relay or while we are not talking.
    pub uplink_percent: Option<u32>,
    /// The same summary's listeners of our voice, and of those the lossy ones.
    pub listeners: Option<u32>,
    pub lossy_listeners: Option<u32>,
}

impl CallStats {
    pub(crate) fn of(q: &crate::network::VoiceQuality, now_ms: u64) -> Self {
        let load = |a: &std::sync::atomic::AtomicU32| a.load(Ordering::Relaxed);
        let rebuilt = load(&q.rebuilt);
        let dred = load(&q.dred).min(rebuilt);
        let concealed = load(&q.concealed);
        let stall = load(&q.stalls).min(concealed);
        let listeners = q.listeners(now_ms);
        Self {
            frames: load(&q.frames),
            network_lost: load(&q.network_lost),
            fec: rebuilt - dred,
            dred,
            plc: concealed - stall,
            stall,
            rebuffers: load(&q.rebuffers),
            underruns: load(&q.underruns),
            jitter_ms: load(&q.jitter_frames) * 20,
            uplink_percent: q.uplink_percent(now_ms),
            listeners: listeners.map(|l| l.0),
            lossy_listeners: listeners.map(|l| l.1),
        }
    }
}

/// The call's numbers for the stats panel ([`CallStats`]).
#[tauri::command]
pub async fn get_call_stats(state: State<'_, AppState>) -> Result<CallStats, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    Ok(CallStats::of(
        &connection.voice_quality,
        crate::screenshare::epoch_ms(),
    ))
}

#[tauri::command]
pub async fn set_user_volume(
    state: State<'_, AppState>,
    user_id: u32,
    volume: f32,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let vol = volume.clamp(0.0, 2.0);
    let mut volumes = connection.user_volumes.lock().map_err(|e| e.to_string())?;
    if (vol - 1.0).abs() < f32::EPSILON {
        volumes.remove(&user_id);
    } else {
        volumes.insert(user_id, vol);
    }
    Ok(())
}

/// A lane's own volume before the master's: a person's voice at the volume set for them, a
/// screen share's sound at the share sound's own (row 5.7), no longer at its sharer's voice
/// volume (turning a loud talker down turned their film down with them).
pub(super) fn lane_volume(
    screen_audio: bool,
    user_id: u32,
    volumes: &HashMap<u32, f32>,
    share_volume: f32,
) -> f32 {
    if screen_audio {
        share_volume
    } else {
        volumes.get(&user_id).copied().unwrap_or(1.0)
    }
}

/// The volume of a watched share's sound, 0.0-2.0 (row 5.7). App-wide, as the master volume:
/// it holds across connections; the page remembers it on this device.
#[tauri::command]
pub async fn set_share_volume(state: State<'_, AppState>, volume: f32) -> Result<(), String> {
    let vol = if volume.is_finite() {
        volume.clamp(0.0, 2.0)
    } else {
        1.0
    };
    state.share_volume.store(vol.to_bits(), Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
pub async fn get_user_volume(state: State<'_, AppState>, user_id: u32) -> Result<f32, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let volumes = connection.user_volumes.lock().map_err(|e| e.to_string())?;
    Ok(volumes.get(&user_id).copied().unwrap_or(1.0))
}

/// How we hear one other user: the same four controls our own microphone has.
/// Per connection and never persisted, because a user id is a session id.
#[tauri::command]
pub async fn set_user_fx(
    state: State<'_, AppState>,
    user_id: u32,
    effect: String,
    muffle: u8,
    reverb: u8,
    water: u8,
) -> Result<(), String> {
    let lane = parse_lane(&effect, muffle, reverb, water)?;
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let mut map = connection.user_fx.lock().map_err(|e| e.to_string())?;
    if lane.is_plain() {
        map.remove(&user_id);
    } else {
        map.insert(user_id, lane);
    }
    Ok(())
}

/// One lane's controls, validated and clamped. Any preset id, plus "none".
/// The table is the single source of truth, so adding a chain does not mean
/// remembering to widen a validator.
fn parse_lane(
    effect: &str,
    muffle: u8,
    reverb: u8,
    water: u8,
) -> Result<crate::app_state::LaneFx, String> {
    let fx = l4f_audio::spatial::effect_from_str(effect);
    if fx == l4f_audio::spatial::Effect::None && effect != "none" {
        return Err(format!("Unknown effect: {effect}"));
    }
    Ok(crate::app_state::LaneFx {
        effect: fx,
        muffle: muffle.min(l4f_audio::spatial::MAX_MUFFLE),
        reverb: reverb.min(l4f_audio::spatial::MAX_REVERB),
        water: water.min(l4f_audio::spatial::MAX_UNDERWATER),
    })
}

/// Pack a lane into one word, so the capture thread can read it without a lock.
fn pack_lane(lane: crate::app_state::LaneFx) -> u32 {
    lane.effect as u32
        | (lane.muffle as u32) << 8
        | (lane.reverb as u32) << 16
        | (lane.water as u32) << 24
}

/// Our own microphone's lane. Everybody hears all of it: it is rendered into
/// the voice before Opus, so no listener can turn it off. Persisted, and
/// settable while disconnected.
#[tauri::command]
pub async fn set_mic_fx(
    state: State<'_, AppState>,
    effect: String,
    muffle: u8,
    reverb: u8,
    water: u8,
) -> Result<(), String> {
    let lane = parse_lane(&effect, muffle, reverb, water)?;
    state
        .sender_lane
        .store(pack_lane(lane), std::sync::atomic::Ordering::Relaxed);
    let mut config = state.config();
    config.mic_effect = effect;
    config.mic_muffle = lane.muffle;
    config.mic_reverb = lane.reverb;
    config.mic_water = lane.water;
    crate::config::save_config(&config)
}

/// What we set for that user, so a freshly opened strip shows the truth rather
/// than a mirror that a reconnect has quietly invalidated.
#[tauri::command]
pub async fn get_user_fx(
    state: State<'_, AppState>,
    user_id: u32,
) -> Result<(String, u8, u8, u8), String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let map = connection.user_fx.lock().map_err(|e| e.to_string())?;
    Ok(match map.get(&user_id) {
        Some(l) => (l.effect.id().to_string(), l.muffle, l.reverb, l.water),
        None => ("none".into(), 0, 0, 0),
    })
}

/// Every source's current level, keyed by user id, for the mixer's meters.
///
/// One call rather than one per strip, so the poll cost does not grow with the
/// room. Levels are pre-fader on purpose — a post-fader meter reads zero for
/// exactly the muted person you opened the mixer to find.
#[tauri::command]
pub async fn get_source_levels(state: State<'_, AppState>) -> Result<HashMap<u32, f32>, String> {
    let conns = state.connections.read().await;
    let connection = voice(&state, &conns)?;
    let levels = connection.source_levels.lock().map_err(|e| e.to_string())?;
    Ok(levels.clone())
}

/// `ServerMessage::VoiceLossSummary`.
pub(super) fn on_voice_loss_summary(
    cx: &ConnCtx,
    uplink_permille: u16,
    listeners: u32,
    lossy_listeners: u32,
    worst_downlink_permille: u16,
) {
    let voice_quality: &VoiceQuality = &cx.voice_quality;
    // Our voice's last second as the relay saw it: burst protection on while a
    // path is lossy, and the uplink figure (protocol 27)
    let report = l4f_audio::encoder::LossReport {
        uplink_permille: uplink_permille.min(1000),
        listeners,
        lossy_listeners: lossy_listeners.min(listeners),
        worst_downlink_permille: worst_downlink_permille.min(1000),
    };
    voice_quality.on_summary(report, screenshare::epoch_ms());
}
