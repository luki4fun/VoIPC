//! The check's clips looped into the real `view_queue` as a call's whole frames reach it: the
//! share under a watch of the check's own, each camera tile as a `CameraFeed`, sent by one thread
//! earliest frame first at the clips' own pace until it is stopped, a call starts, the share's
//! watch is over, or its time is up.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::{info, warn};

use super::clips::Clip;
use crate::network::camera_view::share_first;
use crate::view_queue::{self, CameraFeed, Pushed, Whole};

#[cfg(test)]
mod tests;

/// The check's tiles' people: far past any id a relay gives, so never a real tile's.
pub(crate) const TILE_USERS: [u32; 4] = [0xFFFF_FF01, 0xFFFF_FF02, 0xFFFF_FF03, 0xFFFF_FF04];
/// Tiles start this far apart: four cameras never send in step.
const STAGGER: Duration = Duration::from_millis(8);
/// A stream whose sink waits for a keyframe starts over at its first frame, at most this often.
const RESTART_EVERY: Duration = Duration::from_secs(1);
/// How often the thread asks whether a call started.
const VOICE_EVERY: Duration = Duration::from_millis(250);
/// A stream this far behind its pace (the thread was held) goes on from now, not in a burst.
const MOST_BEHIND: Duration = Duration::from_millis(500);
/// The replay ends by itself after this long.
pub(crate) const MOST_RUN: Duration = Duration::from_secs(150);

/// Where a stream's frames go.
pub(crate) trait Out: Send {
    fn push(&mut self, frame: Whole) -> Pushed;
    /// Its sink waits for a keyframe.
    fn wants_key(&self) -> bool;
}

/// The check's own share watch: its frames never reach another (`push_to`), and its end ends
/// only it (`end`).
pub(crate) struct ShareWatch(pub u64);

impl Out for ShareWatch {
    fn push(&mut self, frame: Whole) -> Pushed {
        view_queue::push_to(self.0, frame)
    }
    fn wants_key(&self) -> bool {
        view_queue::wants_key()
    }
}

impl Drop for ShareWatch {
    fn drop(&mut self) {
        view_queue::end(self.0);
    }
}

impl Out for CameraFeed {
    fn push(&mut self, frame: Whole) -> Pushed {
        CameraFeed::push(self, frame)
    }
    fn wants_key(&self) -> bool {
        CameraFeed::wants_key(self)
    }
}

/// Why a replay ended.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum End {
    /// The page said so (`perf_check_stop`).
    Stopped,
    /// A call started.
    Voice,
    /// The share's watch is over: the window gave it up, or another watch began.
    ShareGone,
    TimeUp,
}

/// One clip looped into one sink.
struct Stream {
    clip: Arc<Clip>,
    out: Box<dyn Out>,
    /// The clip's frame that goes next.
    next: usize,
    /// Frames sent: the next is due at `start` plus that many of the clip's frame times.
    sent: u64,
    start: Duration,
    last_restart: Option<Duration>,
    /// A tile: it gives way to the share as a real tile does (`share_first`).
    tile: bool,
    /// Frames a tile handed on, counted as a real tile counts them.
    handed: u32,
}

impl Stream {
    fn new(clip: Arc<Clip>, out: Box<dyn Out>, start: Duration, tile: bool) -> Self {
        Stream {
            clip,
            out,
            next: 0,
            sent: 0,
            start,
            last_restart: None,
            tile,
            handed: 0,
        }
    }

    fn due(&self) -> Duration {
        let fps = u64::from(self.clip.fps.max(1));
        self.start + Duration::from_nanos(self.sent * 1_000_000_000 / fps)
    }

    /// Sends the frame due, stamped with when it was due; whether it started over first.
    fn send(&mut self, now: Duration, every: u32) -> (Pushed, bool) {
        let behind = now.saturating_sub(self.due());
        if behind > MOST_BEHIND {
            self.start += behind;
        }
        // A sink that waits for a keyframe gets the first frame (a keyframe) next, as a sharer
        // asked for one sends it; not more than once a second, as a real tile asks
        let restart = self.next != 0
            && self.out.wants_key()
            && self
                .last_restart
                .is_none_or(|at| now.saturating_sub(at) >= RESTART_EVERY);
        if restart {
            self.next = 0;
            self.last_restart = Some(now);
        }
        let frame = &self.clip.frames[self.next];
        let hide = self.tile && {
            self.handed = self.handed.wrapping_add(1);
            !share_first::shows(self.handed, every)
        };
        let pushed = self.out.push(Whole {
            data: frame.data.clone(),
            key: frame.key,
            gap: false,
            // Rises across loops: the page's playout clock starts over on a stamp that goes back
            captured_ms: self.due().as_millis() as u32,
            hide,
        });
        self.next = (self.next + 1) % self.clip.frames.len();
        self.sent += 1;
        (pushed, restart)
    }
}

/// The streams and what they sent, on a clock of the caller's (ms since the replay began).
pub(crate) struct Schedule {
    share: Stream,
    tiles: Vec<Stream>,
    pub share_pushed: u64,
    pub tile_pushed: u64,
    pub restarts: u32,
}

impl Schedule {
    /// The share's clip into `out` from `now`. None for an empty clip.
    pub(crate) fn new(share: Arc<Clip>, out: Box<dyn Out>, now: Duration) -> Option<Self> {
        if share.frames.is_empty() {
            return None;
        }
        Some(Schedule {
            share: Stream::new(share, out, now, false),
            tiles: Vec::new(),
            share_pushed: 0,
            tile_pushed: 0,
            restarts: 0,
        })
    }

    /// The tiles are `outs` from `now` on, each fed the camera's `clip`, `STAGGER` apart; the
    /// last set's go (their feeds dropped: the page ends them).
    pub(crate) fn set_tiles(&mut self, clip: Arc<Clip>, outs: Vec<Box<dyn Out>>, now: Duration) {
        self.tiles.clear();
        if clip.frames.is_empty() {
            return;
        }
        let mut start = now;
        for out in outs {
            self.tiles.push(Stream::new(clip.clone(), out, start, true));
            start += STAGGER;
        }
    }

    /// When the next frame is due.
    pub(crate) fn next_due(&self) -> Duration {
        self.tiles
            .iter()
            .map(Stream::due)
            .fold(self.share.due(), Duration::min)
    }

    /// Sends every frame due by `now`, earliest first, the tiles handing every `every`-th
    /// picture on; Err once the share's watch is over.
    pub(crate) fn send_due(&mut self, now: Duration, every: u32) -> Result<(), End> {
        loop {
            let share_due = self.share.due();
            let tile = self
                .tiles
                .iter_mut()
                .filter(|t| t.due() < share_due)
                .min_by_key(|t| t.due());
            let stream = match tile {
                Some(t) => t,
                None => &mut self.share,
            };
            if stream.due() > now {
                return Ok(());
            }
            let is_tile = stream.tile;
            let (pushed, restarted) = stream.send(now, every);
            self.restarts += u32::from(restarted);
            match (is_tile, pushed) {
                (false, Pushed::Native(_)) => return Err(End::ShareGone),
                (false, Pushed::Queued) => self.share_pushed += 1,
                (true, Pushed::Queued) => self.tile_pushed += 1,
                // A keyframe past the caps (none of the check's), or a tile already over
                _ => {}
            }
        }
    }
}

/// What the replay's thread and the commands share.
#[derive(Default)]
pub(crate) struct Shared {
    stop: AtomicBool,
    /// A new set of tiles, taken by the thread at its next frame.
    tiles: Mutex<Option<Vec<CameraFeed>>>,
    pub share_pushed: AtomicU64,
    pub tile_pushed: AtomicU64,
    pub restarts: AtomicU32,
    ended: Mutex<Option<End>>,
}

impl Shared {
    /// Ends the replay at its next frame.
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// The tiles are `feeds` from now on (none: the share alone). After the end they go at once:
    /// no thread takes them, and a tile's feed must not outlive the replay.
    pub(crate) fn set_tiles(&self, feeds: Vec<CameraFeed>) {
        // The tiles' lock first, then the end's, as `finish` takes them
        let mut tiles = self.tiles.lock().unwrap_or_else(PoisonError::into_inner);
        if self.ended().is_none() {
            *tiles = Some(feeds);
        }
    }

    /// Why it ended; None while it runs.
    pub(crate) fn ended(&self) -> Option<End> {
        *self.ended.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The replay ended (`why`): tiles set but not yet taken go with it, however it ended, so
    /// the page's pulls hear they are over.
    pub(crate) fn finish(&self, why: End) {
        let waiting = {
            let mut tiles = self.tiles.lock().unwrap_or_else(PoisonError::into_inner);
            *self.ended.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
            tiles.take()
        };
        drop(waiting);
    }
}

/// Loops `share` into the check's watch `gen` on a thread of its own, the tiles the commands
/// set fed `camera`, until it is stopped, `in_voice` says a call started, the watch is over, or
/// `MOST_RUN` passed. The watch ends with it.
pub(crate) fn start(
    share: Arc<Clip>,
    camera: Arc<Clip>,
    gen: u64,
    in_voice: impl Fn() -> bool + Send + 'static,
) -> Result<Arc<Shared>, String> {
    let watch = ShareWatch(gen);
    let mut schedule =
        Schedule::new(share, Box::new(watch), Duration::ZERO).ok_or("The share clip is empty")?;
    let shared = Arc::new(Shared::default());
    let mine = shared.clone();
    let run = move || {
        let began = Instant::now();
        let mut ask_voice_at = Duration::ZERO;
        let end = loop {
            let now = began.elapsed();
            if mine.stop.load(Ordering::Relaxed) {
                break End::Stopped;
            }
            if now >= MOST_RUN {
                break End::TimeUp;
            }
            if now >= ask_voice_at {
                if in_voice() {
                    break End::Voice;
                }
                ask_voice_at = now + VOICE_EVERY;
            }
            let feeds = mine
                .tiles
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(feeds) = feeds {
                let outs = feeds
                    .into_iter()
                    .map(|f| Box::new(f) as Box<dyn Out>)
                    .collect();
                schedule.set_tiles(camera.clone(), outs, now);
            }
            if let Err(end) = schedule.send_due(now, share_first::picture_every()) {
                break end;
            }
            mine.share_pushed
                .store(schedule.share_pushed, Ordering::Relaxed);
            mine.tile_pushed
                .store(schedule.tile_pushed, Ordering::Relaxed);
            mine.restarts.store(schedule.restarts, Ordering::Relaxed);
            let wake = schedule.next_due().min(ask_voice_at);
            std::thread::sleep(wake.saturating_sub(began.elapsed()));
        };
        // The watch ends (if it is still ours) and the tiles' feeds go, those not taken yet
        // too: the page ends them
        drop(schedule);
        info!("performance check: replay ended ({end:?})");
        mine.finish(end);
    };
    std::thread::Builder::new()
        .name("perf-check-replay".into())
        .spawn(run)
        .map_err(|e| {
            warn!("performance check: no replay thread: {e}");
            "The check could not start its replay".to_string()
        })?;
    Ok(shared)
}
