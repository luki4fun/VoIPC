//! When the encode thread encodes: the captured frames paced to the ladder's rate by time, and
//! the last frame encoded again while nothing new comes and a keyframe is owed or due.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::codec::ShareEncoder;
use crate::sender::{FrameProcessor, VideoSink};
use crate::slot::{CapturedFrame, FrameSlot};

#[cfg(test)]
mod tests;

/// The sharer's own preview, which the encode loop shows each fresh frame to. The app draws
/// it; the engine only says when.
pub trait Preview {
    /// Whether it has drawn a frame since it was switched on.
    fn drawn(&self) -> bool;
    /// Show it `frame`, when it is on and due.
    fn show(&mut self, frame: &CapturedFrame);
}

/// Longest the encode thread waits for a captured frame before it looks at
/// the last one again. Damage-driven capture (PipeWire screencast, WGC)
/// sends nothing while the screen is still, so neither a viewer's keyframe
/// request nor the periodic IDR could be served from new frames, and a late
/// joiner waited on a blank viewer until something moved.
pub const IDLE_TICK: Duration = Duration::from_millis(200);

/// When to encode a frame that arrived at `now` while the next encode is
/// `due`: at once if at most a quarter interval early (compositor jitter, or
/// two buffers handed over in one loop pass), else at `due`, as whatever
/// frame is newest by then, so the last one of a burst is never the one
/// dropped.
pub fn encode_at(due: Instant, now: Instant, interval: Duration) -> Instant {
    if now + interval / 4 >= due {
        now
    } else {
        due
    }
}

/// Whether the periodic IDR is due. Timed, not counted, since a still screen
/// has no frames to count.
pub fn idr_due(last_idr: Option<Instant>) -> bool {
    idr_due_at(last_idr, Instant::now())
}

/// [`idr_due`] at `now`, on the clock `last_idr` was taken on.
pub fn idr_due_at(last_idr: Option<Instant>, now: Instant) -> bool {
    last_idr.is_none_or(|t| {
        now.saturating_duration_since(t)
            >= Duration::from_secs(l4f_video::KEYFRAME_INTERVAL_SECS as u64)
    })
}

/// The encode side of both capture backends: paces the captured frames to
/// the ladder's fps by time, and while nothing new arrives re-encodes the
/// last one whenever a keyframe is owed or due.
///
/// The idle re-encode keeps the last `CapturedFrame` and re-runs `process()`,
/// which survives converter rebuilds and the scalar fallback; the cost is one
/// held capture buffer and one conversion per idle IDR.
pub fn run_encode_loop<S: VideoSink, E: ShareEncoder>(
    slot: &FrameSlot,
    mut processor: FrameProcessor<S, E>,
    mut preview: impl Preview,
) {
    let mut last: Option<CapturedFrame> = None;
    let mut due = Instant::now();
    while processor.active.load(Ordering::Relaxed) {
        let Some(mut frame) = slot.take_timeout(IDLE_TICK) else {
            if let Some(frame) = &last {
                // A preview switched on over a still screen has nothing new
                // coming; it gets the last frame once
                if !preview.drawn() {
                    preview.show(frame);
                }
                if processor.keyframe_requested.load(Ordering::Relaxed)
                    || idr_due_at(processor.last_idr, (processor.clock)())
                {
                    processor.process(frame);
                }
            }
            continue;
        };
        let interval = processor.frame_interval();
        let now = Instant::now();
        let at = encode_at(due, now, interval);
        if at > now {
            std::thread::sleep(at - now);
            if let Some(newer) = slot.take_timeout(Duration::ZERO) {
                slot.recycle(std::mem::replace(&mut frame, newer).pixels);
            }
        }
        due = (due + interval).max(at);
        // Fresh frames only: the idle re-encode above repeats `last`, and a
        // still screen does not need the same picture sent to the UI again.
        preview.show(&frame);
        processor.process(&frame);
        if let Some(old) = last.replace(frame) {
            slot.recycle(old.pixels);
        }
    }
}
