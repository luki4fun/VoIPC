//! Media relay (SFU). Voice, screen-share video and screen audio packets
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
async fn handle_video_packet(session_id: SessionId, data: Bytes, state: &ServerState) {
    let allowed = state.spend(session_id, |s| &mut s.video_rate);
    if !allowed {
        trace!(session_id, "video rate limit exceeded, dropping packet");
        return;
    }

    let (sharer_user_id, channel_id) = match state.sessions.get(&session_id) {
        Some(session) => (session.user_id, session.channel_id),
        None => return,
    };

    if channel_id == 0 {
        return;
    }

    let video = data[0] != VideoPacketType::EncryptedScreenShareAudio as u8;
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
    for tx in local.iter().chain(feeds.iter()) {
        // A full queue drops the packet, as UDP would.
        let _ = tx.try_send(data.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::test_support::*;
    use voipc_protocol::types::VideoCodec;
    use voipc_protocol::video::VideoPacket;
    use voipc_protocol::voice::{VoicePacket, ENCRYPTED_VOICE_HEADER_SIZE};

    fn encrypted_voice(session_id: u32) -> Bytes {
        Bytes::from(VoicePacket::encrypted_voice(session_id, 1, 1, 0x5EED, vec![9; 40]).to_bytes())
    }

    #[tokio::test]
    async fn ping_is_answered_with_pong_to_sender_only() {
        let state = make_state();
        let (_, alice_sid, mut alice_media) = add_user_with_media(&state, "alice");
        let (_, _bob_sid, mut bob_media) = add_user_with_media(&state, "bob");

        handle_packet(
            alice_sid,
            Bytes::from(VoicePacket::ping(alice_sid, 77).to_bytes()),
            &state,
        )
        .await;

        let pong = VoicePacket::from_bytes(&alice_media.try_recv().unwrap()).unwrap();
        assert_eq!(pong.packet_type, VoicePacketType::Pong);
        assert_eq!(pong.sequence, 77);
        assert!(bob_media.try_recv().is_err());
    }

    #[tokio::test]
    async fn voice_reaches_channel_members_but_not_sender_or_outsiders() {
        let state = make_state();
        let (alice_uid, alice_sid, mut alice_media) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        let (_, _carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;

        let packet = encrypted_voice(alice_sid);
        handle_packet(alice_sid, packet.clone(), &state).await;

        assert_eq!(bob_media.try_recv().unwrap(), packet);
        assert!(alice_media.try_recv().is_err());
        assert!(carol_media.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_listen_only_member_is_not_heard() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
        state
            .sessions
            .get_mut(&alice_sid)
            .unwrap()
            .listen_only
            .insert(5);
        handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
        assert!(
            bob_media.try_recv().is_err(),
            "the gate's listener is dropped"
        );
        // ... in that channel only
        state
            .sessions
            .get_mut(&alice_sid)
            .unwrap()
            .listen_only
            .remove(&5);
        let packet = encrypted_voice(alice_sid);
        handle_packet(alice_sid, packet.clone(), &state).await;
        assert_eq!(bob_media.try_recv().unwrap(), packet);
    }

    #[tokio::test]
    async fn voice_is_dropped_in_general() {
        let state = make_state();
        let (_, alice_sid, _) = add_user_with_media(&state, "alice");
        let (_, _bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        // Both sit in channel 0 by default
        handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
        assert!(bob_media.try_recv().is_err());
    }

    #[tokio::test]
    async fn foreign_session_id_and_plaintext_are_dropped() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;

        // Alice claims bob's session id in the header
        handle_packet(alice_sid, encrypted_voice(bob_sid), &state).await;
        // Plaintext voice (0x01) is never relayed
        handle_packet(
            alice_sid,
            Bytes::from(VoicePacket::voice(alice_sid, 1, vec![1; 40]).to_bytes()),
            &state,
        )
        .await;
        // Too short / too long
        handle_packet(alice_sid, Bytes::from_static(&[0x05, 0, 0, 0, 1]), &state).await;
        handle_packet(
            alice_sid,
            Bytes::from(vec![0x05; MAX_PACKET_SIZE + 1]),
            &state,
        )
        .await;

        assert!(bob_media.try_recv().is_err());
    }

    fn position_packet(session_id: u32) -> Bytes {
        let payload = vec![0u8; POSITION_PACKET_SIZE - ENCRYPTED_VOICE_HEADER_SIZE];
        Bytes::from(VoicePacket::position(session_id, 1, 1, 0x5EED, payload).to_bytes())
    }

    async fn set_proximity(state: &ServerState, channel_id: u32, mode: ProximityMode) {
        state
            .channels
            .write()
            .await
            .get_mut(&channel_id)
            .unwrap()
            .info
            .proximity = mode;
    }

    #[tokio::test]
    async fn position_is_relayed_only_in_proximity_channels() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;

        // Off (the default): dropped
        handle_packet(alice_sid, position_packet(alice_sid), &state).await;
        assert!(bob_media.try_recv().is_err());

        // 2d: relayed verbatim
        set_proximity(&state, 5, ProximityMode::TwoD).await;
        let packet = position_packet(alice_sid);
        handle_packet(alice_sid, packet.clone(), &state).await;
        assert_eq!(bob_media.try_recv().unwrap(), packet);
    }

    #[tokio::test]
    async fn malformed_position_is_dropped() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
        set_proximity(&state, 5, ProximityMode::ThreeD).await;

        let oversized =
            Bytes::from(VoicePacket::position(alice_sid, 1, 1, 0x5EED, vec![0u8; 99]).to_bytes());
        handle_packet(alice_sid, oversized, &state).await;
        assert!(bob_media.try_recv().is_err());
    }

    #[tokio::test]
    async fn position_has_its_own_rate_budget() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
        set_proximity(&state, 5, ProximityMode::TwoD).await;

        // Burst past the position limiter (12)
        for _ in 0..30 {
            handle_packet(alice_sid, position_packet(alice_sid), &state).await;
        }
        let relayed = std::iter::from_fn(|| bob_media.try_recv().ok()).count();
        assert!(relayed <= 13, "position limiter let {relayed} through");

        // Voice still has its own budget
        handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
        assert!(bob_media.try_recv().is_ok());
    }

    async fn set_routed(state: &ServerState, channel_id: u32, routed: bool) {
        state
            .channels
            .write()
            .await
            .get_mut(&channel_id)
            .unwrap()
            .info
            .routed = routed;
    }

    #[tokio::test]
    async fn an_unrouted_channel_forwards_to_everyone_whatever_anyone_asked_for() {
        // Routing is opt-in per channel. In every other channel the relay must
        // behave exactly as it did before it existed — including for a client
        // that sent a filter anyway.
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
        state.routing.set_filter(bob_sid, Some(vec![]));

        let packet = encrypted_voice(alice_sid);
        handle_packet(alice_sid, packet.clone(), &state).await;
        assert_eq!(bob_media.try_recv().unwrap(), packet);
    }

    #[tokio::test]
    async fn a_routed_channel_forwards_only_what_the_listener_asked_for() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        let (carol_uid, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
        put_in_channel(
            &state,
            5,
            &[
                (alice_uid, alice_sid),
                (bob_uid, bob_sid),
                (carol_uid, carol_sid),
            ],
        )
        .await;
        set_routed(&state, 5, true).await;

        // Bob wants alice; carol wants nobody
        state.routing.set_filter(bob_sid, Some(vec![alice_uid]));
        state.routing.set_filter(carol_sid, Some(vec![]));
        handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
        assert!(bob_media.try_recv().is_ok());
        assert!(
            carol_media.try_recv().is_err(),
            "carol was sent a voice she culled"
        );

        // Clearing the filter puts the whole channel back
        state.routing.set_filter(carol_sid, None);
        handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
        assert!(carol_media.try_recv().is_ok());
    }

    #[tokio::test]
    async fn a_game_servers_table_beats_the_client_and_fails_closed_both_ways() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        let (carol_uid, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
        put_in_channel(
            &state,
            5,
            &[
                (alice_uid, alice_sid),
                (bob_uid, bob_sid),
                (carol_uid, carol_sid),
            ],
        )
        .await;
        set_routed(&state, 5, true).await;

        // A patched client asking for everybody gains nothing: the table wins,
        // and carol — whom the game server did not list at all — hears nobody.
        state.routing.set_filter(bob_sid, None);
        state.routing.set_filter(carol_sid, None);
        let mut hear = std::collections::HashMap::new();
        hear.insert(bob_uid, [alice_uid].into_iter().collect());
        hear.insert(alice_uid, [bob_uid].into_iter().collect());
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
                tokio::time::Instant::now(),
            )
            .unwrap();

        handle_packet(alice_sid, encrypted_voice(alice_sid), &state).await;
        assert!(
            bob_media.try_recv().is_ok(),
            "a listed pair could not hear each other"
        );
        assert!(
            carol_media.try_recv().is_err(),
            "an unlisted listener heard a voice"
        );

        // And an unlisted *speaker* is heard by nobody either
        handle_packet(carol_sid, encrypted_voice(carol_sid), &state).await;
        assert!(
            bob_media.try_recv().is_err(),
            "an unlisted speaker was forwarded"
        );
    }

    #[tokio::test]
    async fn position_beacons_follow_the_same_rule_as_voice() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        put_in_channel(&state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
        set_proximity(&state, 5, ProximityMode::ThreeD).await;
        set_routed(&state, 5, true).await;
        state.routing.set_filter(bob_sid, Some(vec![]));

        handle_packet(alice_sid, position_packet(alice_sid), &state).await;
        assert!(
            bob_media.try_recv().is_err(),
            "a position reached somebody whose voice does not"
        );
    }

    #[tokio::test]
    async fn video_goes_to_viewers_only() {
        let state = make_state();
        let (alice_uid, alice_sid, _) = add_user_with_media(&state, "alice");
        let (bob_uid, bob_sid, mut bob_media) = add_user_with_media(&state, "bob");
        let (carol_uid, carol_sid, mut carol_media) = add_user_with_media(&state, "carol");
        put_in_channel(
            &state,
            5,
            &[
                (alice_uid, alice_sid),
                (bob_uid, bob_sid),
                (carol_uid, carol_sid),
            ],
        )
        .await;
        state
            .start_screen_share(alice_uid, alice_sid, 5, VideoCodec::H264, 1080)
            .await
            .unwrap();
        state
            .watch_screen_share(bob_uid, bob_sid, alice_uid, 5)
            .await
            .unwrap();

        let packet = Bytes::from(
            VideoPacket::encrypted_fragment(true, alice_sid, 1, 0, 1, 0, 1, 0x5EED, vec![7; 100])
                .to_bytes(),
        );
        handle_packet(alice_sid, packet.clone(), &state).await;

        assert_eq!(bob_media.try_recv().unwrap(), packet);
        assert!(carol_media.try_recv().is_err());
    }

    /// Alice shares in channel 5 and Bob watches: Alice's session, and Bob's media queue.
    async fn alice_shares_to_bob(state: &ServerState) -> (SessionId, mpsc::Receiver<Bytes>) {
        let (alice_uid, alice_sid, _) = add_user_with_media(state, "alice");
        let (bob_uid, bob_sid, bob_media) = add_user_with_media(state, "bob");
        put_in_channel(state, 5, &[(alice_uid, alice_sid), (bob_uid, bob_sid)]).await;
        state
            .start_screen_share(alice_uid, alice_sid, 5, VideoCodec::H264, 1080)
            .await
            .unwrap();
        state
            .watch_screen_share(bob_uid, bob_sid, alice_uid, 5)
            .await
            .unwrap();
        (alice_sid, bob_media)
    }

    fn video_fragment(session_id: u32) -> Bytes {
        Bytes::from(
            VideoPacket::encrypted_fragment(false, session_id, 1, 0, 1, 0, 1, 0x5EED, vec![7; 100])
                .to_bytes(),
        )
    }

    #[tokio::test]
    async fn a_held_channels_write_lock_does_not_hold_up_video() {
        let state = make_state();
        let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
        let packet = video_fragment(alice_sid);

        // A join, a leave or a watch elsewhere, in the middle of its change
        let held = state.channels.write().await;
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            handle_packet(alice_sid, packet.clone(), &state),
        )
        .await
        .expect("the video path waited for the channels lock");
        drop(held);

        assert_eq!(bob_media.try_recv().unwrap(), packet);
    }

    #[tokio::test]
    async fn a_video_fragment_marks_when_the_share_last_sent() {
        let state = make_state();
        let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
        let sent = || {
            state
                .share_fans
                .get(&alice_sid)
                .unwrap()
                .last_packet_ms
                .load(Ordering::Relaxed)
        };
        assert_eq!(sent(), 0, "nothing sent yet");

        // Screen audio is not what a viewer judges an edge by
        let audio = Bytes::from(
            voipc_protocol::video::ScreenShareAudioPacket::new_encrypted(
                alice_sid,
                1,
                0,
                1,
                0x5EED,
                vec![5; 40],
            )
            .to_bytes(),
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        handle_packet(alice_sid, audio.clone(), &state).await;
        assert_eq!(bob_media.try_recv().unwrap(), audio, "audio still goes out");
        assert_eq!(sent(), 0);

        handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
        let first = sent();
        assert!(first > 0);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
        assert!(sent() > first, "the mark moves with every fragment");
    }

    #[tokio::test]
    async fn a_share_sends_nothing_once_its_sharer_is_out_of_the_channel() {
        let state = make_state();
        let (alice_sid, mut bob_media) = alice_shares_to_bob(&state).await;
        // Into another room before the share there is ended, as a move can leave it
        put_in_channel(&state, 6, &[(alice_sid, alice_sid)]).await;

        handle_packet(alice_sid, video_fragment(alice_sid), &state).await;
        assert!(bob_media.try_recv().is_err());
    }
}
