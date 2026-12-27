//! Our camera's frames on their way to the relay (1.17): when one may go (it yields to the share,
//! rule 6) and how it goes, each on a QUIC stream of its own under the share's priority, or
//! into the TCP fallback's video lane only once it is empty and the socket shows no queue (its
//! pings, `probe.rs`). The browser's `cameraRoom` and `sendCameraFrame`
//! (web/backend/transport.ts).

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tracing::{info, warn};
use voipc_protocol::voice::VoicePacket;
use voipc_share::camera::ACK_MARGIN_MS;
use voipc_share::camera_send::CameraSink;
use wtransport::Connection;

use super::probe::TunnelProbes;
use crate::network::VideoInFlight;

/// The relay grants a sender this many frame streams at once (`FRAME_STREAMS_GRANTED`)...
const FRAME_STREAMS_GRANTED: usize = 21;
/// ...of which a camera frame always leaves the share this many (`KEY_RESERVE`, cam-a review F5).
const KEY_RESERVE: usize = 4;
/// A camera stream goes under the share's (0): QUIC sends the share's bytes first (`sendOrder`
/// -1 in the browser).
const CAMERA_PRIORITY: i32 = -1;
/// Whole frames waiting for the camera's sender task at most: those one call of the encoder gives (a
/// phone's gives several after it was late). They count as on their way (`room`).
pub(crate) const FRAMES_QUEUED: usize = voipc_share::camera::IN_FLIGHT_MAX;

/// How the camera's frames leave this connection.
#[derive(Clone)]
pub(crate) enum Way {
    /// QUIC streams: the relay's stream grant counts.
    Streams,
    /// The TCP fallback.
    Tunnel(Tunnel),
}

/// The TCP fallback's side of the camera: its video lane and how long the socket holds video.
#[derive(Clone)]
pub(crate) struct Tunnel {
    /// The tunnel's video lane (its own queue, shared with the share).
    pub(crate) lane: mpsc::Sender<Vec<u8>>,
    /// The socket's queue, timed by pings while the camera sends.
    pub(crate) probes: Arc<TunnelProbes>,
    /// Where a ping goes: the voice lane, as the keepalive's (`latency_task`).
    pub(crate) pings: mpsc::Sender<Vec<u8>>,
    pub(crate) session_id: u32,
}

impl Tunnel {
    /// Whether a camera frame may go: the lane empty (what the share put there went into the
    /// socket) and the socket holding no more than the camera's ack margin of video ahead of a
    /// ping, as a camera frame acked that late is on QUIC; a ping is sent when one is due.
    fn room(&self, now: Instant) -> bool {
        if self.probes.due(now) {
            let stamp = crate::screenshare::epoch_ms() as u32;
            if self
                .pings
                .try_send(VoicePacket::ping(self.session_id, stamp).to_bytes())
                .is_ok()
            {
                self.probes.sent(stamp, now);
            }
        }
        self.lane.capacity() == self.lane.max_capacity()
            && self.probes.wait(now) <= Duration::from_millis(ACK_MARGIN_MS)
    }
}

/// The camera's sink on one connection.
#[derive(Clone)]
pub(crate) struct CameraLane {
    /// Whole frames to the sender task.
    pub(crate) tx: mpsc::Sender<Vec<Vec<u8>>>,
    /// The share's fragments to its sender task: while any wait, the camera waits.
    pub(crate) share_tx: mpsc::Sender<Vec<u8>>,
    /// The share's frames written and not yet delivered.
    pub(crate) share_in_flight: Arc<VideoInFlight>,
    /// Ours.
    pub(crate) in_flight: Arc<VideoInFlight>,
    pub(crate) way: Way,
}

impl CameraLane {
    /// Our frames on their way: written and not yet delivered, or still in our own queue.
    fn on_their_way(&self) -> usize {
        self.in_flight.count() + self.queued()
    }

    /// Frames our sender task has not taken yet.
    fn queued(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }

    /// Whether one more camera stream leaves the share [`KEY_RESERVE`] of the relay's grant.
    fn granted(&self) -> bool {
        self.share_in_flight.count() + self.on_their_way() + 1 + KEY_RESERVE
            <= FRAME_STREAMS_GRANTED
    }
}

/// Whether `there` holds within a few milliseconds. An encoder that takes a picture's whole time
/// asks for the next one right after its frame was handed over, before the tasks that take it to
/// the socket have run: refused then, a slow phone's camera stepped down on a good link.
pub(super) fn soon(there: impl Fn() -> bool) -> bool {
    (0..5).any(|again| {
        if again > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        there()
    })
}

impl CameraSink for CameraLane {
    fn room(&self, cap: usize) -> bool {
        // The share's fragments wait for its sender: not those of a frame handed over just now,
        // which a camera in step with the share would meet at every picture
        if !soon(|| self.share_tx.capacity() == self.share_tx.max_capacity()) {
            return false;
        }
        // A frame of the share's, or of ours, not delivered a round trip and 50 ms after it
        // was written: the link shows a queue
        let now = Instant::now();
        if self.share_in_flight.waits(now) || self.in_flight.waits(now) {
            return false;
        }
        match &self.way {
            Way::Streams => self.on_their_way() < cap && self.granted(),
            // The tunnel's lane empty and its socket not queued (on Linux TCP_NOTSENT_LOWAT
            // keeps the kernel's part small too; on Windows only the pings tell)
            Way::Tunnel(tunnel) => soon(|| self.queued() == 0 && tunnel.room(Instant::now())),
        }
    }

    fn least_rtt_ms(&self) -> Option<u64> {
        self.in_flight
            .least_rtt()
            .or_else(|| self.share_in_flight.least_rtt())
            .map(|d| d.as_millis() as u64)
    }

    fn send(&self, fragments: Vec<Vec<u8>>) -> bool {
        self.tx.try_send(fragments).is_ok()
    }
}

/// Camera frames → one QUIC stream each at [`CAMERA_PRIORITY`], each fragment prefixed with its
/// u16-BE length, as the share's (`send::video_stream_sender_task`). A frame is in `in_flight`
/// from its stream's FIN until all of it is acked.
pub(crate) async fn camera_stream_task(
    connection: Connection,
    mut rx: mpsc::Receiver<Vec<Vec<u8>>>,
    in_flight: Arc<VideoInFlight>,
) {
    while let Some(frame) = rx.recv().await {
        in_flight.saw_rtt(connection.quic_connection().rtt());
        let mut stream = match connection.open_uni().await {
            Ok(opening) => match opening.await {
                Ok(stream) => stream,
                Err(e) => {
                    warn!("camera stream refused: {e}");
                    continue;
                }
            },
            Err(e) => {
                info!("camera stream open ended: {e}");
                return;
            }
        };
        stream.set_priority(CAMERA_PRIORITY);
        let mut whole = true;
        for fragment in &frame {
            let len = (fragment.len() as u16).to_be_bytes();
            if stream.write_all(&len).await.is_err() || stream.write_all(fragment).await.is_err() {
                whole = false;
                break;
            }
        }
        if whole {
            super::super::send::finish_frame(Some(stream), &in_flight).await;
        }
    }
}

/// Camera frames → the TCP fallback's video lane, whole: the room check let a frame in only
/// while the lane was empty, so its fragments go behind what the share put there.
pub(crate) async fn camera_tunnel_task(
    lane: mpsc::Sender<Vec<u8>>,
    mut rx: mpsc::Receiver<Vec<Vec<u8>>>,
) {
    while let Some(frame) = rx.recv().await {
        for fragment in frame {
            if lane.send(fragment).await.is_err() {
                return;
            }
        }
    }
}
