//! A sharer's video in: its share's and its camera's frames, each on a stream of its own, read
//! in the order they came, the two kinds side by side.
//!
//! Side by side, because a share frame that came whole must not wait here for a camera frame
//! whose stream opened before it: that one's bytes may be lost and on their way again, or wait
//! behind the share's own at a congested sender, which sends its camera at a lower priority.
//! Within a kind one frame is read after another, since a viewer's admission and its stream
//! writer take a stream's frames whole, one at a time.

use std::collections::{BTreeMap, BTreeSet};

use voipc_protocol::video::VIDEO_HEADER_SIZE;
use wtransport::RecvStream;

use super::*;

/// Frames of one kind that may wait for their reader: as many as a sharer may have streams open
/// (`max_concurrent_uni_streams` in `quic.rs`), so the task that sorts them never waits for one
/// kind's reader while the other's frames come.
const WAITING: usize = 24;

/// What a frame's stream starts with: its first fragment's length prefix and header.
type Head = [u8; 2 + VIDEO_HEADER_SIZE];

/// One frame's stream, its `Head` read off it.
struct Incoming {
    head: Head,
    stream: RecvStream,
}

/// A sharer's video: one unidirectional stream per frame, each fragment
/// prefixed with its u16-BE length. Each fragment is relayed as soon as it
/// arrives — waiting for the frame's FIN would add its whole transmission time
/// to the viewers' latency.
pub(in crate::web) async fn pump_video_in(
    connection: &Connection,
    session_id: SessionId,
    state: &ServerState,
) {
    // Most connections never share: what reads one is made at its first frame
    let Some(first) = accept(connection).await else {
        return;
    };
    let (share_tx, share_rx) = mpsc::channel(WAITING);
    let (camera_tx, camera_rx) = mpsc::channel(WAITING);
    let sort = async move {
        let mut order = Order::default();
        let mut naming = JoinSet::new();
        let mut came = Some(first);
        loop {
            if let Some(stream) = came.take() {
                let at = order.came();
                naming.spawn(async move { (at, name(stream).await) });
            }
            let (at, named) = tokio::select! {
                stream = accept(connection) => match stream {
                    Some(stream) => {
                        came = Some(stream);
                        continue;
                    }
                    None => return,
                },
                Some(Ok(named)) = naming.join_next() => named,
            };
            for (frame, incoming) in order.named(at, named) {
                let reader = if frame.stream.is_camera() {
                    &camera_tx
                } else {
                    &share_tx
                };
                if reader.send(incoming).await.is_err() {
                    return;
                }
            }
        }
    };
    tokio::join!(
        sort,
        read_frames(share_rx, session_id, state),
        read_frames(camera_rx, session_id, state),
    );
}

/// The next stream; none once the connection is gone. Cancel-safe, as wtransport's own is.
async fn accept(connection: &Connection) -> Option<RecvStream> {
    connection
        .accept_uni()
        .await
        .inspect_err(|e| debug!("video stream accept ended: {e}"))
        .ok()
}

/// Which frame a stream carries. None if it ended before it said: that frame is lost.
async fn name(mut stream: RecvStream) -> Option<(FrameKey, Incoming)> {
    let mut head: Head = [0; 2 + VIDEO_HEADER_SIZE];
    stream.read_exact(&mut head).await.ok()?;
    let frame = FrameKey::of(&head[2..])?;
    Some((frame, Incoming { head, stream }))
}

/// Relays the fragments of one kind's frames, one frame after another.
async fn read_frames(
    mut frames: mpsc::Receiver<Incoming>,
    session_id: SessionId,
    state: &ServerState,
) {
    // Made at the first frame: a share without a camera, or a camera without a share, is the rule
    let mut chunk = Vec::new();
    while let Some(Incoming { head, mut stream }) = frames.recv().await {
        chunk.resize(16 * 1024, 0);
        chunk[..head.len()].copy_from_slice(&head);
        let mut read = head.len();
        let mut reader = RecordReader::default();
        let mut total: u64 = 0;
        loop {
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
            // Err = reset by the sharer: the frame is lost, viewers request a
            // keyframe. Dropping the stream stops the peer for the size cap.
            read = match stream.read(&mut chunk).await {
                Ok(Some(n)) => n,
                Ok(None) | Err(_) => break,
            };
        }
    }
}

/// The order frames are read in: within a kind, as their streams came. A stream that has not
/// named its frame yet may be of either kind, so what came after it waits until it has, except
/// the frame that follows the last one of its kind: nothing can be missing before that one.
struct Order<T> {
    /// Streams that came so far: each one's place.
    came: u64,
    /// The places of those that have not named their frame.
    unnamed: BTreeSet<u64>,
    share: Lane<T>,
    camera: Lane<T>,
}

/// One kind's frames that wait for their turn, by place, and the last one that got it.
struct Lane<T> {
    waiting: BTreeMap<u64, (FrameKey, T)>,
    last: Option<u32>,
}

impl<T> Default for Order<T> {
    fn default() -> Self {
        let lane = || Lane {
            waiting: BTreeMap::new(),
            last: None,
        };
        Self {
            came: 0,
            unnamed: BTreeSet::new(),
            share: lane(),
            camera: lane(),
        }
    }
}

impl<T> Order<T> {
    /// A stream came: its place.
    fn came(&mut self) -> u64 {
        let at = self.came;
        self.came += 1;
        self.unnamed.insert(at);
        at
    }

    /// The stream at `at` carries `frame` (None: it ended without a word). The frames whose
    /// turn it is now, in order.
    fn named(&mut self, at: u64, frame: Option<(FrameKey, T)>) -> Vec<(FrameKey, T)> {
        self.unnamed.remove(&at);
        if let Some((frame, stream)) = frame {
            let lane = if frame.stream.is_camera() {
                &mut self.camera
            } else {
                &mut self.share
            };
            lane.waiting.insert(at, (frame, stream));
        }
        let unnamed = self.unnamed.first().copied();
        let mut turn = Vec::new();
        for lane in [&mut self.share, &mut self.camera] {
            while let Some(next) = lane.next(unnamed) {
                turn.push(next);
            }
        }
        turn
    }
}

impl<T> Lane<T> {
    /// The next frame whose turn it is, `unnamed` being the first stream that has not named its.
    fn next(&mut self, unnamed: Option<u64>) -> Option<(FrameKey, T)> {
        let follows = self.last.map(|last| last.wrapping_add(1));
        let (&at, _) = self
            .waiting
            .iter()
            .find(|(_, (frame, _))| Some(frame.id) == follows)
            .or_else(|| {
                let first = self.waiting.first_key_value();
                first.filter(|(&at, _)| unnamed.is_none_or(|unnamed| at < unnamed))
            })?;
        let next = self.waiting.remove(&at)?;
        self.last = Some(next.0.id);
        Some(next)
    }
}

#[cfg(test)]
mod tests;
