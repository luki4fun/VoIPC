//! The relay's count of each talker's voice loss (protocol 27, 1.15.0).
//!
//! Once a second, to every talker on air, one `VoiceLossSummary`: of its voice packets in
//! that second, how many per thousand never reached the relay, how many people it sent
//! them to, and how many of those lose voice on the way from the relay. The talker's app
//! switches its burst protection (DRED) on and off by it, and shows the uplink figure.
//!
//! Everything here comes from what the relay handles anyway, and nothing from audio, which
//! it cannot read: the cleartext sequence number in each voice packet's header (gaps are
//! packets lost on the way in), its own queue toward each listener (packets it dropped),
//! and each listener's QUIC path statistics (packets lost on the way out, voice or not; a
//! listener on the TCP fallback loses none there). What a talker learns is counts about its
//! listeners' links, never whose.
//!
//! Where the work is: one counter update in the voice packet's existing session lookup,
//! a lookup more only when a listener's queue was full, and once a second, per talker on
//! air, a pass over the other members of its channel. In a routed channel that is every
//! member, not only those the routing table lets hear the talker: the member list is
//! public, who is within a talker's range is not (review F1, 1.15.0).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};

use voipc_protocol::messages::ServerMessage;
use voipc_protocol::types::{SessionId, UserId};
use voipc_protocol::voice::VOICE_LOSSY_PERMILLE;

use crate::state::ServerState;

/// A jump in a talker's sequence further than this (5 s of voice) is a counter that
/// restarted, not loss.
const MAX_GAP: u32 = 250;
/// A packet this far behind the next expected one still arrives late: it was counted
/// missing, and is not.
const REORDER: u32 = 64;

/// What the relay counts of one session's voice.
#[derive(Default)]
pub struct VoiceLink {
    /// As a talker: the voice sequence expected next.
    next: Option<u32>,
    /// As a talker, this second: voice packets that arrived, and sequence numbers that
    /// did not.
    received: u32,
    missing: u32,
    /// As a talker, this second: listeners whose queue here was full for some of its
    /// voice, and for how many packets. Filled only when that happens.
    queue_drops: HashMap<UserId, u32>,
    /// As a listener: its connection's QUIC path, read once a second while somebody it
    /// hears is on air. None over the TCP fallback.
    path: Option<PathProbe>,
}

/// A listener's QUIC path statistics, and where the last reading left them.
pub struct PathProbe {
    connection: wtransport::quinn::Connection,
    lost: u64,
    sent: u64,
}

impl PathProbe {
    pub fn new(connection: wtransport::quinn::Connection) -> Self {
        let path = connection.stats().path;
        Self {
            lost: path.lost_packets,
            sent: path.sent_packets,
            connection,
        }
    }

    /// Of the packets sent since the last reading, how many per thousand were lost.
    fn read(&mut self) -> u16 {
        let path = self.connection.stats().path;
        let lost = path.lost_packets.saturating_sub(self.lost);
        let sent = path.sent_packets.saturating_sub(self.sent);
        (self.lost, self.sent) = (path.lost_packets, path.sent_packets);
        permille(lost, sent)
    }
}

fn permille(part: u64, whole: u64) -> u16 {
    part.saturating_mul(1000)
        .checked_div(whole)
        .map_or(0, |p| p.min(1000) as u16)
}

/// One talker's second.
pub struct Window {
    pub received: u32,
    pub missing: u32,
    pub queue_drops: HashMap<UserId, u32>,
}

impl Window {
    pub fn uplink_permille(&self) -> u16 {
        permille(
            self.missing as u64,
            self.received as u64 + self.missing as u64,
        )
    }

    /// Of this talker's packets, how many per thousand `listener`'s queue here dropped.
    fn queue_permille(&self, listener: UserId) -> u16 {
        let dropped = self.queue_drops.get(&listener).copied().unwrap_or(0);
        permille(dropped as u64, self.received as u64)
    }
}

impl VoiceLink {
    /// A voice packet with this sequence arrived from this talker. Whether it is the first
    /// one this second (the talker is on air again).
    pub fn arrived(&mut self, sequence: u32) -> bool {
        let first = self.received == 0;
        match self.next {
            Some(next) if sequence.wrapping_sub(next) <= MAX_GAP => {
                self.missing = self.missing.saturating_add(sequence.wrapping_sub(next));
                self.next = Some(sequence.wrapping_add(1));
            }
            // Late: counted missing when its successor came (maybe last second)
            Some(next) if next.wrapping_sub(sequence) <= REORDER => {
                self.missing = self.missing.saturating_sub(1);
            }
            _ => self.next = Some(sequence.wrapping_add(1)),
        }
        self.received = self.received.saturating_add(1);
        first
    }

    /// The session moved to another channel: its next voice starts a new count. Frames its
    /// app numbered while it had no media key for the new channel yet never reach the relay,
    /// and are not uplink loss (review F2, 1.15.0).
    pub fn new_channel(&mut self) {
        self.next = None;
    }

    /// The queues of these listeners were full for one of this talker's packets.
    pub fn dropped_for(&mut self, listeners: &[UserId]) {
        for &l in listeners {
            *self.queue_drops.entry(l).or_default() += 1;
        }
    }

    /// The second that ended, and a fresh one; None when nothing arrived in it.
    pub fn take(&mut self) -> Option<Window> {
        if self.received == 0 {
            return None;
        }
        let w = Window {
            received: self.received,
            missing: self.missing,
            queue_drops: std::mem::take(&mut self.queue_drops),
        };
        self.received = 0;
        self.missing = 0;
        Some(w)
    }

    /// This listener's connection: read its path statistics from now on.
    pub fn watch_path(&mut self, probe: PathProbe) {
        self.path = Some(probe);
    }

    /// This listener's path loss since it was last read, per thousand (0 with no probe).
    fn path_permille(&mut self) -> u16 {
        self.path.as_mut().map_or(0, PathProbe::read)
    }
}

/// The talkers who sent voice this second.
#[derive(Default)]
pub struct OnAir(Mutex<HashSet<SessionId>>);

impl OnAir {
    pub fn add(&self, talker: SessionId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(talker);
    }

    fn take(&self) -> HashSet<SessionId> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// What the summary says, from one talker's second and its listeners' downlinks (per
/// thousand each).
pub fn summary(window: &Window, downlinks: &[u16]) -> ServerMessage {
    ServerMessage::VoiceLossSummary {
        uplink_permille: window.uplink_permille(),
        listeners: downlinks.len() as u32,
        lossy_listeners: downlinks
            .iter()
            .filter(|&&d| d >= VOICE_LOSSY_PERMILLE)
            .count() as u32,
        worst_downlink_permille: downlinks.iter().copied().max().unwrap_or(0),
    }
}

/// Once a second: a summary to each talker that was on air in the second that ended.
pub async fn tick(state: &ServerState) {
    let talkers = state.voice_on_air.take();
    if talkers.is_empty() {
        return;
    }
    // A listener's path is read once per tick, however many talkers it hears
    let mut paths: HashMap<UserId, u16> = HashMap::new();
    for talker in talkers {
        let Some((window, channel_id, speaker, heard, tx)) =
            state.sessions.get_mut(&talker).map(|mut s| {
                let heard = !(s.listen_only.contains(&s.channel_id) || s.silence.voice());
                (
                    s.voice_link.take(),
                    s.channel_id,
                    s.user_id,
                    heard,
                    s.control_tx.clone(),
                )
            })
        else {
            continue;
        };
        let Some(window) = window else { continue };
        if channel_id == 0 || !heard {
            continue;
        }
        // Every other member of the channel, also where a routing table picks who is sent
        // the voice: counting only those would tell the talker who is within its range
        let listeners: Vec<UserId> = {
            let channels = state.channels.read().await;
            let Some(channel) = channels.get(&channel_id) else {
                continue;
            };
            channel
                .members
                .iter()
                .copied()
                .filter(|&m| m != speaker)
                .collect()
        };
        let downlinks: Vec<u16> = listeners
            .iter()
            .map(|&l| {
                let path = *paths.entry(l).or_insert_with(|| {
                    state
                        .sessions
                        .get_mut(&l)
                        .map_or(0, |mut s| s.voice_link.path_permille())
                });
                path.saturating_add(window.queue_permille(l)).min(1000)
            })
            .collect();
        let _ = voipc_relay_control::send_msg(&tx, &summary(&window, &downlinks));
    }
}

#[cfg(test)]
mod tests;
