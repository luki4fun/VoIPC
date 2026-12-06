//! A session's media: voice and position datagrams in and out, video streams from a sharer
//! and to its viewers, and keyframe requests.

use super::*;
use crate::video_admission::{frame_bytes, frame_id, is_last, sharer_of, Admit, VideoAdmission};
use crate::video_link::ViewerLink;
use tokio::time::Instant;

/// Largest per-frame video stream accepted from a sharer (a 1080p keyframe
/// is well under 1 MiB).
pub(crate) const MAX_FRAME_STREAM_BYTES: u64 = 8 * 1024 * 1024;

/// Client → server media. Waits for authentication (the relay routes by
/// session id), then reads datagrams (voice, screen audio, pings) and
/// per-frame unidirectional streams (video) until the session ends.
pub(super) async fn pump_media_in(
    connection: Connection,
    sid_rx: oneshot::Receiver<SessionId>,
    state: Arc<ServerState>,
) {
    let Ok(session_id) = sid_rx.await else {
        return; // authentication failed; the handler is ending the session
    };
    // Its path loss, for the summaries of the talkers it hears (protocol 27)
    if let Some(mut s) = state.sessions.get_mut(&session_id) {
        let probe = crate::voice_loss::PathProbe::new(connection.quic_connection().clone());
        s.voice_link.watch_path(probe);
    }
    tokio::select! {
        _ = pump_datagrams_in(&connection, session_id, &state) => {}
        _ = pump_video_in(&connection, session_id, &state) => {}
    }
}

pub(super) async fn pump_datagrams_in(
    connection: &Connection,
    session_id: SessionId,
    state: &ServerState,
) {
    loop {
        let datagram = match connection.receive_datagram().await {
            Ok(datagram) => datagram,
            Err(e) => {
                debug!("datagram receive ended: {e}");
                return;
            }
        };
        media::handle_packet(session_id, datagram.payload(), state).await;
    }
}

/// A sharer's video: one unidirectional stream per frame, each fragment
/// prefixed with its u16-BE length. Frames are read one after another so
/// fragments reach viewers in order, and each fragment is relayed as soon as it
/// arrives — waiting for the frame's FIN would add its whole transmission time
/// to the viewers' latency.
pub(super) async fn pump_video_in(
    connection: &Connection,
    session_id: SessionId,
    state: &ServerState,
) {
    // Made at the first frame: most connections never share, and 16 KiB each adds up
    let mut chunk = Vec::new();
    loop {
        let mut stream = match connection.accept_uni().await {
            Ok(stream) => stream,
            Err(e) => {
                debug!("video stream accept ended: {e}");
                return;
            }
        };
        chunk.resize(16 * 1024, 0);
        let mut reader = RecordReader::default();
        let mut total: u64 = 0;
        loop {
            // Err = reset by the sharer: the frame is lost, viewers request a
            // keyframe. Dropping the stream stops the peer for the size cap.
            let read = match stream.read(&mut chunk).await {
                Ok(Some(n)) => n,
                Ok(None) | Err(_) => break,
            };
            total += read as u64;
            if total > MAX_FRAME_STREAM_BYTES {
                break;
            }
            for packet in reader.push(&chunk[..read]) {
                media::handle_packet(session_id, Bytes::from(packet), state).await;
            }
            if reader.is_broken() {
                break;
            }
        }
    }
}

/// Where `pump_media_out` puts everything that is not video.
pub(crate) enum DatagramSink {
    /// QUIC datagrams.
    Quic(Connection),
    /// The TCP tunnel's datagram lane (`tunnel.rs`), which its writer sends
    /// ahead of control and video. A full lane drops the packet, as UDP would.
    Tunnel(crate::tunnel::DatagramLane),
}

/// Who `pump_media_out` asks for the keyframe that ends a drop, and where the frames it drops
/// are counted.
pub(crate) enum KeyframeHook {
    /// A relay's viewer: the sharer, through its session, within the share's
    /// budget (`ServerState::relay_keyframe_request`).
    Core(Arc<ServerState>),
    /// The relay's feed of a share to an edge (`pool::start_feed`): the sharer within the
    /// share's budget, each drop's start counted for the Load view (`edge`, `feed dropped
    /// frames`). What it drops is the relay's own drop, which every viewer on that edge pays
    /// for: counted for the share as a viewer's drops are (W5 review R4).
    Feed(Arc<ServerState>),
    /// An edge's viewer: the edge, which asks its core (`EdgeMsg::KeyframeWanted`, merged per
    /// share), and counts the frames its viewers' queues dropped (`dropped`) in its own minute
    /// line.
    #[allow(dead_code, reason = "the edge role (edge.rs) makes it")]
    Edge {
        ask: Arc<dyn Fn(SessionId) + Send + Sync>,
        dropped: Arc<dyn Fn(u64) + Send + Sync>,
    },
}

impl KeyframeHook {
    /// Whether the ask went on (the core's share budget may refuse it; an edge merges its
    /// asks itself).
    pub(super) fn ask(&self, sharer: SessionId) -> bool {
        match self {
            Self::Core(state) => state.relay_keyframe_request(sharer),
            Self::Feed(state) => {
                state.limits.count("edge", "feed dropped frames");
                state.relay_keyframe_request(sharer);
                true
            }
            Self::Edge { ask, .. } => {
                ask(sharer);
                true
            }
        }
    }

    /// The frames `admission` dropped since the last look: on the relay (a viewer's, an edge
    /// feed's) counted by why and by share where it keeps its counts (`ServerState::video_drops`,
    /// row 6.2); on an edge, the frames, in its own minute line.
    fn count_drops(&self, admission: &mut VideoAdmission) {
        let drops = admission.take_drops();
        match self {
            Self::Core(state) | Self::Feed(state) => {
                for (sharer, why, frames) in drops {
                    state.video_drops.count(sharer, why, frames);
                }
            }
            Self::Edge { dropped, .. } => {
                let frames: u64 = drops.map(|(_, _, frames)| frames).sum();
                if frames > 0 {
                    dropped(frames);
                }
            }
        }
    }
}

/// Server → client media, read from the session's relay queue. Everything
/// but video goes out as a datagram right here (neither sink ever blocks);
/// video is queued for the stream writer a whole frame at a time and dropped
/// whole when it does not fit (see `VideoAdmission`), so this loop never
/// stalls on the transport. A drop asks `hook` for the keyframe that ends it.
///
/// `start_on_key`: hold every delta back until the first keyframe, as after a
/// drop, for a queue that joins a share already running (an edge's feed, an
/// edge's viewer), whose first deltas could not be decoded. Whoever joins
/// asks for that keyframe itself, so this wait asks nobody.
///
/// `link`: a viewer's (not an edge's feed): deltas are refused while it is behind, and the
/// keyframe a drop asks for is that viewer's ask, within its gap, again while the drop lasts
/// (`ViewerLink::drop_waits`). Its frames go
/// to the stream writer only while they fit its window (`ViewerLink::fits`); the others wait
/// here, whole and in order, where its voice does not queue behind them (`VideoAdmission`).
pub(crate) async fn pump_media_out(
    sink: DatagramSink,
    mut media_rx: mpsc::Receiver<Bytes>,
    video_tx: mpsc::Sender<Bytes>,
    hook: KeyframeHook,
    start_on_key: bool,
    link: Option<Arc<ViewerLink>>,
) {
    let mut warned_oversize = false;
    let mut admission = VideoAdmission::new(start_on_key);
    loop {
        // What the last packet's decision or wait dropped, counted (row 6.2)
        hook.count_drops(&mut admission);
        // Frames waiting for room: a delivery may make room, and the oldest delta may wait
        // too long. Only a viewer's frames ever wait.
        let packet = match &link {
            Some(link) if admission.is_waiting() => {
                // Only a delta first expires: a keyframe waits as long as it takes
                // (a wait that ended without a drop is looked at again on the next packet or
                // delivery, never by a timer that would fire at once again)
                let expires = admission
                    .oldest_delta()
                    .and_then(|since| link.wait_ends(since))
                    .filter(|&ends| ends > Instant::now());
                let never = Instant::now() + Duration::from_secs(3600);
                // An empty packet only wakes the loop (the relay never queues one)
                tokio::select! {
                    packet = media_rx.recv() => packet,
                    () = link.room_changed() => Some(Bytes::new()),
                    () = tokio::time::sleep_until(expires.unwrap_or(never)), if expires.is_some() => {
                        Some(Bytes::new())
                    }
                }
            }
            _ => media_rx.recv().await,
        };
        let Some(packet) = packet else {
            return;
        };
        if let Some(link) = &link {
            if !let_waiting_go(&mut admission, link, &video_tx, &hook, Instant::now()) {
                return;
            }
        }
        if packet.is_empty() {
            continue;
        }
        match packet[0] {
            0x13 | 0x14 => {
                let dropping = admission.await_key;
                let now = Instant::now();
                let starts = admission.starts_frame(&packet);
                if let (true, Some(link), DatagramSink::Quic(connection)) = (starts, &link, &sink) {
                    link.saw_rtt(connection.rtt(), now);
                }
                let behind = || link.as_ref().is_some_and(|link| link.behind(now));
                let fits = |bytes| link.as_ref().is_none_or(|link| link.fits(bytes, now));
                match admission.decide(&packet, video_tx.capacity(), now, behind, fits) {
                    Admit::Pass => {}
                    // Whole, behind the frames waiting for room (`let_waiting_go`)
                    Admit::Waits => continue,
                    Admit::Refused => {
                        // A frame refused for the viewer's link (a drop starts, or a keyframe
                        // has no room), for its sharer's link counts (row 4.6). A delta that
                        // only waits for the drop's keyframe says nothing of the link.
                        let drop_starts = !dropping;
                        if let Some(link) = &link {
                            if drop_starts || (starts && packet[0] == 0x14) {
                                link.dropped(now);
                            }
                        }
                        // A drop of ours goes on. From here the viewer receives nothing to
                        // notice the gap by, so it cannot ask for the keyframe that ends it:
                        // ask the sharer on its behalf. The session id was checked against
                        // the sender on the way in (media::handle_packet).
                        if admission.asks && (drop_starts || starts) {
                            let sharer = sharer_of(&packet);
                            drop_asks(&hook, link.as_deref(), sharer, now, drop_starts);
                        }
                        continue;
                    }
                }
                let id = frame_id(&packet);
                let last = is_last(&packet);
                if let (true, Some(link)) = (starts, &link) {
                    let key = packet[0] == 0x14;
                    link.admitted(id, frame_bytes(&packet), key, now);
                }
                if let Err(mpsc::error::TrySendError::Closed(_)) = video_tx.try_send(packet) {
                    return;
                }
                if let (true, Some(link)) = (last, &link) {
                    link.complete(id, now);
                }
            }
            _ => match &sink {
                DatagramSink::Quic(connection) => {
                    let max = connection.max_datagram_size().unwrap_or(1200);
                    if packet.len() > max {
                        if !warned_oversize {
                            warn!(
                                len = packet.len(),
                                max, "dropping media packet larger than the datagram limit"
                            );
                            warned_oversize = true;
                        }
                        continue;
                    }
                    match connection.send_datagram(packet) {
                        Ok(()) | Err(SendDatagramError::TooLarge) => {}
                        Err(SendDatagramError::UnsupportedByPeer) => {
                            warn!("peer does not support datagrams, media disabled");
                            return;
                        }
                        Err(SendDatagramError::NotConnected) => return,
                    }
                }
                DatagramSink::Tunnel(lane) => {
                    if let Err(mpsc::error::TrySendError::Closed(_)) = lane.try_send(packet) {
                        return;
                    }
                }
            },
        }
    }
}

/// Hand the viewer's waiting frames that fit its window now to the stream writer, oldest
/// first; drop the waiting deltas if the oldest waited too long (`ViewerLink::wait_ends`), and
/// ask for the keyframe that ends that drop. False once the writer is gone.
fn let_waiting_go(
    admission: &mut VideoAdmission,
    link: &ViewerLink,
    video_tx: &mpsc::Sender<Bytes>,
    hook: &KeyframeHook,
    now: Instant,
) -> bool {
    while let Some(frame) = admission.ready(|bytes| link.fits(bytes, now), video_tx.capacity()) {
        link.admitted(frame.id, frame.bytes, frame.key, now);
        for packet in frame.packets {
            let last = is_last(&packet);
            if let Err(mpsc::error::TrySendError::Closed(_)) = video_tx.try_send(packet) {
                return false;
            }
            if last {
                link.complete(frame.id, now);
            }
        }
    }
    let expired = admission
        .oldest_delta()
        .and_then(|since| link.wait_ends(since))
        .is_some_and(|ends| now >= ends && link.cannot_carry(admission.waiting_bytes(), now));
    if let Some(sharer) = expired.then(|| admission.drop_all_waiting()).flatten() {
        link.dropped(now);
        drop_asks(hook, Some(link), sharer, now, true);
    }
    true
}

/// Ask `sharer` for the keyframe that ends a drop of ours (`starts`: the drop starts now): a
/// viewer's at once and again while it lasts, each within its gap (`ViewerLink::drop_waits`);
/// an edge feed's once, at its start, within the share's budget.
fn drop_asks(
    hook: &KeyframeHook,
    link: Option<&ViewerLink>,
    sharer: SessionId,
    now: Instant,
    starts: bool,
) {
    match link {
        Some(link) => {
            link.drop_waits(sharer, now, starts, || hook.ask(sharer));
        }
        None if starts => {
            hook.ask(sharer);
        }
        None => {}
    }
}

/// Video fragments → one unidirectional stream per frame, each fragment
/// prefixed with its u16-BE length (fragments exceed the datagram MTU).
///
/// `link`: a viewer's (not an edge's feed): each frame is reported to it once its stream is
/// fully acked or given up, as each completes (`report_deliveries`, `ViewerLink::delivered`),
/// which is what its admission judges it behind by and measures its window with.
pub(crate) async fn pump_video_streams(
    connection: Connection,
    mut video_rx: mpsc::Receiver<Bytes>,
    link: Option<Arc<ViewerLink>>,
) {
    let Some(link) = link else {
        write_frames(&connection, &mut video_rx, None).await;
        return;
    };
    link.track_deliveries();
    let (done_tx, done_rx) = mpsc::channel::<Written>(MAX_UNREPORTED);
    let write = async move {
        write_frames(&connection, &mut video_rx, Some(&done_tx)).await;
    };
    tokio::join!(write, report_deliveries(done_rx, &link));
}

/// Tell `link` of each frame `write_frames` left as its stream completes: streams are acked
/// on their own, and one waiting for a retransmission must not hold the others' reports.
pub(super) async fn report_deliveries(mut done_rx: mpsc::Receiver<Written>, link: &ViewerLink) {
    let mut pending = JoinSet::new();
    loop {
        tokio::select! {
            written = done_rx.recv() => match written {
                Some((frame, Some(delivery))) => {
                    pending.spawn(async move { (frame, delivery.await) });
                }
                Some((frame, None)) => link.delivered(frame, Instant::now(), false),
                None => break,
            },
            Some(Ok((frame, acked))) = pending.join_next(), if !pending.is_empty() => {
                link.delivered(frame, Instant::now(), acked);
            }
        }
    }
    while let Some(done) = pending.join_next().await {
        if let Ok((frame, acked)) = done {
            link.delivered(frame, Instant::now(), acked);
        }
    }
}

/// A frame's stream as `write_frames` left it: its frame id, and what completes when all of
/// it is acked (true) or the viewer stopped it (None: no stream carried it, or the rest of it,
/// so it is gone).
pub(super) type Written = (u32, Option<Pin<Box<dyn Future<Output = bool> + Send>>>);

/// Frames written and not yet watched at most; past it a report is skipped, and the link
/// forgets that frame after a while (`ViewerLink::delivered`).
const MAX_UNREPORTED: usize = 1024;

async fn write_frames(
    connection: &Connection,
    video_rx: &mut mpsc::Receiver<Bytes>,
    done: Option<&mpsc::Sender<Written>>,
) {
    let mut grouper = FrameGrouper::default();
    let mut stream: Option<SendStream> = None;
    // The frame being written, until it is reported
    let mut frame: Option<u32> = None;
    while let Some(packet) = video_rx.recv().await {
        let Some(place) = grouper.place(&packet) else {
            continue;
        };
        if place.new_frame {
            close_frame(stream.take(), frame.take(), done).await;
            frame = Some(frame_id(&packet));
            stream = match connection.open_uni().await {
                Ok(opening) => match opening.await {
                    Ok(stream) => Some(stream),
                    Err(e) => {
                        debug!("video stream refused: {e}");
                        None
                    }
                },
                Err(e) => {
                    debug!("video stream open ended: {e}");
                    close_frame(None, frame.take(), done).await;
                    return;
                }
            };
        }
        // No stream: the frame's opening failed or an earlier write did;
        // drop the rest of this frame, the viewer requests a keyframe.
        let Some(current) = stream.as_mut() else {
            continue;
        };
        let len = (packet.len() as u16).to_be_bytes();
        if current.write_all(&len).await.is_err() || current.write_all(&packet).await.is_err() {
            stream = None;
            continue;
        }
        if place.last {
            close_frame(stream.take(), frame.take(), done).await;
        }
    }
    close_frame(stream.take(), frame.take(), done).await;
}

/// FIN on a frame's stream (`finish`), and the frame reported to `done`.
async fn close_frame(
    stream: Option<SendStream>,
    frame: Option<u32>,
    done: Option<&mpsc::Sender<Written>>,
) {
    let delivery = match (&stream, done) {
        (Some(stream), Some(_)) => {
            let stopped = stream.quic_stream().stopped();
            // Ok(None): finished and every byte acked; Ok(Some(_)): the viewer stopped it
            Some(Box::pin(async move { matches!(stopped.await, Ok(None)) })
                as Pin<Box<dyn Future<Output = bool> + Send>>)
        }
        _ => None,
    };
    finish(stream).await;
    if let (Some(done), Some(frame)) = (done, frame) {
        let _ = done.try_send((frame, delivery));
    }
}

/// Send FIN on a frame stream. `shutdown` is quinn's synchronous `finish`;
/// wtransport's `SendStream::finish` would wait for the peer's ack, one RTT
/// per frame.
pub(super) async fn finish(stream: Option<SendStream>) {
    if let Some(mut stream) = stream {
        let _ = stream.shutdown().await;
    }
}
