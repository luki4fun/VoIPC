//! What one viewer's link costs each camera it watches (1.17): when the relay last dropped that
//! camera's frames for it, and the gap its keyframe asks for that camera keep (the share's rule,
//! `Gap`, per camera). Per camera, so a camera's drops never count in the share's link counts
//! nor its asks in the share's gap, and one camera's never in another's.

use std::collections::HashMap;

use tokio::time::Instant;
use tracing::debug;
use voipc_protocol::types::SessionId;

use super::{Gap, Inner, KeyAsks, ViewerLink, DROPPED_LATELY, SMALL_FIRST, SMALL_MOST};

/// Cameras tracked at most: a viewer watches `[media] cameras_watched` (9 by default), and
/// one it stops watching is forgotten (`forget_camera`); past this the one quiet longest goes.
const MAX_CAMERAS: usize = 32;

/// Each camera's (`Inner::cameras`), by its sender's session.
#[derive(Default)]
pub(super) struct CameraLinks(HashMap<SessionId, CameraLink>);

#[derive(Default)]
struct CameraLink {
    /// When the relay last refused or dropped a frame of this camera for the viewer.
    dropped_at: Option<Instant>,
    keys: KeyAsks,
}

impl CameraLink {
    /// When anything last happened to it.
    fn last(&self) -> Option<Instant> {
        let asked = self.keys.last.map(|(at, _)| at);
        self.dropped_at.max(asked)
    }
}

impl CameraLinks {
    fn entry(&mut self, camera: SessionId) -> &mut CameraLink {
        if !self.0.contains_key(&camera) && self.0.len() >= MAX_CAMERAS {
            let quiet = self
                .0
                .iter()
                .min_by_key(|(_, link)| link.last())
                .map(|(&id, _)| id);
            if let Some(quiet) = quiet {
                self.0.remove(&quiet);
            }
        }
        self.0.entry(camera).or_default()
    }
}

impl Inner {
    /// Whether the viewer's cameras give way while its path is held to its window: a share comes
    /// over it, or its queue lately lasted without one.
    pub(super) fn cameras_yield(&self, now: Instant) -> bool {
        self.share_lately(now)
            || self
                .small
                .is_some_and(|(at, wait)| now.saturating_duration_since(at) < wait)
    }

    /// The path showed a queue for `QUEUE_LASTS`, or one of `QUEUE_DEEP`, with no share over it.
    /// For `SMALL_FIRST` from now it is too small for the viewer's cameras, twice as long as
    /// before if they were tried again only lately. Each such try costs the voice up to a second
    /// behind them, so on the bench's 200 kbit/s link 5 % of it came over 60 ms late in four
    /// minutes (under 3 % when they gave way at the first sign), most of it in the first.
    ///
    /// A round trip that rose for something else and stays (a download on the same line, a longer
    /// way) reads the same, and holds them until the least one is forgotten (`LeastRtt`, 15 to
    /// 30 s). Judging by what the path shows once they stopped does not tell the two apart: the
    /// voice that queued behind them keeps it raised, on a thin link for seconds, and cameras
    /// let in on that put the voice behind them again and again.
    pub(super) fn queue_lasts(&mut self, now: Instant) {
        let wait = match self.small {
            Some((at, wait)) if now.saturating_duration_since(at) < wait => wait,
            Some((at, wait)) if now.saturating_duration_since(at) < 2 * wait => {
                (2 * wait).min(SMALL_MOST)
            }
            _ => SMALL_FIRST,
        };
        self.small = Some((now, wait));
    }

    /// The gap a camera's keyframe asks keep now: a round trip that rose and holds no camera
    /// back (`web::admit_camera`) is no reason for the long gap either.
    fn camera_gap(&self, now: Instant) -> Gap {
        if self.tracked && !self.cameras_yield(now) {
            Gap::Room
        } else {
            self.gap(now)
        }
    }
}

impl ViewerLink {
    /// The relay refused or dropped a frame of `camera`'s for the viewer (a drop starts, or a
    /// keyframe had no room): for that camera's link counts (`CameraLinkSummary.dropped`).
    pub fn camera_dropped(&self, camera: SessionId, now: Instant) {
        self.lock().cameras.entry(camera).dropped_at = Some(now);
        debug!(viewer = ?self.viewer.get(), camera, "camera video dropped for the viewer");
    }

    /// Whether it did so in the last `DROPPED_LATELY`.
    pub fn camera_dropped_lately(&self, camera: SessionId, now: Instant) -> bool {
        self.lock()
            .cameras
            .0
            .get(&camera)
            .and_then(|link| link.dropped_at)
            .is_some_and(|at| now.saturating_duration_since(at) < DROPPED_LATELY)
    }

    /// Ask `camera`'s sender for a keyframe on this viewer's behalf, through `pass` (the
    /// camera's own budget, and the message), if the viewer's gap for that camera allows: the
    /// share's gaps (`Gap`), kept per camera, but `Room` while cameras need not give way
    /// (`camera_gap`). The gap is spent only when `pass` sent it, and no lock is held while
    /// `pass` runs. Whether it was sent.
    pub fn ask_camera_keyframe(
        &self,
        camera: SessionId,
        now: Instant,
        pass: impl FnOnce() -> bool,
    ) -> bool {
        {
            let mut inner = self.lock();
            let gap = inner.camera_gap(now);
            if !inner.cameras.entry(camera).keys.open(camera, now, gap) {
                debug!(viewer = ?self.viewer.get(), camera, ?gap, "camera keyframe ask: within its gap");
                return false;
            }
        }
        let sent = pass();
        if sent {
            let mut inner = self.lock();
            let gap = inner.camera_gap(now);
            inner.cameras.entry(camera).keys.spent(camera, now, gap);
        }
        sent
    }

    /// The viewer no longer watches `camera`: what was kept of it goes.
    pub fn forget_camera(&self, camera: SessionId) {
        self.lock().cameras.0.remove(&camera);
    }

    /// The cameras kept now (tests).
    #[cfg(test)]
    pub fn cameras_kept(&self) -> usize {
        self.lock().cameras.0.len()
    }
}
