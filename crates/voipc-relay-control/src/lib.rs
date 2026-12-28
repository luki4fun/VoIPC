//! A connection's control messages on their way to its writer task.
//!
//! Bounded by bytes, not by messages. A join is told to everybody, so a server's
//! worth of people joining at once (after a restart, say) is that many small
//! messages for every connection within a moment. A limit of 256 messages dropped
//! the rest without a word, and a member missing from a roster never gets anybody's
//! keys. Memory is what the limit is for, and 16 MiB is what 256 of the largest
//! frame came to.
//!
//! Past that a client is not reading, and its connection ends. It does not lose
//! messages quietly: it could not tell what it missed from what never happened,
//! while a reconnect gives it the whole state again.
//!
//! All the queues of a relay share a `Room` too: many connections that read nothing, each
//! within its own limit, would else hold more than the machine has.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use tracing::warn;
use voipc_protocol::codec::MAX_MSG_SIZE;

/// What a waiting message counts beside its bytes: the queue keeps some for each, so a
/// flood of tiny ones is counted too.
const MESSAGE_OVERHEAD: usize = 64;

/// What one connection may have waiting for its writer.
pub const MAX_QUEUED_BYTES: usize = 256 * (MAX_MSG_SIZE as usize + MESSAGE_OVERHEAD);

/// What a connection may have waiting however it reads: past it, one whose writer took
/// nothing for `STALL` ends, and so does every one while the relay's `Room` is full.
pub const MODEST_BYTES: usize = 1024 * 1024;

/// How long a writer may take nothing with more than `MODEST_BYTES` waiting. A message for
/// it is what finds out, and the keepalive brings one a minute.
pub const STALL: Duration = Duration::from_secs(30);

/// Why a message was not queued.
#[derive(Debug, PartialEq, Eq)]
pub enum ControlError {
    /// Over what the connection may have waiting: it has been told to end.
    Overflow,
    /// The connection is over, or not started yet.
    Closed,
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ControlError::Overflow => {
                "control queue full (client not reading): ending its connection"
            }
            ControlError::Closed => "control queue closed",
        })
    }
}

impl std::error::Error for ControlError {}

/// What the queues of one relay hold together. A broadcast is counted at every recipient,
/// though they share its bytes.
pub struct Room {
    held: AtomicUsize,
    most: usize,
}

impl Room {
    /// Room for `max_users` connections: 256 KiB each, 256 MiB at least.
    pub fn for_users(max_users: u32) -> Arc<Room> {
        Self::of((max_users as usize * 256 * 1024).max(256 * 1024 * 1024))
    }

    pub fn of(most: usize) -> Arc<Room> {
        Arc::new(Room {
            held: AtomicUsize::new(0),
            most,
        })
    }

    /// The bytes waiting in all of its queues.
    pub fn held(&self) -> usize {
        self.held.load(Ordering::Relaxed)
    }
}

/// What both halves of a queue know of it.
struct Queue {
    queued: AtomicUsize,
    /// When the writer last took a message, or the first came to an empty queue: ms since
    /// `start`.
    moved: AtomicU64,
    start: Instant,
    room: Arc<Room>,
}

impl Queue {
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// Whether `queued` bytes are more than this connection may have waiting.
    fn over(&self, queued: usize) -> bool {
        queued > MAX_QUEUED_BYTES
            || (queued > MODEST_BYTES
                && (self.room.held() > self.room.most
                    || self
                        .now()
                        .saturating_sub(self.moved.load(Ordering::Relaxed))
                        > STALL.as_millis() as u64))
    }
}

/// A message on its way, counted until it is taken or dropped with its queue.
struct Waiting {
    data: Bytes,
    queue: Arc<Queue>,
}

impl Waiting {
    fn cost(&self) -> usize {
        self.data.len() + MESSAGE_OVERHEAD
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let cost = self.cost();
        self.queue.queued.fetch_sub(cost, Ordering::Relaxed);
        self.queue.room.held.fetch_sub(cost, Ordering::Relaxed);
    }
}

/// The sending half, one clone per place that talks to the connection.
#[derive(Clone)]
pub struct ControlTx {
    tx: mpsc::UnboundedSender<Waiting>,
    queue: Arc<Queue>,
    /// The connection's own close handle (`UserSession::close`).
    close: Arc<Notify>,
    /// Told once: a client past its budget stays past it until its connection ends.
    overflowed: Arc<AtomicBool>,
}

/// The writer task's half.
pub struct ControlRx {
    rx: mpsc::UnboundedReceiver<Waiting>,
    queue: Arc<Queue>,
}

/// A queue for the connection that `close` ends, counted in no other's room.
pub fn control_queue(close: Arc<Notify>) -> (ControlTx, ControlRx) {
    control_queue_in(&Room::of(usize::MAX), close)
}

/// A queue for the connection that `close` ends, counted in the relay's `room`.
pub fn control_queue_in(room: &Arc<Room>, close: Arc<Notify>) -> (ControlTx, ControlRx) {
    let (tx, rx) = mpsc::unbounded_channel();
    let queue = Arc::new(Queue {
        queued: AtomicUsize::new(0),
        moved: AtomicU64::new(0),
        start: Instant::now(),
        room: room.clone(),
    });
    (
        ControlTx {
            tx,
            queue: queue.clone(),
            close,
            overflowed: Arc::default(),
        },
        ControlRx { rx, queue },
    )
}

impl ControlTx {
    /// What a session holds until its connection's writer task is up: anything
    /// sent to it goes nowhere, and the first roster the writer sends has it all.
    pub fn placeholder() -> ControlTx {
        control_queue(Arc::default()).0
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Tests: what is queued that the writer has not taken yet.
    #[cfg(any(test, feature = "test-support"))]
    pub fn queued_bytes(&self) -> usize {
        self.queue.queued.load(Ordering::Relaxed)
    }

    /// Never waits: callers hold shard guards of the session map. A broadcast hands
    /// every recipient a clone of one `Bytes`, not a copy.
    pub fn try_send(&self, data: Bytes) -> Result<(), ControlError> {
        let queue = &self.queue;
        let cost = data.len() + MESSAGE_OVERHEAD;
        let before = queue.queued.fetch_add(cost, Ordering::Relaxed);
        queue.room.held.fetch_add(cost, Ordering::Relaxed);
        // Counted from here on, and given back wherever it is dropped
        let msg = Waiting {
            data,
            queue: queue.clone(),
        };
        if before == 0 {
            queue.moved.store(queue.now(), Ordering::Relaxed);
        }
        if queue.over(before + cost) {
            if !self.overflowed.swap(true, Ordering::Relaxed) {
                warn!("a client stopped reading its control messages: ending its connection");
                self.close.notify_one();
            }
            return Err(ControlError::Overflow);
        }
        self.tx.send(msg).map_err(|_| ControlError::Closed)
    }
}

impl ControlRx {
    pub async fn recv(&mut self) -> Option<Bytes> {
        let msg = self.rx.recv().await?;
        self.queue.moved.store(self.queue.now(), Ordering::Relaxed);
        Some(msg.data.clone())
    }
}

/// Encode `msg` and queue it for `tx`'s writer. An error is a message too long to frame
/// (logged here) or a connection that is no longer reading.
pub fn send_msg(
    tx: &ControlTx,
    msg: &voipc_protocol::messages::ServerMessage,
) -> anyhow::Result<()> {
    let data = voipc_protocol::codec::encode_server_msg(msg).inspect_err(|e| {
        // Every caller discards this Result, and for the ordinary reason —
        // a client that has stopped reading is not our problem. A message too
        // long to frame is a different thing: we built it, nobody asked for it
        // to be dropped, and the symptom at the other end is a channel list or
        // a key bundle that simply never arrives.
        warn!("refusing to send a message that cannot be framed: {e}");
    })?;
    Ok(tx.try_send(data.into())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn small_messages_wait_their_turn_however_many_there_are() {
        let (tx, mut rx) = control_queue(Arc::default());
        for i in 0..100_000u32 {
            tx.try_send(Bytes::copy_from_slice(&i.to_le_bytes()))
                .unwrap();
        }
        for i in 0..100_000u32 {
            assert_eq!(
                rx.recv().await.unwrap(),
                i.to_le_bytes()[..],
                "in order, none lost"
            );
        }
        assert_eq!(tx.queued_bytes(), 0);
    }

    #[tokio::test]
    async fn past_the_budget_the_connection_is_told_to_end_and_nothing_queued_is_lost() {
        let close = Arc::new(Notify::new());
        let (tx, mut rx) = control_queue(close.clone());
        let frame = Bytes::from(vec![0u8; MAX_MSG_SIZE as usize]);
        for _ in 0..256 {
            tx.try_send(frame.clone()).unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(20), close.notified())
                .await
                .is_err(),
            "exactly the budget is within it"
        );
        assert_eq!(
            tx.try_send(Bytes::from_static(&[0])),
            Err(ControlError::Overflow)
        );
        tokio::time::timeout(Duration::from_secs(1), close.notified())
            .await
            .expect("told to end");
        for _ in 0..256 {
            assert_eq!(rx.recv().await.unwrap().len(), frame.len());
        }
        assert_eq!(tx.queued_bytes(), 0, "a refused message is not counted");
    }

    #[tokio::test]
    async fn what_was_read_makes_room_again() {
        let (tx, mut rx) = control_queue(Arc::default());
        let frame = Bytes::from(vec![0u8; MAX_MSG_SIZE as usize]);
        for _ in 0..256 {
            tx.try_send(frame.clone()).unwrap();
        }
        rx.recv().await.unwrap();
        tx.try_send(frame).unwrap();
    }

    #[test]
    fn a_queue_nobody_reads_says_closed_and_counts_nothing() {
        let tx = ControlTx::placeholder();
        assert_eq!(
            tx.try_send(Bytes::from(vec![0; 10])),
            Err(ControlError::Closed)
        );
        assert_eq!(tx.queued_bytes(), 0);
    }

    /// A writer that takes nothing ends once it has more than a modest amount waiting. One
    /// that takes, however slowly, does not, and time spent with nothing waiting is no stall.
    #[tokio::test(start_paused = true)]
    async fn a_client_that_reads_nothing_for_half_a_minute_is_told_to_end() {
        let frame = Bytes::from(vec![0u8; 64 * 1024]);
        for reads in [false, true] {
            let (tx, mut rx) = control_queue(Arc::default());
            tokio::time::advance(Duration::from_secs(600)).await;
            for _ in 0..32 {
                tx.try_send(frame.clone()).expect("the queue was empty");
            }
            tokio::time::advance(STALL - Duration::from_secs(1)).await;
            tx.try_send(frame.clone()).expect("not that long yet");
            if reads {
                rx.recv().await.unwrap();
            }
            tokio::time::advance(Duration::from_secs(2)).await;
            let last = tx.try_send(frame.clone());
            if reads {
                last.expect("it reads");
            } else {
                assert_eq!(last, Err(ControlError::Overflow));
                tokio::time::timeout(Duration::from_secs(1), tx.close.notified())
                    .await
                    .expect("told to end");
            }
        }
        // Little enough to wait for a sleeping phone
        let (tx, _rx) = control_queue(Arc::default());
        tx.try_send(frame.clone()).unwrap();
        tokio::time::advance(2 * STALL).await;
        tx.try_send(frame).expect("a modest queue may wait");
    }

    /// While the relay's queues hold more than their room, a connection keeps a modest amount
    /// and no more; what a connection that ended had waiting is given back.
    #[tokio::test]
    async fn a_full_room_ends_the_long_queues_and_leaves_the_short_ones() {
        let room = Room::of(4 * MODEST_BYTES);
        let frame = Bytes::from(vec![0u8; 64 * 1024]);
        let (hoards, rx) = control_queue_in(&room, Arc::default());
        let (reads, _rx) = control_queue_in(&room, Arc::default());
        let sent = (0..256)
            .take_while(|_| hoards.try_send(frame.clone()).is_ok())
            .count();
        assert!(
            (60..=64).contains(&sent),
            "ended at the room, not at 16 MiB: {sent}"
        );
        assert!(room.held() > 3 * MODEST_BYTES);
        reads
            .try_send(frame.clone())
            .expect("a short queue goes on");
        drop(rx);
        assert_eq!(room.held(), reads.queued_bytes(), "given back");
        assert_eq!(hoards.try_send(frame), Err(ControlError::Closed));
        assert_eq!(room.held(), reads.queued_bytes());
    }
}
