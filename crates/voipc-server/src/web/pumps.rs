//! A session's media: voice and position datagrams in and out, video streams from a sharer
//! and to its viewers, and keyframe requests.

use super::*;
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

/// Who `pump_media_out` asks for the keyframe that ends a drop.
pub(crate) enum KeyframeHook {
    /// A relay's viewer: the sharer, through its session, within the share's
    /// budget (`ServerState::relay_keyframe_request`).
    Core(Arc<ServerState>),
    /// An edge's viewer: the edge, which asks its core
    /// (`EdgeMsg::KeyframeWanted`).
    #[allow(dead_code, reason = "the edge role (edge.rs) makes it")]
    Edge(Arc<dyn Fn(SessionId) + Send + Sync>),
}

impl KeyframeHook {
    /// Whether the ask went on (the core's share budget may refuse it; an edge merges its
    /// asks itself).
    pub(super) fn ask(&self, sharer: SessionId) -> bool {
        match self {
            Self::Core(state) => state.relay_keyframe_request(sharer),
            Self::Edge(ask) => {
                ask(sharer);
                true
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
/// keyframe a drop asks for is that viewer's ask, within its gap (`video_link`).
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
    while let Some(packet) = media_rx.recv().await {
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
                if !admission.admit(&packet, video_tx.capacity(), behind) {
                    // A frame refused for the viewer, for its sharer's link counts (row 4.6)
                    if let (true, Some(link)) = (starts, &link) {
                        link.dropped(now);
                    }
                    // A drop just started. From here the viewer receives
                    // nothing to notice the gap by, so it cannot ask for the
                    // keyframe that ends it: ask the sharer on its behalf.
                    // The session id was checked against the sender on the
                    // way in (media::handle_packet).
                    if !dropping && admission.await_key {
                        let sharer =
                            u32::from_be_bytes([packet[1], packet[2], packet[3], packet[4]]);
                        match &link {
                            Some(link) => {
                                link.ask_keyframe(sharer, now, || hook.ask(sharer));
                            }
                            None => {
                                hook.ask(sharer);
                            }
                        }
                    }
                    continue;
                }
                if let (true, Some(link)) = (starts, &link) {
                    link.admitted(frame_id(&packet), now);
                }
                if let Err(mpsc::error::TrySendError::Closed(_)) = video_tx.try_send(packet) {
                    return;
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

/// Whole-frame admission of video fragments into one viewer's stream queue.
///
/// Dropping single fragments on a full queue cost the viewer the frame anyway
/// and let every delta after it through to be discarded on arrival. A frame
/// is now let in on its first fragment only if all of it fits; after a
/// refusal, deltas are refused until the keyframe they all depend on. Deltas
/// also leave room for a whole keyframe, so the one that ends a drop is never
/// refused for a queue the deltas filled.
///
/// By time too (1.16, row 4.2): a delta is refused while its viewer is behind
/// (`ViewerLink::behind`: its path is queued, its round trip 300 ms over its least, and its
/// oldest frame not yet delivered waits more than 250 ms past that least), so a viewer whose
/// link is smaller than the share loses frames instead of filling its link's queue, where its
/// voice waits too. A keyframe is never refused for that: it is what ends a drop.
#[derive(Default)]
pub(crate) struct VideoAdmission {
    /// (frame_id, admitted) of the frame being queued.
    current: Option<(u32, bool)>,
    /// A frame was refused: nothing decodes again before a keyframe.
    await_key: bool,
}

impl VideoAdmission {
    /// `start_on_key`: refuse deltas until the first keyframe, as after a
    /// refusal.
    pub(crate) fn new(start_on_key: bool) -> Self {
        Self {
            current: None,
            await_key: start_on_key,
        }
    }

    /// `room` is the free space in the queue, in fragments; `behind` says whether the
    /// viewer is behind, asked only of a delta that would be let in otherwise. Reads only
    /// `frame_id` (bytes 5..9) and `fragment_count` (byte 10), like `FrameGrouper`.
    pub(crate) fn admit(
        &mut self,
        packet: &[u8],
        room: usize,
        behind: impl FnOnce() -> bool,
    ) -> bool {
        if packet.len() < VIDEO_HEADER_SIZE {
            return false;
        }
        let frame_id = frame_id(packet);
        if let Some((id, admitted)) = self.current {
            if id == frame_id {
                return admitted;
            }
        }
        let key = packet[0] == 0x14;
        let need = packet[10] as usize + if key { 0 } else { MAX_FRAGMENTS_PER_FRAME };
        let admitted = (key || !self.await_key) && room >= need && (key || !behind());
        self.await_key = !admitted;
        self.current = Some((frame_id, admitted));
        admitted
    }

    /// Whether `packet` starts a frame this admission has not decided yet.
    pub(crate) fn starts_frame(&self, packet: &[u8]) -> bool {
        packet.len() >= VIDEO_HEADER_SIZE
            && self.current.is_none_or(|(id, _)| id != frame_id(packet))
    }
}

/// A video fragment's frame id (header bytes 5..9); the caller checked its length.
fn frame_id(packet: &[u8]) -> u32 {
    u32::from_be_bytes([packet[5], packet[6], packet[7], packet[8]])
}

/// Video fragments → one unidirectional stream per frame, each fragment
/// prefixed with its u16-BE length (fragments exceed the datagram MTU).
///
/// `link`: a viewer's (not an edge's feed): each frame is reported to it once its stream is
/// fully acked or given up, in the order written (`ViewerLink::delivered`), which is what
/// its admission judges it behind by.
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
    let (done_tx, mut done_rx) = mpsc::channel::<Written>(MAX_UNREPORTED);
    let write = async move {
        write_frames(&connection, &mut video_rx, Some(&done_tx)).await;
    };
    // In order: a frame counts as delivered only once every frame before it is, so the
    // link's oldest frame in flight is the oldest one not delivered
    let watch = async {
        while let Some((frame, delivery)) = done_rx.recv().await {
            if let Some(delivery) = delivery {
                delivery.await;
            }
            link.delivered(frame);
        }
    };
    tokio::join!(write, watch);
}

/// A frame's stream as `write_frames` left it: its frame id, and what completes when all of
/// it is acked (None: no stream carried it, or the rest of it, so it is gone).
type Written = (u32, Option<Pin<Box<dyn Future<Output = ()> + Send>>>);

/// Frames written and not yet watched at most; past it a report is skipped, and the next
/// one clears it from the link (`ViewerLink::delivered`).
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
            Some(Box::pin(async move {
                let _ = stopped.await;
            }) as Pin<Box<dyn Future<Output = ()> + Send>>)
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
