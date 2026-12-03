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
        let _ = crate::session::send_msg(&tx, &summary(&window, &downlinks));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::*;
    use bytes::Bytes;
    use tokio::time::Instant;
    use voipc_protocol::voice::VoicePacket;

    fn voice(session: SessionId, sequence: u32) -> Bytes {
        Bytes::from(VoicePacket::encrypted_voice(session, sequence, 1, 1, vec![9; 216]).to_bytes())
    }

    /// The summaries in a control queue: (uplink, listeners, lossy, worst).
    async fn summaries(rx: &mut crate::control::ControlRx) -> Vec<(u16, u32, u32, u16)> {
        let mut out = Vec::new();
        while let Ok(Some(frame)) =
            tokio::time::timeout(std::time::Duration::from_millis(20), rx.recv()).await
        {
            let mut buf = bytes::BytesMut::from(&frame[..]);
            let payload = voipc_protocol::codec::try_decode_frame(&mut buf)
                .unwrap()
                .unwrap();
            match voipc_protocol::codec::decode_server_msg(&payload).unwrap() {
                ServerMessage::VoiceLossSummary {
                    uplink_permille,
                    listeners,
                    lossy_listeners,
                    worst_downlink_permille,
                } => out.push((
                    uplink_permille,
                    listeners,
                    lossy_listeners,
                    worst_downlink_permille,
                )),
                other => panic!("not a voice-loss summary: {other:?}"),
            }
        }
        out
    }

    /// End to end on the relay: a talker's voice with a gap in its sequence reaches two
    /// listeners, one of whose queues is full; the tick tells the talker its uplink loss
    /// and that one listener lost voice here, and tells nobody else anything. A second
    /// without voice sends nothing.
    #[tokio::test]
    async fn the_tick_tells_a_talker_on_air_its_voices_loss() {
        let state = make_state();
        let (alice, alice_sid, _alice_media) = add_user_with_media(&state, "alice");
        let (bob, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        let (carol, carol_sid, _carol_media) = add_user_with_media(&state, "carol");
        put_in_channel(
            &state,
            5,
            &[(alice, alice_sid), (bob, bob_sid), (carol, carol_sid)],
        )
        .await;
        let (tx, mut alice_rx) = crate::control::control_queue(Default::default());
        state.sessions.get_mut(&alice_sid).unwrap().control_tx = tx;
        let (tx, mut bob_rx) = crate::control::control_queue(Default::default());
        state.sessions.get_mut(&bob_sid).unwrap().control_tx = tx;

        // 50 sequence numbers, 47 arrive: 6 % uplink loss. Carol's queue (16) fills up
        let sent: Vec<u32> = (0..50).filter(|s| ![10, 11, 30].contains(s)).collect();
        for &s in &sent {
            crate::media::handle_packet(alice_sid, voice(alice_sid, s), &state).await;
            while bob_media.try_recv().is_ok() {}
        }
        tick(&state).await;
        // Carol got 16 of 47 before her queue was full: 31 dropped of 47 = 659 per thousand
        assert_eq!(summaries(&mut alice_rx).await, [(60, 2, 1, 659)]);
        assert!(summaries(&mut bob_rx).await.is_empty());
        // Nobody talked since: no summary
        tick(&state).await;
        assert!(summaries(&mut alice_rx).await.is_empty());
    }

    /// In a routed channel the summary counts every other member, not only those the game
    /// server's table lets hear the talker: a talker never learns who is within its range,
    /// silent players included (review F1).
    #[tokio::test]
    async fn a_routed_channels_summary_does_not_tell_who_is_in_range() {
        let state = make_state();
        let (alice, alice_sid, _alice_media) = add_user_with_media(&state, "alice");
        let (bob, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        let (carol, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
        put_in_channel(
            &state,
            5,
            &[(alice, alice_sid), (bob, bob_sid), (carol, carol_sid)],
        )
        .await;
        state
            .channels
            .write()
            .await
            .get_mut(&5)
            .unwrap()
            .info
            .routed = true;
        // Only bob is within alice's range
        let mut hear = HashMap::new();
        hear.insert(bob, [alice].into_iter().collect());
        state
            .routing
            .set_routes(
                5,
                crate::routing::Routes {
                    epoch: 1,
                    boot: "boot-a".into(),
                    ttl: std::time::Duration::from_secs(3),
                    hear,
                },
                Instant::now(),
            )
            .unwrap();
        let (tx, mut alice_rx) = crate::control::control_queue(Default::default());
        state.sessions.get_mut(&alice_sid).unwrap().control_tx = tx;

        for s in 0..10 {
            crate::media::handle_packet(alice_sid, voice(alice_sid, s), &state).await;
        }
        assert!(
            bob_media.try_recv().is_ok(),
            "the routed listener heard nothing"
        );
        assert!(
            carol_media.try_recv().is_err(),
            "an unrouted member heard alice"
        );
        tick(&state).await;
        assert_eq!(summaries(&mut alice_rx).await, [(0, 2, 0, 0)]);
    }

    fn window(link: &mut VoiceLink) -> Window {
        link.take().expect("voice this second")
    }

    #[test]
    fn gaps_in_the_sequence_are_uplink_loss() {
        let mut link = VoiceLink::default();
        assert!(link.arrived(100));
        assert!(!link.arrived(101));
        // 102 and 103 lost, 105 lost, 107 comes before 106
        for s in [104, 106, 108, 107, 109] {
            link.arrived(s);
        }
        let w = window(&mut link);
        assert_eq!((w.received, w.missing), (7, 3));
        assert_eq!(w.uplink_permille(), 300);
        // A fresh second, and the talker is on air again with its next packet
        assert!(link.take().is_none());
        assert!(link.arrived(110));
        assert_eq!(window(&mut link).uplink_permille(), 0);
    }

    #[test]
    fn a_new_channel_starts_a_new_count() {
        let mut link = VoiceLink::default();
        for s in 0..10 {
            link.arrived(s);
        }
        // Moved: 15 frames numbered without the new channel's key, never sent
        link.new_channel();
        for s in 25..30 {
            link.arrived(s);
        }
        let w = window(&mut link);
        assert_eq!((w.received, w.missing), (15, 0));
    }

    #[test]
    fn a_late_packet_from_the_second_before_is_not_lost() {
        let mut link = VoiceLink::default();
        link.arrived(1);
        link.arrived(3);
        assert_eq!(window(&mut link).missing, 1);
        link.arrived(2);
        link.arrived(4);
        assert_eq!(window(&mut link).missing, 0);
    }

    #[test]
    fn a_restarted_counter_is_not_loss() {
        let mut link = VoiceLink::default();
        link.arrived(5_000);
        link.arrived(7);
        link.arrived(8);
        link.arrived(u32::MAX);
        link.arrived(0);
        let w = window(&mut link);
        assert_eq!((w.received, w.missing), (5, 0));
    }

    #[test]
    fn the_summary_counts_listeners_not_names() {
        let mut link = VoiceLink::default();
        for s in 0..50 {
            link.arrived(s);
        }
        link.dropped_for(&[7]);
        link.dropped_for(&[7, 9]);
        let w = window(&mut link);
        assert_eq!(w.queue_permille(7), 40);
        assert_eq!(w.queue_permille(9), 20);
        assert_eq!(w.queue_permille(8), 0);
        let counts = |m: ServerMessage| match m {
            ServerMessage::VoiceLossSummary {
                uplink_permille,
                listeners,
                lossy_listeners,
                worst_downlink_permille,
            } => (
                uplink_permille,
                listeners,
                lossy_listeners,
                worst_downlink_permille,
            ),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            counts(summary(&w, &[0, 40, 20, 29, 30, 500])),
            (0, 6, 3, 500)
        );
        // Nobody to hear it: nothing lossy, nothing worst
        assert_eq!(counts(summary(&w, &[])), (0, 0, 0, 0));
    }
}
