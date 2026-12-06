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
//!   (`web::VideoAdmission`) refuses deltas until it is not, and the keyframe after the drop
//!   starts it again. Both, because a frame
//!   alone can wait for other reasons a drop does not cure: a lossy link's retransmissions
//!   and a keyframe's own transfer on a link that carries the share (a drop there costs a
//!   freeze until the next keyframe, 4 s or more, which a first build that judged by age alone
//!   showed on the bench's capped row: 3 frames a second instead of 22-24).
//! - **keyframe asks**: whatever asks the sharer for a keyframe on a viewer's behalf (its own
//!   `RequestKeyframe`, its join, the relay's drop of its frames) costs the share one keyframe
//!   per `KEY_GAP_FIRST`, the gap doubling to `KEY_GAP_MOST` while the viewer keeps asking.
//!   The share's own budget (`UserSession::keyframe_relay_rate`) stays the outer bound, and
//!   an ask it refuses costs the viewer nothing: a keyframe asked for another viewer reaches
//!   this one too.
//!
//! - **dropped lately**: when the relay last refused or dropped a frame for the viewer.
//!   With "behind", what its sharer is told of its viewers' links once a second (row 4.6,
//!   `ShareLinkSummary`): counts, never who.
//!
//! The trade, said out loud: a viewer on a bad link waits 4-16 s for its next keyframe after a
//! loss instead of ~1 s, and a viewer whose link cannot carry the share sees a keyframe and
//! what fits behind it, then nothing until the next one, instead of seconds-old picture. A
//! drop asks for its keyframe when it starts (`web::pump_media_out`); one that starts while
//! the viewer's gap is closed (behind again right after the keyframe that ended its last drop)
//! waits for a keyframe the sharer sends anyway (another viewer's ask, its 30 s safety net),
//! which keeps that link free for the viewer's voice: asking again once the gap opened gave
//! such a viewer twice the frames on the share bench and twice the late voice (each keyframe's
//! deltas fill its link before it shows as queued, W3 review R1).

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tokio::time::Instant;
use voipc_protocol::types::SessionId;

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
/// A viewer's ask for a keyframe after a quiet spell may come this long after its last one.
pub const KEY_GAP_FIRST: Duration = Duration::from_secs(4);
/// The longest gap: doubled from `KEY_GAP_FIRST` on each ask of a viewer that kept asking.
pub const KEY_GAP_MOST: Duration = Duration::from_secs(16);
/// A viewer that asks again within this of its gap's end kept asking (apps ask once a second
/// while they wait for a keyframe).
const KEPT_ASKING: Duration = Duration::from_secs(2);
/// A drop counts in the sharer's link counts for this long (`ShareLinkSummary.dropped`: "in
/// the last second").
pub const DROPPED_LATELY: Duration = Duration::from_secs(1);
/// Frames in flight tracked at most: a guard, the bound above keeps far fewer.
const MAX_IN_FLIGHT: usize = 1024;

/// One viewer's video link. Shared by its connection's media pumps (`web::pump_media_out`
/// admits and asks, `web::pump_video_streams` says what was delivered) and, for a viewer of
/// this relay, its session (`UserSession::video_link`), which its own keyframe asks go through.
#[derive(Default)]
pub struct ViewerLink {
    inner: Mutex<Inner>,
    /// Whose link: set once the connection's session is known.
    viewer: OnceLock<SessionId>,
}

#[derive(Default)]
struct Inner {
    /// The stream writer reports deliveries (QUIC): only then are frames tracked and is the
    /// viewer ever behind. The TCP tunnel's writer has no per-frame acks.
    tracked: bool,
    /// Frames admitted and not yet delivered, oldest first: (frame id, admitted at).
    in_flight: VecDeque<(u32, Instant)>,
    /// The least round trip its connection had lately, and its latest.
    least_rtt: Option<LeastRtt>,
    rtt: Option<Duration>,
    /// When the relay last refused or dropped a frame for the viewer.
    dropped_at: Option<Instant>,
    keys: KeyAsks,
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
        inner.rtt = Some(rtt);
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
                .is_some_and(|&(_, at)| now.saturating_duration_since(at) > BEHIND_AFTER + least)
    }

    /// The relay refused or dropped a frame for the viewer.
    pub fn dropped(&self, now: Instant) {
        self.lock().dropped_at = Some(now);
    }

    /// Whether it did so in the last `DROPPED_LATELY`.
    pub fn dropped_lately(&self, now: Instant) -> bool {
        self.lock()
            .dropped_at
            .is_some_and(|at| now.saturating_duration_since(at) < DROPPED_LATELY)
    }

    /// A frame was admitted for the viewer: it is in flight until `delivered`.
    pub fn admitted(&self, frame_id: u32, now: Instant) {
        let mut inner = self.lock();
        if !inner.tracked {
            return;
        }
        if inner.in_flight.len() >= MAX_IN_FLIGHT {
            inner.in_flight.pop_front();
        }
        inner.in_flight.push_back((frame_id, now));
    }

    /// A frame's stream was fully acked, or given up: it and every frame admitted before it
    /// are no longer in flight (the writer reports in order; one it never reported is gone).
    pub fn delivered(&self, frame_id: u32) {
        let mut inner = self.lock();
        if let Some(at) = inner.in_flight.iter().position(|&(id, _)| id == frame_id) {
            inner.in_flight.drain(..=at);
        }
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
        if !self.lock().keys.open(sharer, now) {
            return false;
        }
        let sent = pass();
        if sent {
            self.lock().keys.spent(sharer, now);
        }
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

/// How often one viewer's asks may cost a share a keyframe.
#[derive(Default)]
struct KeyAsks {
    /// The share the gap is for: a viewer that watches another share starts afresh.
    sharer: Option<SessionId>,
    /// When the last ask went to the sharer, and the gap after it.
    last: Option<(Instant, Duration)>,
    /// An ask came while the gap was closed.
    refused: bool,
}

impl KeyAsks {
    /// Whether an ask for `sharer` may go now; a refused one is remembered.
    fn open(&mut self, sharer: SessionId, now: Instant) -> bool {
        if self.sharer != Some(sharer) {
            return true;
        }
        match self.last {
            Some((at, gap)) if now < at + gap => {
                self.refused = true;
                false
            }
            _ => true,
        }
    }

    /// An ask for `sharer` went to the sharer now.
    fn spent(&mut self, sharer: SessionId, now: Instant) {
        let gap = match self.last {
            Some((at, gap))
                if self.sharer == Some(sharer) && self.refused && now < at + gap + KEPT_ASKING =>
            {
                (gap * 2).min(KEY_GAP_MOST)
            }
            _ => KEY_GAP_FIRST,
        };
        self.sharer = Some(sharer);
        self.last = Some((now, gap));
        self.refused = false;
    }
}

#[cfg(test)]
mod tests;
