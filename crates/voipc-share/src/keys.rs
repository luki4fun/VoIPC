//! The sharer's keyframe policy: when a keyframe is owed or due, and what the idle tick sends.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// The periodic keyframe, timed from the last one that went out whole: a safety net only. A
/// viewer asks when it starts watching and when it loses a frame (and again each second while it
/// waits), the relay asks when it drops video; nothing else needs a key, and each one is the
/// share's largest burst: a freeze on a small link, and voice late behind it (every 4 s until
/// 1.16). Fresh frames only: a still screen gets none ([`Keys::idle`]). l4f-video's GOP is
/// twice its own copy of this (`KEYFRAME_INTERVAL_SECS`), so with that at 30 the encoder makes
/// none of its own. The pinned v0.1.0 still has 4: until the bump (which asserts the two agree),
/// a moving share also gets the encoder's own key every 8 s.
pub const PERIODIC_KEY: Duration = Duration::from_secs(30);

/// A share's first viewer starts the encoder, whose first frame is a key. That start causes one
/// request of its own: the viewer's, once it watches (the relay asks for every later viewer, not
/// for the first). It comes before the key went out, or after it from a viewer further from the
/// relay than the encoder takes to start; within this after the key, the first request is taken
/// as that one and the key answers it (it was a second 60-70 KB key at every start: FA-1 F10,
/// FA-3 F2). Every other request is a later viewer's or a loss, and gets its key. The browser
/// sharer's `START_KEY_GRACE_MS`.
pub const START_GRACE: Duration = Duration::from_secs(1);

/// Idle re-encodes of a still screen's frame after the last fresh frame (or key), one each idle
/// tick (`pacing::IDLE_TICK`, 200 ms apart): the encoder sees cheap frames and sharpens the picture (FA-2 P2: VMAF 50-76 -> 84-85 on
/// the still rows, the periodic keys gone).
pub const TOP_UPS: u32 = 10;

/// Then one this often while the screen stays still: its new frame id shows a viewer that lost
/// the frame before it, and the edge's silence timer (`EDGE_SILENT_MS`, 10 s) and the relay's
/// last-packet clock see the share alive.
pub const HEARTBEAT: Duration = Duration::from_secs(1);

/// Whether the periodic IDR is due. Timed, not counted, since a still screen
/// has no frames to count.
pub fn idr_due(last_idr: Option<Instant>) -> bool {
    idr_due_at(last_idr, Instant::now())
}

/// [`idr_due`] at `now`, on the clock `last_idr` was taken on.
pub fn idr_due_at(last_idr: Option<Instant>, now: Instant) -> bool {
    last_idr.is_none_or(|t| now.saturating_duration_since(t) >= PERIODIC_KEY)
}

/// What the idle tick sends with the still screen's frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idle {
    /// A keyframe: owed, or asked for.
    Key,
    /// A delta of the same picture: a top-up, or a heartbeat.
    Refine,
}

/// One share's keyframe bookkeeping, on the share's clock. Requests from outside (a viewer's,
/// the relay's) are counted on the connection (`ShareHandles::keyframe_requests`), which every
/// method here takes them from; keys the sender owes itself are kept here.
#[derive(Debug, Default)]
pub struct Keys {
    /// When a keyframe last went out whole; the periodic one is timed from it.
    pub last_idr: Option<Instant>,
    /// A key the sender owes itself: a watch's start, a new encoder, a frame that did not go
    /// out.
    owed: bool,
    /// Requests taken from the connection that no key answered yet.
    asked: bool,
    /// The first key of a watch is owed and has not gone out yet: it answers every request
    /// that comes meanwhile (whoever asked watched before it went out).
    start_owed: bool,
    /// The request the watch's start causes (its viewer's own) has not come yet.
    start_ask_pending: bool,
    /// When the start's key went out.
    start_key_at: Option<Instant>,
    /// Idle re-encodes since the last fresh frame or key.
    idle_encodes: u32,
    /// When a frame last went into the encoder, fresh or again.
    last_encode: Option<Instant>,
}

impl Keys {
    /// A watch starts the encoder: its first frame is a key, which answers the requests the
    /// start causes ([`START_GRACE`]).
    pub fn watch_started(&mut self) {
        self.owed = true;
        self.start_owed = true;
        self.start_ask_pending = true;
        self.start_key_at = None;
    }

    /// The sender owes a key: a new encoder, a forced key or a delta that did not go out.
    pub fn owe(&mut self) {
        self.owed = true;
    }

    /// Whether the sender owes itself a key: its next frame is one anyway.
    pub fn owed(&self) -> bool {
        self.owed
    }

    /// Takes the requests counted since the last look: those the start's key answers count no
    /// more (while it is owed, every one; after it went out, the start's own: the first one
    /// within [`START_GRACE`]), the rest want a key.
    fn take_requests(&mut self, requests: &AtomicU32, now: Instant) {
        let mut n = requests.swap(0, Ordering::Relaxed);
        if n == 0 {
            return;
        }
        if self.start_owed {
            self.start_ask_pending = false;
            return;
        }
        if std::mem::take(&mut self.start_ask_pending)
            && self
                .start_key_at
                .is_some_and(|t| now.saturating_duration_since(t) < START_GRACE)
        {
            n -= 1;
        }
        self.asked |= n > 0;
    }

    /// Whether a key is wanted now: owed, or asked for (`requests`, taken here; one the start's
    /// key answers counts no more).
    pub fn wanted(&mut self, requests: &AtomicU32, now: Instant) -> bool {
        self.take_requests(requests, now);
        self.owed || self.asked
    }

    /// Whether the frame about to be encoded is a forced key, taking what it answers: owed,
    /// asked for (not answered by the start's key), or the periodic one due, which falls on a
    /// `fresh` frame only (never on one encoded again).
    pub fn force(&mut self, requests: &AtomicU32, now: Instant, fresh: bool) -> bool {
        self.take_requests(requests, now);
        let asked = std::mem::take(&mut self.asked);
        let owed = std::mem::take(&mut self.owed);
        owed || asked || (fresh && idr_due_at(self.last_idr, now))
    }

    /// A frame went into the encoder at `now`: `fresh` or encoded again, a forced `key` or not.
    pub fn encoded(&mut self, now: Instant, fresh: bool, key: bool) {
        self.last_encode = Some(now);
        self.idle_encodes = if fresh || key {
            0
        } else {
            self.idle_encodes + 1
        };
    }

    /// A key went out whole at `now`.
    pub fn sent(&mut self, now: Instant) {
        self.last_idr = Some(now);
        if self.start_owed {
            self.start_owed = false;
            self.start_key_at = Some(now);
        }
    }

    /// What the idle tick sends with the still screen's frame at `now`: a key when one is
    /// wanted; else a delta of it on [`TOP_UPS`] ticks, then one every [`HEARTBEAT`]; never the
    /// periodic key.
    pub fn idle(&mut self, requests: &AtomicU32, now: Instant) -> Option<Idle> {
        if self.wanted(requests, now) {
            return Some(Idle::Key);
        }
        let spacing = if self.idle_encodes < TOP_UPS {
            Duration::ZERO
        } else {
            HEARTBEAT
        };
        self.last_encode
            .is_none_or(|t| now.saturating_duration_since(t) >= spacing)
            .then_some(Idle::Refine)
    }
}
