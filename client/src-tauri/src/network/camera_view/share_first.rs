//! Camera tiles give way to a watched share whose drawing falls behind (rule 6 on a weak
//! machine): while the page draws under 93 % of the share's frames that reach it, each camera
//! tile shows only every n-th picture (decoding stays complete: the frames after it need it; a
//! tile's decoder thread makes a JPEG of only those, a tile the WebView decodes marks the others
//! `view_queue::HIDE`), n one step higher per share report (every 2 s, `report_view_timing`) up
//! to 4, and one step lower per report once the share draws 96 % again.
//! No report of a moving share for 5 s (no share watched, or a still one, whose few frames say
//! nothing) is every picture, and a machine that keeps up never thins: the desktop draws a share
//! at 95-98 % of what arrives with no camera.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// Under this many of every thousand share frames that reach the page drawn, the share is
/// behind and the cameras give way a step.
const BEHIND_PERMILLE: u64 = 930;
/// From this many drawn the share keeps up, and the cameras come back a step.
const KEEPS_UP_PERMILLE: u64 = 960;
/// A tile hands the page at least every this many pictures: 7.5 a second of a 30 fps camera.
pub(crate) const MOST_EVERY: u32 = 4;
/// A report of fewer share frames than this says nothing of the drawing (a still share).
const LEAST_ARRIVED: u32 = 20;
/// No share report for this long: no share is watched, every picture goes.
const STALE: Duration = Duration::from_secs(5);

/// The one owner of how far the cameras give way now (CLAUDE.md rule 6).
#[derive(Debug)]
struct ShareFirst {
    every: u32,
    reported: Option<Instant>,
}

impl ShareFirst {
    const fn new() -> Self {
        ShareFirst {
            every: 1,
            reported: None,
        }
    }

    /// The page's report on the share: `arrived` frames reached it, `drawn` drawn, at `now`. A
    /// still share's few frames (its sharer's heartbeat, a second apart) say nothing of the
    /// drawing and hold nothing: 5 s of them read as no report, every picture.
    fn report(&mut self, arrived: u32, drawn: u32, now: Instant) {
        if arrived < LEAST_ARRIVED {
            return;
        }
        let every = self.every(now);
        self.every = next_every(every, arrived, drawn);
        self.reported = Some(now);
    }

    /// Every how many decoded pictures a camera tile hands the page at `now`.
    fn every(&self, now: Instant) -> u32 {
        match self.reported {
            Some(at) if now.saturating_duration_since(at) <= STALE => self.every,
            _ => 1,
        }
    }
}

static NOW: Mutex<ShareFirst> = Mutex::new(ShareFirst::new());

/// How far the cameras give way after a share report of `arrived` frames, `drawn` drawn: a step
/// more while the share is behind, a step less once it keeps up, the same in between.
fn next_every(every: u32, arrived: u32, drawn: u32) -> u32 {
    if arrived < LEAST_ARRIVED {
        return every;
    }
    let permille = u64::from(drawn.min(arrived)) * 1000 / u64::from(arrived);
    if permille < BEHIND_PERMILLE {
        (every + 1).min(MOST_EVERY)
    } else if permille >= KEEPS_UP_PERMILLE {
        every.saturating_sub(1).max(1)
    } else {
        every.clamp(1, MOST_EVERY)
    }
}

/// Whether a tile's `n`-th decoded picture (from 1) goes to the page when it hands every
/// `every`-th: the first always does, so a new tile shows at once.
pub(super) fn shows(n: u32, every: u32) -> bool {
    n.saturating_sub(1).is_multiple_of(every.max(1))
}

/// The page's report on the watched share it draws (`report_view_timing`).
pub(crate) fn share_drew(arrived: u32, drawn: u32) {
    NOW.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .report(arrived, drawn, Instant::now());
}

#[cfg(test)]
thread_local! {
    /// A test's own step, on its own thread: the global is every test's at once.
    static EVERY_FOR_TESTS: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// This test thread's step (None: the global's).
#[cfg(test)]
pub(crate) fn every_for_tests(every: Option<u32>) {
    EVERY_FOR_TESTS.with(|e| e.set(every));
}

/// Every how many decoded pictures a camera tile hands the page now.
pub(super) fn picture_every() -> u32 {
    #[cfg(test)]
    if let Some(every) = EVERY_FOR_TESTS.with(std::cell::Cell::get) {
        return every;
    }
    NOW.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .every(Instant::now())
}
