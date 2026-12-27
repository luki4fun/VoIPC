//! One viewer's video link as the relay sees it (1.16, row 4.2): what one bad link may cost.
//!
//! A viewer whose downlink is smaller than the share used to have up to ~840 KB queued for it
//! (256 fragments in its video queue and quinn's 512 KiB send window), seconds of picture
//! behind and a full bottleneck queue its voice waited in; and each frame it lost asked the
//! sharer for a keyframe that every viewer paid for, one a second (FA-3 F6, F9). Here the
//! relay keeps that cost with the viewer, from what it handles anyway and never from the
//! picture, which it cannot read:
//! - **behind**: the frames given to the viewer's stream writer and not yet delivered (its
//!   QUIC streams fully acked), with when each was admitted, on the relay's own clock, and
//!   its connection's round trip. A viewer is behind when its path is queued (its round trip
//!   `QUEUED_OVER` over the least it had in the last `LEAST_RTT_WINDOW`) and its oldest such
//!   frame waits longer than `BEHIND_AFTER` past that least: its admission
//!   (`video_admission::VideoAdmission`) refuses deltas until it is not, and the keyframe after the drop
//!   starts it again. Both, because a frame
//!   alone can wait for other reasons a drop does not cure: a lossy link's retransmissions
//!   and a keyframe's own transfer on a link that carries the share (a drop there costs a
//!   freeze until the next keyframe, 4 s or more, which a first build that judged by age alone
//!   showed on the bench's capped row: 3 frames a second instead of 22-24).
//! - **keyframe asks**: whatever asks the sharer for a keyframe on a viewer's behalf (its own
//!   `RequestKeyframe`, its join, the relay's drop of its frames) costs the share one keyframe
//!   per gap, and the gap follows the path (`Gap`). While the path is held to its window (it
//!   cannot carry the share: each keyframe goes whole into it, and its voice waits behind
//!   that), or nothing tells (the TCP tunnel), the gap is `KEY_GAP_FIRST`, doubling to
//!   `KEY_GAP_MOST` while the viewer keeps asking. While it has room (a lossy link that carries
//!   the share), a viewer that lost a frame has its keyframe asked within `KEY_GAP_ROOM`, never
//!   doubled. The share's own budget (`UserSession::keyframe_relay_rate`) stays the outer
//!   bound, and an ask it refuses costs the viewer nothing: a keyframe asked for another viewer
//!   reaches this one too. A drop asks when it starts (`drop_waits`), and on a path with room
//!   as an app that waits for a keyframe does: again every `DROP_ASKS_EVERY` while it lasts,
//!   so a drop that starts while the gap is closed is asked for when it opens.
//!
//! - **dropped lately**: when the relay last refused or dropped a frame for the viewer's
//!   link (a drop's start, a keyframe with no room, a delta that waited too long); the frames
//!   that only wait for the keyframe a drop asked for say nothing of the link and do not count.
//!   With "behind", what its sharer is told of its viewers' links once a second (row 4.6,
//!   `ShareLinkSummary`): counts, never who.
//! - **window** (W3f): while the viewer's path shows a queue (`QUEUE_SHOWS`, and `HELD_FOR`
//!   after, or through a drop that came then until its keyframe is delivered: `DropHold`),
//!   the video bytes handed to its connection and not yet delivered stay within what
//!   the path carries in two least round trips plus `WINDOW_MARGIN` (`window`, `fits`). What
//!   it carries is measured from the same deliveries: each frame's bytes, and its delivery
//!   rate as TCP's rate sample takes it (the bytes delivered from just before all of the
//!   frame was handed over (`complete`) until its stream was acked, over that time), the most
//!   of the last `RATE_WINDOW`; each frame is reported as its own stream completes. A frame
//!   that does not fit waits at the relay, not in the connection, where the viewer's voice
//!   would queue behind it (`web::pump_media_out`); a delta that waited `BEHIND_AFTER` past
//!   the least round trip while more waits than the path delivered in that long is dropped
//!   (`wait_ends`, `cannot_carry`). Only where the writer reports deliveries (QUIC; the TCP
//!   tunnel's writer has no per-frame acks, and its kernel keeps at most `TCP_NOTSENT_LOWAT`
//!   unsent).
//!
//! - **cameras** (1.17): a viewer's cameras come over the same link. Their frames count in its
//!   flight and its rate (they are on its path), keyed by stream (`FrameKey`) so no camera's
//!   frame is taken for the share's; a camera's keyframe is none of the share's (it ends no
//!   drop hold and holds no wait), and a camera's drops and keyframe asks are counted per camera
//!   (`cameras`), never in the share's link counts or its gap: a share's loss never steps a
//!   camera, nor the other way round. They give way while the path is held if a share comes over
//!   it too (`share_lately`), or if it lately proved too small for them alone (`QUEUE_LASTS`,
//!   `QUEUE_DEEP`, `SMALL_FIRST`: the voice waits in their queue, which drains once they stop);
//!   else a round trip raised for a moment, as Wi-Fi's is many times a minute, stops none.
//!
//! The trade, said out loud: a viewer on a lossy link with room waits up to `KEY_GAP_ROOM` for
//! its next keyframe after a loss instead of ~1 s, and a viewer whose link cannot carry the
//! share sees a keyframe and what fits behind it in its window, then nothing until the next
//! keyframe the sharer sends anyway (another viewer's ask, its 30 s safety net), instead of
//! seconds-old picture. One rule for both did not do: a fixed 2 s gap with the drop's asks
//! again gave the bench's slow viewer a keyframe every 2 s and its voice came late 34-41 % of
//! the time, and 4 s doubling to 16 s froze the bench's lossy viewer of two for 6-16 s (W3f).
//! The gap is each viewer's own, not the share's: one viewer on a lossy link with room costs
//! the share up to one keyframe in `KEY_GAP_ROOM` (the bench's: 3-10 in 25 s), and two such
//! viewers up to one a second, the share's own budget (W5 review R1; no bench row has two).

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;
use tracing::debug;
use voipc_protocol::types::SessionId;

use crate::video_stream::FrameKey;

mod cameras;

/// A viewer is behind when its oldest frame not yet delivered was admitted longer ago than
/// this past its least round trip (FA-3 P6b: the bound is this plus the round trip) ...
pub const BEHIND_AFTER: Duration = Duration::from_millis(250);
/// ... and its round trip is this much over the least it had: its path holds a queue. Over
/// the share bench's capped link (6 Mbit/s, crossed twice) a watched share's round trip
/// rises 130-180 ms at its 95th percentile; a 1.5 Mbit/s viewer's by more than a second.
pub const QUEUED_OVER: Duration = Duration::from_millis(300);
/// The least round trip is the least of this long: a path whose round trip rose for good (a
/// QUIC migration onto a longer path, a VPN switched on) is that path from then on, not a
/// queue for ever. A viewer behind drains its queue while its deltas are refused, so a
/// queued path shows its least again well within it.
pub const LEAST_RTT_WINDOW: Duration = Duration::from_secs(30);
/// While a viewer's path cannot carry the share (`Gap::Held`), its ask for a keyframe after a
/// quiet spell may come this long after its last one ...
pub const KEY_GAP_FIRST: Duration = Duration::from_secs(4);
/// ... doubled on each ask of a viewer that kept asking, to this at most.
pub const KEY_GAP_MOST: Duration = Duration::from_secs(16);
/// A viewer that asks again within this of its gap's end kept asking (apps ask once a second
/// while they wait for a keyframe).
const KEPT_ASKING: Duration = Duration::from_secs(2);
/// While its path has room (`Gap::Room`), a viewer's asks cost its share one keyframe in this
/// long at most (each such viewer's own), and a viewer that lost a frame has its keyframe asked
/// within it (W3f: 4 s doubling to 16 s left the share bench's lossy viewer of two frozen 6-16 s).
pub const KEY_GAP_ROOM: Duration = Duration::from_secs(2);
/// While a drop lasts on a path with room, the relay asks on the viewer's behalf again this
/// often (as an app asks while it waits for a keyframe), each ask within the viewer's gap.
pub const DROP_ASKS_EVERY: Duration = Duration::from_secs(1);
/// A drop counts in the sharer's link counts for this long (`ShareLinkSummary.dropped`: "in
/// the last second").
pub const DROPPED_LATELY: Duration = Duration::from_secs(1);
/// Frames in flight tracked at most: a guard, the bound above keeps far fewer.
const MAX_IN_FLIGHT: usize = 1024;
/// A frame in flight that was never reported delivered (its report lost: more than
/// `web::MAX_UNREPORTED` frames waited for their acks) is forgotten this long after it went,
/// the relay's QUIC idle timeout.
const FORGET_AFTER: Duration = Duration::from_secs(30);
/// The window's margin over two least round trips at the path's rate: what a viewer's voice
/// may wait behind its video in its path's queue at most, once the window is full.
pub const WINDOW_MARGIN: Duration = Duration::from_millis(20);
/// A path shows a queue when its round trip is this much over its least: the share's video
/// waits in it (on the bench's slow viewer, a window's worth is about 65 ms) ...
pub const QUEUE_SHOWS: Duration = Duration::from_millis(50);
/// ... and its window holds for this long after it last did (keys and a full window show it
/// again well within it on a path that cannot carry the share).
pub const HELD_FOR: Duration = Duration::from_secs(2);
/// A share comes over this link while one of its frames came for the viewer, let in or refused,
/// in this long: a watched share sends one a second at least, a still screen's too. Past it the
/// share ended, the viewer closed it, or an edge carries it.
pub const SHARE_LATELY: Duration = Duration::from_secs(5);
/// A queue that shows for this long without a break is the path's own: it is too small for what
/// it is sent, and the viewer's voice waits in it. Wi-Fi raises a round trip for less.
pub const QUEUE_LASTS: Duration = Duration::from_secs(1);
/// ... or gets this deep, however short: a second of a camera's upper levels is more than the
/// voice behind it should wait on a path that cannot carry them, and Wi-Fi raises quinn's
/// smoothed round trip by less.
pub const QUEUE_DEEP: Duration = Duration::from_millis(100);
/// A path whose queue lasted counts as too small for its viewer's cameras for this long: in
/// that time they give way at the first sign of a queue, not only at one that lasts. They come
/// back `HELD_FOR` after it drained, so on a path that cannot carry them they fill it again
/// every few seconds ...
pub const SMALL_FIRST: Duration = Duration::from_secs(30);
/// ... doubled each time it proves too small again soon, to this at most.
pub const SMALL_MOST: Duration = Duration::from_secs(240);
/// The path's rate is the most it delivered over this long (TCP BBR's 10 round trips, at
/// least): a keyframe's delivery measures it best, and keys come every few seconds at least.
pub const RATE_WINDOW: Duration = Duration::from_secs(10);

/// One viewer's video link. Shared by its connection's media pumps (`web::pump_media_out`
/// admits and asks, `web::pump_video_streams` says what was delivered) and, for a viewer of
/// this relay, its session (`UserSession::video_link`), which its own keyframe asks go through.
#[derive(Default)]
pub struct ViewerLink {
    inner: Mutex<Inner>,
    /// Whose link: set once the connection's session is known.
    viewer: OnceLock<SessionId>,
    /// Woken on each delivery: a frame waiting for room may fit now.
    room: Notify,
}

#[derive(Default)]
struct Inner {
    /// The stream writer reports deliveries (QUIC): only then are frames tracked and is the
    /// viewer ever behind. The TCP tunnel's writer has no per-frame acks.
    tracked: bool,
    /// Frames admitted and not yet delivered, oldest first.
    in_flight: VecDeque<InFlight>,
    /// Their bytes.
    in_flight_bytes: u64,
    /// When the last keyframe handed over was delivered.
    key_delivered_at: Option<Instant>,
    /// The bytes delivered so far, and when the last were (or when a frame went into an
    /// empty path: the interval of a rate sample starts there).
    delivered: u64,
    delivered_at: Option<Instant>,
    /// The most the path delivered lately, in bytes a second.
    rate: Option<MostRate>,
    /// When the path last showed a queue (round trip `QUEUE_SHOWS` over its least).
    queued_at: Option<Instant>,
    /// Since when it shows it without a break and with no share over it.
    queued_since: Option<Instant>,
    /// When it last had shown it for `QUEUE_LASTS`, and for how long it counts as too small for
    /// cameras from then (`cameras_yield`).
    small: Option<(Instant, Duration)>,
    /// A drop that came while the path was held, until the keyframe that ends it is delivered.
    drop_hold: DropHold,
    /// When a share's frame last came for the viewer, let in or refused (`saw_share`).
    share_at: Option<Instant>,
    /// Acked frames lately: (when, bytes), oldest first (`cannot_carry`).
    recent: VecDeque<(Instant, u64)>,
    /// The least round trip its connection had lately, and its latest.
    least_rtt: Option<LeastRtt>,
    rtt: Option<Duration>,
    /// When the relay last refused or dropped a frame for the viewer's link.
    dropped_at: Option<Instant>,
    /// When the drop going on last asked for its keyframe (`drop_waits`).
    drop_asked: Option<Instant>,
    keys: KeyAsks,
    /// The last frame a fragment of which was dropped at the viewer's full media queue
    /// (`overflowed`).
    overflow_frame: Option<FrameKey>,
    /// Each camera it watches: its drops lately and its keyframe asks' gap (`cameras`).
    cameras: cameras::CameraLinks,
}

impl Inner {
    /// The least round trip lately, or none known.
    fn least(&self) -> Duration {
        self.least_rtt
            .as_ref()
            .map_or(Duration::ZERO, LeastRtt::least)
    }

    /// Whether the path is held to its window: it showed a queue in the last `HELD_FOR`, or a
    /// drop that came while it was held goes on (`DropHold`). Only while the share does: once it
    /// ended, the keyframe that would end the drop never comes, and the viewer's cameras would
    /// give way to nothing until it reconnects.
    fn held(&self, now: Instant) -> bool {
        (self.drop_hold != DropHold::Off && self.share_lately(now))
            || self
                .queued_at
                .is_some_and(|at| now.saturating_duration_since(at) < HELD_FOR)
    }

    /// Whether a share came over this link in the last `SHARE_LATELY`.
    fn share_lately(&self, now: Instant) -> bool {
        self.share_at
            .is_some_and(|at| now.saturating_duration_since(at) < SHARE_LATELY)
    }

    /// The gap the viewer's keyframe asks keep now: `Held` while its path is held to its window
    /// or its writer reports no deliveries to judge the path by (the TCP tunnel), else `Room`.
    fn gap(&self, now: Instant) -> Gap {
        if !self.tracked || self.held(now) {
            Gap::Held
        } else {
            Gap::Room
        }
    }

    /// A frame left the flight without being acked (stopped, given up, forgotten): if it was
    /// the keyframe a drop's hold waits for, the hold waits for the next one.
    fn lost(&mut self, frame: FrameKey) {
        if self.drop_hold == DropHold::Key(frame) {
            self.drop_hold = DropHold::Dropped;
        }
    }
}

/// A drop that came while the viewer's path was held to its window keeps it held until the
/// keyframe that ends the drop is delivered, and `HELD_FOR` after (W3f review R1). In the drop
/// nothing flows to the viewer, its path drains and shows no queue, and a hold that lapsed then
/// let that keyframe and every delta behind it into the connection unbounded: on the bench's
/// slow viewer the sharer's voice came late 12-14 % of the time, all of it in the seconds after
/// those keyframes.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum DropHold {
    /// No drop holds the path.
    #[default]
    Off,
    /// A drop goes on: no keyframe was handed over since it began.
    Dropped,
    /// The keyframe that ends it is in flight.
    Key(FrameKey),
}

/// A frame handed to the viewer's connection and not yet delivered.
struct InFlight {
    id: FrameKey,
    /// A share's keyframe (a camera's counts as none, `admitted`).
    key: bool,
    /// When it was handed over, on the relay's clock.
    at: Instant,
    bytes: u64,
    /// `Inner::delivered` and `delivered_at` when it was handed over: its rate sample.
    delivered: u64,
    delivered_at: Instant,
}

impl ViewerLink {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session this link carries video to, once authenticated.
    pub fn set_viewer(&self, viewer: SessionId) {
        let _ = self.viewer.set(viewer);
    }

    #[cfg(test)]
    pub fn viewer(&self) -> Option<SessionId> {
        self.viewer.get().copied()
    }

    /// The stream writer will say what it delivered (`delivered`): frames are tracked from now.
    pub fn track_deliveries(&self) {
        self.lock().tracked = true;
    }

    /// The connection's round trip `now` (quinn's smoothed one); the least of the last
    /// `LEAST_RTT_WINDOW` is kept too.
    pub fn saw_rtt(&self, rtt: Duration, now: Instant) {
        let mut inner = self.lock();
        match &mut inner.least_rtt {
            Some(least) => least.saw(rtt, now),
            None => inner.least_rtt = Some(LeastRtt::new(rtt, now)),
        }
        // The same to the nanosecond, with no frame on its way: nobody measured it again. In a
        // silent call the refused cameras' frames would show an old queue for up to 30 s
        let stale = inner.rtt == Some(rtt) && inner.in_flight.is_empty();
        inner.rtt = Some(rtt);
        if stale {
            return;
        }
        if rtt > inner.least() + QUEUE_SHOWS {
            // Seen lately too: no frames, no samples, and nothing is known of the time between
            let lately = |at: Instant| now.saturating_duration_since(at) < QUEUE_LASTS;
            // A share's queue says nothing of the cameras alone
            let unbroken = inner.queued_at.is_some_and(lately) && !inner.share_lately(now);
            let since = inner.queued_since.filter(|_| unbroken).unwrap_or(now);
            inner.queued_since = Some(since);
            inner.queued_at = Some(now);
            let deep = rtt > inner.least() + QUEUE_DEEP && !inner.share_lately(now);
            if deep || now.saturating_duration_since(since) >= QUEUE_LASTS {
                inner.queue_lasts(now);
            }
        } else {
            inner.queued_since = None;
        }
    }

    /// A frame of a share came for the viewer `now`, whether it is let in or refused.
    pub fn saw_share(&self, now: Instant) {
        self.lock().share_at = Some(now);
    }

    /// Whether the viewer's cameras give way while its path is held to its window
    /// (`Inner::cameras_yield`).
    pub fn cameras_yield(&self, now: Instant) -> bool {
        self.lock().cameras_yield(now)
    }

    /// Whether the path is queued (round trip `QUEUED_OVER` over its least) and the oldest
    /// frame not yet delivered waits longer than `BEHIND_AFTER` past the least round trip.
    /// Never without a round trip (the TCP tunnel).
    pub fn behind(&self, now: Instant) -> bool {
        let inner = self.lock();
        let (Some(least), Some(rtt)) = (inner.least_rtt.as_ref().map(LeastRtt::least), inner.rtt)
        else {
            return false;
        };
        rtt > least + QUEUED_OVER
            && inner
                .in_flight
                .front()
                .is_some_and(|frame| now.saturating_duration_since(frame.at) > BEHIND_AFTER + least)
    }

    /// The relay refused or dropped a frame for the viewer. While its path is held to its
    /// window the drop keeps it held until the keyframe that ends the drop is delivered
    /// (`DropHold`).
    pub fn dropped(&self, now: Instant) {
        let mut inner = self.lock();
        inner.dropped_at = Some(now);
        let held = inner.tracked && inner.held(now);
        if held {
            inner.drop_hold = DropHold::Dropped;
        }
        debug!(viewer = ?self.viewer.get(), held, "video dropped for the viewer");
    }

    /// A fragment of `frame_id` was dropped at the viewer's full media queue: whether it is
    /// that frame's first so dropped (the relay counts frames, `video_drops`).
    pub fn overflowed(&self, frame_id: impl Into<FrameKey>) -> bool {
        let frame_id = frame_id.into();
        let mut inner = self.lock();
        let first = inner.overflow_frame != Some(frame_id);
        inner.overflow_frame = Some(frame_id);
        first
    }

    /// Whether it did so in the last `DROPPED_LATELY`.
    pub fn dropped_lately(&self, now: Instant) -> bool {
        self.lock()
            .dropped_at
            .is_some_and(|at| now.saturating_duration_since(at) < DROPPED_LATELY)
    }

    /// A frame (`key`: a keyframe) of `bytes` was handed to the viewer's connection: it is in
    /// flight until `delivered`. A camera's keyframe is kept as none: it is not what ends a
    /// drop of the share's, nor what the share's waiting deltas wait for (`wait_ends`).
    pub fn admitted(&self, frame_id: impl Into<FrameKey>, bytes: u64, key: bool, now: Instant) {
        let frame_id = frame_id.into();
        let key = key && !frame_id.stream.is_camera();
        let mut inner = self.lock();
        if !inner.tracked {
            return;
        }
        if inner.in_flight.len() >= MAX_IN_FLIGHT {
            if let Some(gone) = inner.in_flight.pop_front() {
                inner.in_flight_bytes -= gone.bytes;
                inner.lost(gone.id);
            }
        }
        // The keyframe a drop's hold waits for
        if key && inner.drop_hold == DropHold::Dropped {
            inner.drop_hold = DropHold::Key(frame_id);
        }
        // Into an empty path: its rate sample starts now, not at the last delivery
        if inner.in_flight.is_empty() {
            inner.delivered_at = Some(now);
        }
        let frame = InFlight {
            id: frame_id,
            key,
            at: now,
            bytes,
            delivered: inner.delivered,
            delivered_at: inner.delivered_at.unwrap_or(now),
        };
        inner.in_flight_bytes += bytes;
        inner.in_flight.push_back(frame);
    }

    /// All of a frame admitted earlier has been handed over now (its last fragment came from
    /// its sharer): its time in flight, and its rate sample, start here. Before, it waited
    /// for its sharer, not for the viewer's path (a sharer on a capped link sends a frame over
    /// tens of milliseconds).
    pub fn complete(&self, frame_id: impl Into<FrameKey>, now: Instant) {
        let frame_id = frame_id.into();
        let mut inner = self.lock();
        let alone = inner.in_flight.len() == 1;
        let (delivered, delivered_at) = (inner.delivered, inner.delivered_at);
        if let Some(frame) = inner
            .in_flight
            .iter_mut()
            .find(|frame| frame.id == frame_id)
        {
            frame.at = now;
            frame.delivered = delivered;
            frame.delivered_at = if alone {
                now
            } else {
                delivered_at.unwrap_or(now)
            };
        }
        if alone {
            inner.delivered_at = Some(now);
        }
    }

    /// A frame's stream was fully acked (`acked`), or given up: it is no longer in flight.
    /// Each frame is its own QUIC stream, acked on its own, so frames are reported as their
    /// streams complete, not in the order written (a lost packet of one does not hold the
    /// others); a frame never reported is forgotten `FORGET_AFTER` after it went. An acked
    /// frame is a rate sample: the bytes delivered since just before it was handed over, over
    /// that time.
    pub fn delivered(&self, frame_id: impl Into<FrameKey>, now: Instant, acked: bool) {
        let frame_id = frame_id.into();
        let mut inner = self.lock();
        let forget = now.checked_sub(FORGET_AFTER);
        let mut changed = false;
        while let Some(old) = inner
            .in_flight
            .front()
            .filter(|frame| forget.is_some_and(|forget| frame.at < forget))
        {
            let (id, bytes) = (old.id, old.bytes);
            inner.in_flight.pop_front();
            inner.in_flight_bytes -= bytes;
            inner.lost(id);
            changed = true;
        }
        let found = inner
            .in_flight
            .iter()
            .position(|frame| frame.id == frame_id)
            .and_then(|at| inner.in_flight.remove(at));
        let Some(frame) = found else {
            drop(inner);
            if changed {
                self.room.notify_one();
            }
            return;
        };
        inner.in_flight_bytes -= frame.bytes;
        if frame.key {
            inner.key_delivered_at = Some(now);
        }
        if !acked {
            inner.lost(frame.id);
        } else if inner.drop_hold == DropHold::Key(frame.id) {
            // The drop is over: held `HELD_FOR` more, as after a queue the path showed
            inner.drop_hold = DropHold::Off;
            inner.queued_at = Some(now);
        }
        if acked {
            inner.delivered += frame.bytes;
            inner.delivered_at = Some(now);
            if inner.recent.len() >= MAX_IN_FLIGHT {
                inner.recent.pop_front();
            }
            inner.recent.push_back((now, frame.bytes));
            let took = now.saturating_duration_since(frame.delivered_at);
            if !took.is_zero() {
                let rate = ((inner.delivered - frame.delivered) as f64 / took.as_secs_f64())
                    .min(u64::MAX as f64) as u64;
                match &mut inner.rate {
                    Some(most) => most.saw(rate, now),
                    None => inner.rate = Some(MostRate::new(rate, now)),
                }
            }
        }
        drop(inner);
        self.room.notify_one();
    }

    /// The most video bytes the viewer's connection may hold undelivered: the path's rate
    /// times two least round trips plus `WINDOW_MARGIN`. Only while the path is the share's
    /// bottleneck (it showed a queue in the last `HELD_FOR`, or a drop that came then goes on:
    /// `DropHold`): a path that carries the share is not held to a window its own deliveries
    /// set (on a lossy or jittery path a frame's stream often takes longer than two least
    /// round trips, and the window would then let through less than the share, its samples
    /// less again). None then, and while the rate or the round trip is unknown (before the
    /// first delivery, and always on the TCP tunnel).
    pub fn window(&self, now: Instant) -> Option<u64> {
        let inner = self.lock();
        if !inner.tracked || !inner.held(now) {
            return None;
        }
        let rate = inner.rate.as_ref()?.most();
        let least = inner.least_rtt.as_ref()?.least();
        let bytes = u128::from(rate) * (2 * least + WINDOW_MARGIN).as_nanos() / 1_000_000_000;
        Some(u64::try_from(bytes).unwrap_or(u64::MAX))
    }

    /// Whether a frame of `bytes` fits the viewer's window now: within it, or alone (a frame
    /// larger than the window goes whole once nothing else is in flight; it is never split).
    pub fn fits(&self, bytes: u64, now: Instant) -> bool {
        let Some(window) = self.window(now) else {
            return true;
        };
        let in_flight = self.lock().in_flight_bytes;
        in_flight == 0 || in_flight + bytes <= window
    }

    /// The video bytes handed over and not yet delivered.
    #[cfg(test)]
    pub fn in_flight_bytes(&self) -> u64 {
        self.lock().in_flight_bytes
    }

    /// Completes after the next delivery (or at once if one came since the last wait): a
    /// frame waiting for room may fit then.
    pub async fn room_changed(&self) {
        self.room.notified().await;
    }

    /// When a delta that began to wait at the relay for room at `since` may count as too late
    /// (`cannot_carry`): `BEHIND_AFTER` past the least round trip, as `behind`, counted from
    /// `since` or from the delivery of the last keyframe if that came later; never while a
    /// keyframe is in flight (nothing behind it can go before it, and a link that carries the
    /// share may need longer for a keyframe than for its deltas: a lossy one's
    /// retransmissions, a capped one's burst).
    pub fn wait_ends(&self, since: Instant) -> Option<Instant> {
        let inner = self.lock();
        if inner.in_flight.iter().any(|frame| frame.key) {
            return None;
        }
        let from = inner.key_delivered_at.map_or(since, |at| at.max(since));
        Some(from + BEHIND_AFTER + inner.least())
    }

    /// Whether the viewer cannot carry the share now: its frames waiting at the relay
    /// (`waiting` bytes) are more than its path delivered in the last `BEHIND_AFTER` past its
    /// least round trip, so they would not be through in that long either. A link that
    /// carries the share (only a slow ack or a burst made its frames wait) drains them: no
    /// drop there.
    pub fn cannot_carry(&self, waiting: u64, now: Instant) -> bool {
        let inner = self.lock();
        let since = now.checked_sub(BEHIND_AFTER + inner.least());
        let delivered: u64 = inner
            .recent
            .iter()
            .filter(|&&(at, _)| since.is_none_or(|since| at >= since))
            .map(|&(_, bytes)| bytes)
            .sum();
        waiting > delivered
    }

    /// The relay refuses the viewer's frames until a keyframe (a drop; `starts`: with this
    /// frame). The viewer receives nothing to notice the gap by, so the relay asks `sharer` on
    /// its behalf: at once, within the viewer's gap (`ask_keyframe`), and while its path has
    /// room (`Gap::Room`) as an app does while it waits for one, again every `DROP_ASKS_EVERY`
    /// while the drop lasts. A drop that starts while the gap is closed is so asked for when it
    /// opens, and one whose keyframe never came (refused for room, lost) is asked for again. A
    /// path that cannot carry the share is not asked for again (`Gap::Held`): its drop waits
    /// for a keyframe the sharer sends anyway (W5: asked again within its gap, 4 s then 8, the
    /// bench's slow viewer heard its sharer late up to 6.5 % of the time and lost up to 1.5 %
    /// in its mixer, against 3.0-6.1 % and 0.6-1.2 %). Whether an ask was sent.
    pub fn drop_waits(
        &self,
        sharer: SessionId,
        now: Instant,
        starts: bool,
        pass: impl FnOnce() -> bool,
    ) -> bool {
        {
            let mut inner = self.lock();
            if !starts
                && (inner.gap(now) == Gap::Held
                    || inner
                        .drop_asked
                        .is_some_and(|at| now < at + DROP_ASKS_EVERY))
            {
                return false;
            }
            inner.drop_asked = Some(now);
        }
        self.ask_keyframe(sharer, now, pass)
    }

    /// Ask `sharer` for a keyframe on this viewer's behalf, through `pass` (the share's own
    /// budget, and the message), if the viewer's gap allows. The gap is spent only when
    /// `pass` sent it. No lock is held while `pass` runs. Whether it was sent.
    pub fn ask_keyframe(
        &self,
        sharer: SessionId,
        now: Instant,
        pass: impl FnOnce() -> bool,
    ) -> bool {
        let gap = {
            let mut inner = self.lock();
            let gap = inner.gap(now);
            if !inner.keys.open(sharer, now, gap) {
                debug!(viewer = ?self.viewer.get(), ?gap, "keyframe ask: within its gap");
                return false;
            }
            gap
        };
        let sent = pass();
        if sent {
            let mut inner = self.lock();
            let gap = inner.gap(now);
            inner.keys.spent(sharer, now, gap);
        }
        debug!(viewer = ?self.viewer.get(), ?gap, sent, "keyframe ask");
        sent
    }
}

/// The least of the round trips seen in the last `LEAST_RTT_WINDOW`, kept as two halves: the
/// least of the half going on and of the one before it. So a least is forgotten between half a
/// window and a whole one after it was last seen.
struct LeastRtt {
    /// When the half going on began, and its least.
    since: Instant,
    this: Duration,
    /// The least of the half before, if it ended less than half a window ago.
    before: Option<Duration>,
}

impl LeastRtt {
    fn new(rtt: Duration, now: Instant) -> Self {
        Self {
            since: now,
            this: rtt,
            before: None,
        }
    }

    fn saw(&mut self, rtt: Duration, now: Instant) {
        let half = LEAST_RTT_WINDOW / 2;
        if now < self.since + half {
            self.this = self.this.min(rtt);
            return;
        }
        // A new half: the one going on becomes the one before, unless it ended long ago
        self.before = (now < self.since + 2 * half).then_some(self.this);
        self.since = now;
        self.this = rtt;
    }

    fn least(&self) -> Duration {
        self.before
            .map_or(self.this, |before| before.min(self.this))
    }
}

/// The most of the delivery rates seen in the last `RATE_WINDOW`, kept as two halves as
/// `LeastRtt` keeps its least. Without new samples (a viewer in a drop gets nothing) the last
/// most stays.
struct MostRate {
    since: Instant,
    this: u64,
    before: Option<u64>,
}

impl MostRate {
    fn new(rate: u64, now: Instant) -> Self {
        Self {
            since: now,
            this: rate,
            before: None,
        }
    }

    fn saw(&mut self, rate: u64, now: Instant) {
        let half = RATE_WINDOW / 2;
        if now < self.since + half {
            self.this = self.this.max(rate);
            return;
        }
        self.before = (now < self.since + 2 * half).then_some(self.this);
        self.since = now;
        self.this = rate;
    }

    fn most(&self) -> u64 {
        self.before
            .map_or(self.this, |before| before.max(self.this))
    }
}

/// Which gap a viewer's keyframe asks keep, by its path (`Inner::gap`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Gap {
    /// Its path cannot carry the share (held to its window), or nothing tells: `KEY_GAP_FIRST`,
    /// doubling to `KEY_GAP_MOST` while the viewer keeps asking. Each keyframe goes whole into
    /// such a link, and the viewer's voice waits behind it.
    Held,
    /// Its path has room (it shows no queue): `KEY_GAP_ROOM`, never doubled. A lossy link that
    /// carries the share takes a keyframe as it takes the share.
    Room,
}

/// How often one viewer's asks may cost a share a keyframe.
#[derive(Default)]
struct KeyAsks {
    /// The share the gap is for: a viewer that watches another share starts afresh.
    sharer: Option<SessionId>,
    /// When the last ask went to the sharer, and the gap after it while the path is held.
    last: Option<(Instant, Duration)>,
    /// An ask came while the gap was closed.
    refused: bool,
}

impl KeyAsks {
    /// Whether an ask for `sharer` may go now, within `gap`; a refused one is remembered.
    fn open(&mut self, sharer: SessionId, now: Instant, gap: Gap) -> bool {
        if self.sharer != Some(sharer) {
            return true;
        }
        let Some((at, held)) = self.last else {
            return true;
        };
        let wait = match gap {
            Gap::Held => held,
            Gap::Room => KEY_GAP_ROOM,
        };
        if now < at + wait {
            self.refused = true;
            return false;
        }
        true
    }

    /// An ask for `sharer` went to the sharer now. On a held path the gap after it doubles when
    /// the viewer kept asking; an ask on a path with room starts the doubling afresh.
    fn spent(&mut self, sharer: SessionId, now: Instant, gap: Gap) {
        let held = match self.last {
            Some((at, held))
                if gap == Gap::Held
                    && self.sharer == Some(sharer)
                    && self.refused
                    && now < at + held + KEPT_ASKING =>
            {
                (held * 2).min(KEY_GAP_MOST)
            }
            _ => KEY_GAP_FIRST,
        };
        self.sharer = Some(sharer);
        self.last = Some((now, held));
        self.refused = false;
    }
}

#[cfg(test)]
mod tests;
