//! Media out: voice and video onto QUIC datagrams and streams (or the TCP tunnel), a keyframe
//! spread over two round trips on its way, which of our frames are not yet delivered, the
//! position beacon, the share's loss reports and congestion watch, and the latency ping.

use super::*;

/// Encrypt and send one position beacon for this client.
///
/// Positions ride the media path like voice: AES-256-GCM under the channel
/// key, so the relay carries 39 opaque bytes and learns nothing but that a
/// member is sharing a position. They have their own sequence counter because
/// the AAD's packet-type byte puts them in their own nonce domain, and because
/// gaps in the voice counter would look like packet loss to receivers.
///
/// Best effort: a full queue or a missing key drops the beacon, and the next
/// one (or the 1 s keepalive) carries the position instead.
pub(super) fn send_position_parts(
    voice_tx: &mpsc::Sender<Vec<u8>>,
    media_key: &Arc<std::sync::Mutex<MediaKeyRing>>,
    session_id: u32,
    channel_id: &AtomicU32,
    position_sequence: &AtomicU32,
    pos: [f32; 3],
) {
    let (key, stream_id) = {
        let guard = match media_key.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.current() {
            Some(k) => (k.clone(), guard.stream_id()),
            None => return, // no channel key yet
        }
    };

    let sequence = position_sequence.fetch_add(1, Ordering::Relaxed);
    let aad = voipc_crypto::build_aad(
        channel_id.load(Ordering::Relaxed),
        VoicePacketType::Position as u8,
        session_id,
    );
    let payload = PositionPayload {
        x: pos[0],
        y: pos[1],
        z: pos[2],
    };
    let encrypted = match voipc_crypto::media_encrypt(
        &key,
        stream_id,
        sequence,
        0,
        &aad,
        &payload.to_bytes(),
    ) {
        Ok(bytes) => bytes,
        Err(e) => {
            warn!("position encryption failed: {e}");
            return;
        }
    };
    let packet = VoicePacket::position(session_id, sequence, key.key_id, stream_id, encrypted);
    let _ = voice_tx.try_send(packet.to_bytes());
}

/// How often the beacon task looks at our position: a move is announced on the
/// next tick, so a drag can never exceed ten beacons a second.
pub(super) const POSITION_TICK: std::time::Duration = std::time::Duration::from_millis(100);

/// Re-announce even a position that has not moved this often, so a member who
/// joins later converges.
pub(super) const POSITION_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(1);

/// Sends our position while we are syncing it: within 100 ms of a move, and
/// once a second regardless.
///
/// Beacons are unreliable datagrams and a member who joins later has missed
/// every earlier one, so the keepalive is what makes the room converge.
pub(super) async fn position_beacon_task(
    spatial: Arc<std::sync::Mutex<crate::app_state::SpatialState>>,
    voice_tx: mpsc::Sender<Vec<u8>>,
    media_key: Arc<std::sync::Mutex<MediaKeyRing>>,
    session_id: u32,
    channel_id: Arc<AtomicU32>,
    position_sequence: Arc<AtomicU32>,
) {
    let mut interval = tokio::time::interval(POSITION_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_sent = tokio::time::Instant::now() - POSITION_KEEPALIVE;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let pos = {
                    let mut sp = match spatial.lock() {
                        Ok(s) => s,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if !sp.sync || sp.mode == ProximityMode::Off {
                        continue;
                    }
                    // A move goes out on the next tick (≤10/s, the rate the
                    // server relays); otherwise the keepalive carries it.
                    //
                    // While a game is beaconing, every tick goes out whether
                    // the player moved or not. The relay cannot read a
                    // position, but it can count packets — and "ten a second
                    // while walking, one a second while still" tells it when
                    // each member is moving and when they are away from the
                    // keyboard. A constant cadence tells it nothing.
                    let due =
                        sp.beacon || sp.dirty || last_sent.elapsed() >= POSITION_KEEPALIVE;
                    if !due {
                        continue;
                    }
                    sp.dirty = false;
                    sp.listener.pos
                };
                last_sent = tokio::time::Instant::now();
                send_position_parts(
                    &voice_tx,
                    &media_key,
                    session_id,
                    &channel_id,
                    &position_sequence,
                    pos,
                );
            }
            // The link is gone (its datagram sender ended)
            _ = voice_tx.closed() => return,
        }
    }
}

/// Voice / screen-audio packets → QUIC datagrams (unreliable and unordered,
/// like the UDP they replace).
pub(super) async fn datagram_sender_task(connection: Connection, mut rx: mpsc::Receiver<Vec<u8>>) {
    let mut warned_oversize = false;
    while let Some(data) = rx.recv().await {
        match connection.send_datagram(data) {
            Ok(()) => {}
            Err(SendDatagramError::TooLarge) => {
                if !warned_oversize {
                    warned_oversize = true;
                    warn!(
                        "media packet exceeds the datagram limit ({:?}) — dropped",
                        connection.max_datagram_size()
                    );
                }
            }
            Err(SendDatagramError::UnsupportedByPeer) => {
                error!("server does not accept datagrams — media disabled");
                return;
            }
            Err(SendDatagramError::NotConnected) => return,
        }
    }
}

/// A keyframe leaves over this many of the path's round trips (lib/video-pacer.ts
/// KEY_SPREAD_RTTS): 40-75 KB in one go was the share's one burst on any link, and on a link it
/// nearly fills, voice waited behind it (row 2.3, W2-R3)...
pub(super) const KEY_SPREAD_RTTS: u32 = 2;
/// ...over this long at most (KEY_SPREAD_MAX_MS: the browser sharer's gate)...
pub(super) const KEY_SPREAD_MAX: std::time::Duration = std::time::Duration::from_millis(100);
/// ...and its first fragments at once, as the browser's pacer lets out its burst (PACE_MIN_BURST).
pub(super) const KEY_SPREAD_BURST: u32 = 4;
/// ...but only a key of this many of our frames or more (their mean over the last
/// `HANDED_WINDOW`, `HandedFrames`; lib/video-pacer.ts KEY_BURST_FRAMES) is spread: a key the size
/// of the frames around it is no burst, and none is a share's first, with no frames around it.
/// Every key was spread until rc.3, and the browser's encoder makes keys on its own, 4-8 at a
/// share's start and in runs of 8-9 of a delta's size: on a capped link they piled 200-330 ms of
/// video up before the link, then burst, voice 100-150 ms late behind it, and the browser's uplink
/// was found queued seconds late. Ours makes only the keys asked for, under the same rule.
pub(super) const KEY_BURST_FRAMES: usize = 2;
/// The frames a key is weighed against: those that came in the last this long.
pub(super) const HANDED_WINDOW: std::time::Duration = std::time::Duration::from_millis(1000);

/// How long a keyframe of `bytes` takes to leave on a path whose least round trip is
/// `least_rtt`, from a share whose frames that came lately were `mean_bytes` each
/// (lib/video-pacer.ts keySpreadMs): KEY_SPREAD_RTTS of the round trip, at most KEY_SPREAD_MAX,
/// for a key of KEY_BURST_FRAMES of them or more; else none (at once), as with no frames lately
/// (`mean_bytes` 0) or before the path showed a round trip.
pub(super) fn key_spread(
    least_rtt: Option<std::time::Duration>,
    bytes: usize,
    mean_bytes: usize,
) -> std::time::Duration {
    match least_rtt {
        Some(rtt) if !rtt.is_zero() && mean_bytes > 0 && bytes >= KEY_BURST_FRAMES * mean_bytes => {
            (rtt * KEY_SPREAD_RTTS).min(KEY_SPREAD_MAX)
        }
        _ => std::time::Duration::ZERO,
    }
}

/// Our frames that came to the stream writer lately (`key_spread`; lib/video-pacer.ts
/// HandedFrames): their mean size over the last `HANDED_WINDOW`.
#[derive(Default)]
pub(super) struct HandedFrames {
    /// When each frame came and its bytes, oldest first.
    came: std::collections::VecDeque<(std::time::Instant, usize)>,
}

impl HandedFrames {
    /// A frame of `bytes` came at `now`.
    pub(super) fn add(&mut self, bytes: usize, now: std::time::Instant) {
        self.came.push_back((now, bytes));
        self.prune(now);
    }

    /// Their mean size in bytes at `now`, 0 with none come in the window.
    pub(super) fn mean_bytes(&mut self, now: std::time::Instant) -> usize {
        self.prune(now);
        if self.came.is_empty() {
            return 0;
        }
        self.came.iter().map(|&(_, b)| b).sum::<usize>() / self.came.len()
    }

    fn prune(&mut self, now: std::time::Instant) {
        while self
            .came
            .front()
            .is_some_and(|&(at, _)| now.saturating_duration_since(at) >= HANDED_WINDOW)
        {
            self.came.pop_front();
        }
    }
}

/// When fragment `index` of `count` is due after its frame's first, spread over `spread`: the
/// first KEY_SPREAD_BURST at once, then each its share of the spread.
pub(super) fn fragment_due(
    index: u32,
    count: u32,
    spread: std::time::Duration,
) -> std::time::Duration {
    if index < KEY_SPREAD_BURST || count == 0 {
        return std::time::Duration::ZERO;
    }
    spread.mul_f64(f64::from(index) / f64::from(count))
}

/// A frame of ours waits for the link when its stream is not delivered this long past the
/// connection's least round trip after all of it was written: the relay's `QUEUE_SHOWS`, a
/// queue the path shows (it covers QUIC's ack delay, 25 ms at most, and a small frame's own time
/// on a slow uplink).
pub(crate) const WAITS_PAST_RTT: std::time::Duration = std::time::Duration::from_millis(50);
/// Frames `VideoInFlight` keeps at most, and how long one never reported is kept (a guard:
/// each stream's watch ends, acked, stopped or with its connection, at QUIC's idle timeout).
const IN_FLIGHT_MOST: usize = 1024;
const IN_FLIGHT_FORGOTTEN: std::time::Duration = std::time::Duration::from_secs(30);

/// Our video frames written into the connection and not yet delivered (row 4.3, W3f review R2):
/// what the bottom rung's yield to voice reads (`screenshare::VideoTx`). QUIC takes a frame into
/// its own buffer as soon as the relay's flow control allows (2 MiB), so the video channel
/// shows nothing of what waits for a congested uplink: there a frame is delivered (its stream
/// fully acked) well after a round trip, having waited behind QUIC's congestion window or in a
/// queue on the path.
#[derive(Default)]
pub(crate) struct VideoInFlight {
    inner: std::sync::Mutex<InFlight>,
}

#[derive(Default)]
struct InFlight {
    /// Each frame written and not yet delivered, oldest first: its number, and when the last
    /// of it was written.
    frames: std::collections::VecDeque<(u64, std::time::Instant)>,
    /// The next frame's number.
    next: u64,
    /// The least round trip the connection showed.
    least_rtt: Option<std::time::Duration>,
}

impl InFlight {
    /// Forget frames never reported (`IN_FLIGHT_FORGOTTEN`).
    fn prune(&mut self, now: std::time::Instant) {
        while self
            .frames
            .front()
            .is_some_and(|&(_, at)| now.saturating_duration_since(at) >= IN_FLIGHT_FORGOTTEN)
        {
            self.frames.pop_front();
        }
    }
}

impl VideoInFlight {
    fn lock(&self) -> std::sync::MutexGuard<'_, InFlight> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The connection's round trip now (QUIC's smoothed one): the least it showed, kept.
    pub(crate) fn saw_rtt(&self, rtt: std::time::Duration) -> std::time::Duration {
        let mut inner = self.lock();
        let least = inner.least_rtt.map_or(rtt, |least| least.min(rtt));
        inner.least_rtt = Some(least);
        least
    }

    /// All of a frame was written at `now`: in flight until `delivered` with its number.
    pub(crate) fn written(&self, now: std::time::Instant) -> u64 {
        let mut inner = self.lock();
        inner.prune(now);
        if inner.frames.len() >= IN_FLIGHT_MOST {
            inner.frames.pop_front();
        }
        let frame = inner.next;
        inner.next += 1;
        inner.frames.push_back((frame, now));
        frame
    }

    /// A frame's stream was fully acked, stopped by the relay, or its connection is gone.
    /// Streams are acked on their own, so frames are reported in any order.
    pub(crate) fn delivered(&self, frame: u64) {
        let mut inner = self.lock();
        if let Some(at) = inner.frames.iter().position(|&(id, _)| id == frame) {
            inner.frames.remove(at);
        }
    }

    /// How many frames are written and not yet delivered: each holds one of the relay's frame
    /// streams (the camera's grant check, `camera/lane.rs`).
    pub(crate) fn count(&self) -> usize {
        self.lock().frames.len()
    }

    /// The least round trip the connection showed so far, if any.
    pub(crate) fn least_rtt(&self) -> Option<std::time::Duration> {
        self.lock().least_rtt
    }

    /// Whether a frame of ours waits for the link at `now`: the oldest not yet delivered was
    /// written longer ago than the least round trip and `WAITS_PAST_RTT`.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn waits(&self, now: std::time::Instant) -> bool {
        let mut inner = self.lock();
        inner.prune(now);
        let bound = inner.least_rtt.unwrap_or_default() + WAITS_PAST_RTT;
        inner
            .frames
            .front()
            .is_some_and(|&(_, at)| now.saturating_duration_since(at) > bound)
    }
}

/// Video fragments → one unidirectional stream per frame, each fragment
/// prefixed with its u16-BE length (fragments exceed the datagram MTU).
/// Mirror of the server's stream writer. A keyframe that is a burst among our frames
/// (`HandedFrames`) has its fragments spread over two of the path's round trips (`key_spread`;
/// QUIC's least smoothed RTT seen here), the frames behind it after it; voice is its own task's
/// datagrams and never waits behind it. Each frame is in `in_flight` from its stream's FIN until
/// all of it is acked.
pub(super) async fn video_stream_sender_task(
    connection: Connection,
    mut rx: mpsc::Receiver<Vec<u8>>,
    in_flight: Arc<VideoInFlight>,
) {
    let mut grouper = FrameGrouper::default();
    let mut stream: Option<SendStream> = None;
    // The frame being written: when its first fragment went, its spread, its fragments so far
    let mut frame_at = tokio::time::Instant::now();
    let mut spread = std::time::Duration::ZERO;
    let mut placed: u32 = 0;
    let mut handed = HandedFrames::default();
    while let Some(packet) = rx.recv().await {
        let Some(place) = grouper.place(&packet) else {
            continue;
        };
        if place.new_frame {
            let least_rtt = Some(in_flight.saw_rtt(connection.quic_connection().rtt()));
            // Its bytes: its fragments, none longer than its first
            let bytes = usize::from(packet[10]) * packet.len();
            let came = std::time::Instant::now();
            spread = if packet[0]
                == voipc_protocol::video::VideoPacketType::EncryptedVideoKeyframeFragment as u8
            {
                key_spread(least_rtt, bytes, handed.mean_bytes(came))
            } else {
                std::time::Duration::ZERO
            };
            handed.add(bytes, came);
            frame_at = tokio::time::Instant::now();
            placed = 0;
        }
        let due = fragment_due(placed, u32::from(packet[10]), spread);
        placed += 1;
        if !due.is_zero() {
            tokio::time::sleep_until(frame_at + due).await;
        }
        if place.new_frame {
            finish_frame(stream.take(), &in_flight).await;
            stream = match connection.open_uni().await {
                Ok(opening) => match opening.await {
                    Ok(stream) => Some(stream),
                    Err(e) => {
                        warn!("video stream refused: {}", e);
                        None
                    }
                },
                Err(e) => {
                    info!("video stream open ended: {}", e);
                    return;
                }
            };
        }
        // No stream: the frame's opening failed or an earlier write did;
        // drop the rest of this frame, viewers request a keyframe.
        let Some(current) = stream.as_mut() else {
            continue;
        };
        let len = (packet.len() as u16).to_be_bytes();
        if current.write_all(&len).await.is_err() || current.write_all(&packet).await.is_err() {
            stream = None;
            continue;
        }
        if place.last {
            finish_frame(stream.take(), &in_flight).await;
        }
    }
}

/// FIN a frame stream without waiting for the peer's ack (`shutdown` is
/// quinn's synchronous finish; wtransport's `finish` would cost one RTT per frame), and keep
/// the frame in `in_flight` until its stream is acked (`stopped` ends then, when the relay
/// stops it, or with the connection).
pub(super) async fn finish_frame(stream: Option<SendStream>, in_flight: &Arc<VideoInFlight>) {
    if let Some(mut stream) = stream {
        let stopped = stream.quic_stream().stopped();
        let _ = stream.shutdown().await;
        let frame = in_flight.written(std::time::Instant::now());
        let in_flight = in_flight.clone();
        tokio::spawn(async move {
            let _ = stopped.await;
            in_flight.delivered(frame);
        });
    }
}

/// Voice / screen-audio packets → the TCP fallback's datagram lane, which
/// goes out ahead of everything else. A full lane drops the packet, like
/// the UDP these replace, and its writer drops what waited too long.
pub(super) async fn tunnel_datagram_task(
    lane: crate::transport::DatagramLane,
    mut rx: mpsc::Receiver<Vec<u8>>,
) {
    while let Some(data) = rx.recv().await {
        if let Err(mpsc::error::TrySendError::Closed(_)) = lane.try_send(data) {
            return;
        }
    }
}

/// Video fragments → the TCP fallback's video lane. It waits for room, so
/// a slow uplink backs up into video_tx, where the encoder sees it as loss
/// and steps the share down (voipc_share::sender::FrameProcessor).
pub(super) async fn tunnel_video_task(
    lane: mpsc::Sender<Vec<u8>>,
    mut rx: mpsc::Receiver<Vec<u8>>,
) {
    while let Some(packet) = rx.recv().await {
        if lane.send(packet).await.is_err() {
            return;
        }
    }
}

/// A viewer's loss report counts for this long; older ones are pruned before
/// the majority is counted (viewers report every 2 s).
pub(super) const LOSS_REPORT_TTL_MS: u64 = 2_000;

/// Whether more than half of the current viewers report loss (lib/share-rules.ts lossMajority):
/// one of two is that viewer's own link, not a majority (row 4.1; until 1.16 half was). With no
/// viewer count yet (nothing received), a single report is enough.
pub(super) fn majority_reached(reporters: usize, viewers: u32) -> bool {
    if viewers == 0 {
        reporters >= 1
    } else {
        reporters as u64 * 2 > u64::from(viewers)
    }
}

/// Whether viewers' loss reports step the share down (row 4.1; share-rules.ts reportsStepDown):
/// a strict majority of them, and, when one viewer is its own majority, only once the relay
/// said lately that a viewer's link is dropped for or behind (`link_said_lately`, from its
/// `ShareLinkSummary`, protocol 28). One viewer's report alone is loss on its own link, which a
/// keyframe repairs and a lower quality does not; a downlink the share overloads is what the
/// relay's counts show. A relay before 28 counts nothing (`counts_links` false): there one
/// viewer still steps it, as before 1.16.
pub(super) fn reports_step_down(
    reporters: usize,
    viewers: u32,
    counts_links: bool,
    link_said_lately: bool,
) -> bool {
    majority_reached(reporters, viewers) && (viewers > 1 || !counts_links || link_said_lately)
}

/// Whether the relay's link counts step the share down (`ShareLinkSummary`, protocol 28;
/// share-rules.ts linkCountsStepDown): more than half of the viewers dropped for or behind.
/// One slow viewer of two pays alone (the relay keeps that viewer's cost with it, 4.2).
pub(super) fn link_counts_step_down(viewers: u32, dropped: u32, behind: u32) -> bool {
    viewers > 0 && u64::from(dropped.max(behind)) * 2 > u64::from(viewers)
}

/// The relay's `ShareLinkSummary` for our share: when it counted a viewer's link dropped for
/// or behind, the time goes in `link_ms` (what one viewer's report needs, `reports_step_down`);
/// when most viewers are, the share steps down. Whether it did.
pub(super) fn link_summary_steps_down(
    viewers: u32,
    dropped: u32,
    behind: u32,
    share_loss_ms: &AtomicU64,
    link_ms: &AtomicU64,
    now: u64,
) -> bool {
    if dropped > 0 || behind > 0 {
        link_ms.store(now, Ordering::Relaxed);
    }
    let due = link_counts_step_down(viewers, dropped, behind);
    if due {
        share_loss_ms.store(now, Ordering::Relaxed);
    }
    due
}

/// A relay's loss summary for our share (`VideoLossSummary`, past 8 viewers, at most once
/// a second): how many of its `viewers` reported loss lately. A majority steps the share
/// down, as a majority of single reports does below that. Whether it did.
pub(super) fn loss_summary_steps_down(
    reporters: u32,
    viewers: u32,
    share_loss_ms: &AtomicU64,
    now: u64,
) -> bool {
    let due = majority_reached(reporters as usize, viewers);
    if due {
        share_loss_ms.store(now, Ordering::Relaxed);
    }
    due
}

/// One second of this connection's QUIC path statistics.
#[derive(Clone, Copy, Default)]
pub(super) struct PathSample {
    pub(super) rtt: std::time::Duration,
    pub(super) lost_packets: u64,
    pub(super) sent_packets: u64,
}

/// Whether our own uplink looks congested between two samples: real packet loss,
/// or an RTT well above the session's minimum (a queue building somewhere on the
/// path). cwnd is deliberately not used — quinn's is app-limited most of the
/// time, so it stays small and would read as congestion whenever we send little.
/// bernd: a fixed 1% loss floor rather than a loss estimator; if shares still
/// step down on healthy links, switch to ECN (`PathStats::congestion_events`).
pub(super) fn congested(prev: &PathSample, cur: &PathSample, min_rtt: std::time::Duration) -> bool {
    let lost = cur.lost_packets.saturating_sub(prev.lost_packets);
    let sent = cur.sent_packets.saturating_sub(prev.sent_packets);
    if lost > 0 && lost * 100 >= sent {
        return true;
    }
    cur.rtt > (min_rtt * 2).max(min_rtt + std::time::Duration::from_millis(100))
}

/// Watches our own path stats while sharing: congestion on the way *to* the
/// server never reaches the viewers' loss reports, it only shows up once the
/// send queue is already a second deep. A hit here feeds the same `share_loss_ms`
/// the encoder's ladder reads.
pub(super) async fn congestion_task(
    connection: Connection,
    screen_share_active: Arc<AtomicBool>,
    share_loss_ms: Arc<AtomicU64>,
) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut prev = PathSample::default();
    let mut min_rtt = std::time::Duration::MAX;
    let mut reported = false;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let path = connection.quic_connection().stats().path;
                let cur = PathSample {
                    rtt: path.rtt,
                    lost_packets: path.lost_packets,
                    sent_packets: path.sent_packets,
                };
                min_rtt = min_rtt.min(cur.rtt);
                if !screen_share_active.load(Ordering::Relaxed) {
                    prev = cur;
                    reported = false;
                    continue;
                }
                if congested(&prev, &cur, min_rtt) {
                    share_loss_ms.store(screenshare::epoch_ms(), Ordering::Relaxed);
                    if !reported {
                        reported = true;
                        info!(
                            rtt_ms = cur.rtt.as_millis() as u64,
                            min_rtt_ms = min_rtt.as_millis() as u64,
                            lost = cur.lost_packets.saturating_sub(prev.lost_packets),
                            sent = cur.sent_packets.saturating_sub(prev.sent_packets),
                            "own uplink congested — stepping the share down"
                        );
                    }
                } else if reported {
                    reported = false;
                    info!("own uplink recovered");
                }
                prev = cur;
            }
            _ = connection.closed() => return,
        }
    }
}

/// A ping on the media path every 10 s, its sequence our send time — the
/// browser's keepalive too. The server answers it with a pong, whose round
/// trip `datagram_receiver_task` shows as the latency. The same on either
/// transport, and on the TCP fallback it is also what keeps the tunnel from
/// looking idle (transport.rs `TUNNEL_IDLE_TIMEOUT`).
pub(super) async fn latency_task(voice_tx: mpsc::Sender<Vec<u8>>, session_id: u32) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let ping = VoicePacket::ping(session_id, screenshare::epoch_ms() as u32).to_bytes();
        if let Err(mpsc::error::TrySendError::Closed(_)) = voice_tx.try_send(ping) {
            return;
        }
    }
}

/// A received media packet opened under the key it names, as every receive site opens one:
/// in a room under the group key its sender's own, derived from the seat the roster gives
/// `sid` and the packet's stream (`MediaKeyRing::get_for`, plan part 5); otherwise the room's
/// key of that generation. `None`: no such key is held.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_media(
    ring: &mut MediaKeyRing,
    channel_id: u32,
    packet_type: u8,
    sid: u32,
    stream: u32,
    key_id: u16,
    (sequence, extra): (u32, u32),
    ciphertext: &[u8],
) -> Option<anyhow::Result<Vec<u8>>> {
    let key = ring.get_for(channel_id, sid, stream, key_id)?;
    let aad = voipc_crypto::build_aad(channel_id, packet_type, sid);
    Some(voipc_crypto::media_decrypt(
        key, stream, sequence, extra, &aad, ciphertext,
    ))
}
