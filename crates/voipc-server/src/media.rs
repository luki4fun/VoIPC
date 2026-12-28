//! Media relay (SFU). Voice, screen-share video, screen audio and camera packets
//! arrive on a session's QUIC connection (datagrams or per-frame streams)
//! and are fanned out to the right peers through their `media_tx` queues.
//! Only the packet header is parsed — payloads are end-to-end encrypted and
//! relayed verbatim, with no per-packet payload allocation on the hot path.

use std::sync::atomic::Ordering;

use bytes::Bytes;
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};

use voipc_protocol::types::{ChannelId, ProximityMode, SessionId, UserId};
use voipc_protocol::video::VideoPacketType;
use voipc_protocol::voice::{VoicePacketType, POSITION_PACKET_SIZE, VOICE_HEADER_SIZE};

use crate::state::ServerState;

mod budget;
use self::budget::Spent;
pub use self::budget::{FrameBudget, ShareBudget, SHARE_TOP_KBPS};

/// Largest media packet accepted (video fragments are at most 1280 bytes).
pub const MAX_PACKET_SIZE: usize = 1500;

/// Relay one media packet received from `session_id`'s connection.
pub async fn handle_packet(session_id: SessionId, data: Bytes, state: &ServerState) {
    // At least a media header, at most one packet.
    if !(VOICE_HEADER_SIZE..=MAX_PACKET_SIZE).contains(&data.len()) {
        return;
    }

    // Only the session's own id may appear in the header: receivers key
    // jitter buffers, speaking state and AES-GCM nonces by it, so a foreign
    // id would let one client inject into another's stream.
    let claimed = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
    if claimed != session_id {
        debug!(
            session_id,
            claimed, "dropping media packet with foreign session id"
        );
        return;
    }

    // Only encrypted media is relayed. Plaintext voice/video types exist
    // in the wire format but no keyed client ever sends them — accepting
    // them here would let anyone inject audio into a channel.
    match data[0] {
        // Voice control + encrypted voice (EOT 0x02, Ping 0x03, encrypted 0x05)
        // and encrypted position beacons (0x06, proximity channels only).
        // Pong (0x04) is server→client only; a relayed one would spoof RTT
        // on every receiver.
        0x02 | 0x03 | 0x05 | 0x06 => handle_voice_packet(session_id, data, state).await,
        // Encrypted video fragments (0x13, 0x14) + encrypted screen audio (0x15)
        0x13..=0x15 => handle_video_packet(session_id, data, state).await,
        // Encrypted camera fragments (0x16, 0x17; protocol 28)
        0x16 | 0x17 => handle_camera_packet(session_id, data, state),
        // The rest, the types kept for droppable frames (0x18-0x1B) included
        other => debug!(session_id, "dropping media packet type: 0x{other:02x}"),
    }
}

/// Voice: forward to all channel members except the sender; answer pings.
/// Position beacons (0x06) travel the same path but on their own budget and
/// only inside proximity channels.
async fn handle_voice_packet(session_id: SessionId, data: Bytes, state: &ServerState) {
    let is_position = data[0] == VoicePacketType::Position as u8;

    // Positions are a fixed size; anything else claiming to be one is junk.
    if is_position && data.len() != POSITION_PACKET_SIZE {
        debug!(
            session_id,
            len = data.len(),
            "dropping malformed position packet"
        );
        return;
    }

    let is_voice = data[0] == VoicePacketType::EncryptedOpusVoice as u8;
    let (allowed, on_air) = state
        .sessions
        .get_mut(&session_id)
        .map(|mut s| {
            if is_position {
                (s.position_rate.try_consume(), false)
            } else {
                // The talker's uplink, counted from the cleartext sequence (protocol 27)
                let sequence = u32::from_be_bytes([data[5], data[6], data[7], data[8]]);
                let on_air = is_voice && s.voice_link.arrived(sequence);
                (s.voice_rate.try_consume(), on_air)
            }
        })
        .unwrap_or((false, false));
    if on_air {
        state.voice_on_air.add(session_id);
    }
    if !allowed {
        trace!(session_id, "voice rate limit exceeded, dropping packet");
        return;
    }

    // Ping — echo back as a Pong, keeping the sequence (the client uses it
    // as a timestamp for RTT measurement)
    if data[0] == VoicePacketType::Ping as u8 {
        let mut pong = data[..VOICE_HEADER_SIZE].to_vec();
        pong[0] = VoicePacketType::Pong as u8;
        if let Some(tx) = state.sessions.get(&session_id).map(|s| s.media_tx.clone()) {
            let _ = tx.try_send(Bytes::from(pong));
        }
        return;
    }

    // One lookup for all three: this runs per voice packet per speaker.
    let (channel_id, speaker_uid, not_heard) = match state.sessions.get(&session_id) {
        Some(session) => (
            session.channel_id,
            session.user_id,
            session.listen_only.contains(&session.channel_id) || session.silence.voice(),
        ),
        None => {
            warn!(session_id, "voice forward: session not found in state");
            return;
        }
    };
    // The gate names who speaks here, and they are told they are not one
    // (`ListenOnly`), or they are held (`Restrictions`). A position is no speech:
    // proximity still places them.
    if not_heard && !is_position {
        trace!(session_id, "voice forward: dropping (listen only or held)");
        return;
    }

    // Voice is disabled in the General channel (channel 0)
    if channel_id == 0 {
        debug!(session_id, "voice forward: dropping (General channel)");
        return;
    }

    // Collect recipients under the channels read lock, send after releasing
    // it — the lock is write-preferring, so a join/leave must never wait
    // behind voice fan-out.
    let member_txs: Vec<(UserId, mpsc::Sender<Bytes>)> = {
        let channels = state.channels.read().await;
        let Some(channel) = channels.get(&channel_id) else {
            warn!(session_id, channel_id, "voice forward: channel not found");
            return;
        };
        // Positions only exist in proximity channels. The kill switch already
        // forced every channel's mode to Off, so this covers it too.
        if is_position && channel.info.proximity == ProximityMode::Off {
            return;
        }
        // One `now` for the whole fan-out, so a routing table cannot expire
        // halfway through one packet.
        let now = tokio::time::Instant::now();
        channel
            .members
            .iter()
            .filter(|&&m| hears(state, channel, channel_id, m, session_id, speaker_uid, now))
            .filter_map(|&m| Some((m, state.sessions.get(&m)?.media_tx.clone())))
            .collect()
    };

    let mut full = Vec::new();
    for (member, tx) in member_txs {
        // A full queue drops the packet, as UDP would.
        if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(data.clone()) {
            if is_voice {
                full.push(member);
            }
        }
    }
    // Voice lost on its way out, for the talker's summary (protocol 27)
    if !full.is_empty() {
        if let Some(mut s) = state.sessions.get_mut(&session_id) {
            s.voice_link.dropped_for(&full);
        }
    }
}

/// Whether `member` of `channel` is sent the voice of `speaker` (session
/// `speaker_session`): everybody else in the channel, and in a routed channel
/// only those the routing table says should hear this speaker, which is
/// exactly what it did before routing existed for every other channel. The
/// fan-out picks by this; the relay's loss summary (`voice_loss`) does not, so a talker
/// never learns who is within its range.
pub(crate) fn hears(
    state: &ServerState,
    channel: &crate::state::Channel,
    channel_id: ChannelId,
    member: UserId,
    speaker_session: SessionId,
    speaker: UserId,
    now: tokio::time::Instant,
) -> bool {
    // A user's session id is their user id
    member != speaker_session
        && (!channel.info.routed
            || state
                .routing
                .may_hear(channel_id, member, member, speaker, now))
}

/// Video / screen audio: forward ONLY to viewers of this sharer.
///
/// Through the share's `Fan`, with no `channels` lock: the fan-out list is the two `Arc`s
/// cloned under the map's shard guard, which is dropped before anything is sent.
///
/// A video packet the relay drops itself (over the sender's budget, or a viewer's queue full)
/// breaks its frame, and on a still screen nothing may follow to show a viewer the gap: the
/// relay asks the sharer for the keyframe that ends it, within the share's keyframe budget, as
/// `pump_media_out` does for its admission drops. Over the budget, once a frame: the rest of
/// that frame is dropped with it (`ShareBudget`). For a viewer's full queue that is the
/// viewer's ask, within its own gap too (`video_link`).
async fn handle_video_packet(session_id: SessionId, data: Bytes, state: &ServerState) {
    let video = data[0] != VideoPacketType::EncryptedScreenShareAudio as u8;
    let spend = || {
        state
            .sessions
            .get_mut(&session_id)
            .map_or(Spent::Rest, |mut s| s.share_budget.spend(&data))
    };
    let mut spent = spend();
    // More than the picture it announced takes: counted as a larger one, if there is room
    if spent == Spent::Refused && state.raise_share(session_id).await {
        spent = spend();
    }
    match spent {
        Spent::Pass => {}
        Spent::Refused => {
            trace!(
                session_id,
                "video over its budget, dropping the rest of its frame"
            );
            state
                .video_drops
                .count(session_id, crate::video_drops::Why::Budget, 1);
            state.relay_keyframe_request(session_id);
            return;
        }
        Spent::Rest | Spent::Malformed => return,
    }

    let (sharer_user_id, channel_id) = match state.sessions.get(&session_id) {
        Some(session) => (session.user_id, session.channel_id),
        None => return,
    };

    if channel_id == 0 {
        return;
    }

    let Some((local, feeds)) = state.share_fans.get(&sharer_user_id).and_then(|fan| {
        (fan.channel_id == channel_id).then(|| {
            if video {
                fan.last_packet_ms
                    .store(state.uptime_ms(), Ordering::Relaxed);
            }
            (fan.local.clone(), fan.feeds.clone())
        })
    }) else {
        return;
    };
    // A full queue drops the packet, as UDP would.
    let full = |tx: &mpsc::Sender<Bytes>| {
        matches!(
            tx.try_send(data.clone()),
            Err(mpsc::error::TrySendError::Full(_))
        )
    };
    let mut fed_dropped = false;
    for (viewer, tx) in local.iter() {
        // A viewer's own queue: its drop, and its keyframe within its gap (`video_link`)
        if full(tx) && video {
            let frame = crate::video_admission::frame_id(&data);
            state.video_dropped_for(*viewer, session_id, frame);
        }
    }
    for tx in feeds.iter() {
        fed_dropped |= full(tx);
    }
    if fed_dropped && video {
        let frame = crate::video_admission::frame_id(&data);
        state.feed_overflowed(sharer_user_id, session_id, frame);
        state.relay_keyframe_request(session_id);
    }
}

/// Camera: forward ONLY to the viewers of this sender's camera, through its `Fan`, as a
/// share's video, on the sender's camera budget (`FrameBudget::camera`), never its share's.
/// A packet the relay drops itself breaks its frame: over the budget, the camera's sender is
/// asked for the keyframe that ends it (within the camera's own keyframe budget); a viewer's
/// full queue, as that viewer's ask, within its gap for that camera.
fn handle_camera_packet(session_id: SessionId, data: Bytes, state: &ServerState) {
    let spent = state
        .sessions
        .get_mut(&session_id)
        .map_or(Spent::Rest, |mut s| s.camera_budget.spend(&data));
    match spent {
        Spent::Pass => {}
        Spent::Refused => {
            trace!(
                session_id,
                "camera over its budget, dropping the rest of its frame"
            );
            state.video_drops.count(
                crate::video_stream::Stream::camera(session_id),
                crate::video_drops::Why::Budget,
                1,
            );
            state.relay_camera_keyframe_request(session_id);
            return;
        }
        Spent::Rest | Spent::Malformed => return,
    }
    // A user's session id is their user id; the fan says where its camera is on, and a
    // packet goes out only while its sender is still there (a move ends it right after)
    let Some(channel_id) = state.sessions.get(&session_id).map(|s| s.channel_id) else {
        return;
    };
    let Some(local) = state
        .camera_fans
        .get(&session_id)
        .and_then(|fan| (fan.channel_id == channel_id).then(|| fan.local.clone()))
    else {
        return;
    };
    for (viewer, tx) in local.iter() {
        // A full queue drops the packet, as UDP would: the viewer's drop
        if let Err(mpsc::error::TrySendError::Full(_)) = tx.try_send(data.clone()) {
            let frame = crate::video_admission::frame_id(&data);
            state.camera_dropped_for(*viewer, session_id, frame);
        }
    }
}

#[cfg(test)]
mod tests;
