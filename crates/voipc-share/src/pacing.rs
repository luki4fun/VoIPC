//! When the encode thread encodes: the captured frames paced to the ladder's rate by time, and
//! the last frame encoded again while nothing new comes, when the keyframe policy says so.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::codec::ShareEncoder;
use crate::sender::{FrameProcessor, VideoSink};
use crate::slot::{CapturedFrame, FrameSlot, FrameSource};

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
/// request nor a still screen's top-ups and heartbeat (`keys::Keys::idle`)
/// could be served from new frames, and a late joiner waited on a blank
/// viewer until something moved.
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

/// The encode side of both capture backends: paces the captured frames to
/// the ladder's fps by time, and while nothing new arrives re-encodes the
/// last one when the keyframe policy says so (`Keys::idle`: an owed or asked
/// key, a still screen's top-ups and heartbeats).
///
/// The idle re-encode keeps the last `CapturedFrame` and re-runs `process()`,
/// which survives converter rebuilds and the scalar fallback; the cost is one
/// held capture buffer and one conversion per idle IDR.
pub fn run_encode_loop<S: VideoSink, E: ShareEncoder>(
    slot: &FrameSlot,
    mut processor: FrameProcessor<S, E>,
    preview: impl Preview,
) {
    encode_loop(slot, &mut processor, preview, |p, frame, idle| {
        p.process(frame, !idle)
    });
}

/// [`run_encode_loop`] on any [`FrameSource`] and the processor's clock, with what one encode
/// does given: `FrameProcessor::process` in the app; the bench steps its own ladder plan and
/// watches what comes out. `encode`'s last argument says the frame is the last one again (the
/// idle tick), not a fresh one.
pub fn encode_loop<S: VideoSink, E: ShareEncoder>(
    slot: &impl FrameSource,
    processor: &mut FrameProcessor<S, E>,
    mut preview: impl Preview,
    mut encode: impl FnMut(&mut FrameProcessor<S, E>, &CapturedFrame, bool),
) {
    let mut last: Option<CapturedFrame> = None;
    let mut due = (processor.clock)();
    while processor.active.load(Ordering::Relaxed) {
        let Some(mut frame) = slot.take_timeout(IDLE_TICK) else {
            if let Some(frame) = &last {
                // An owed or asked key; else a still screen's top-up or heartbeat
                let now = (processor.clock)();
                if processor
                    .keys
                    .idle(&processor.keyframe_requests, now)
                    .is_some()
                {
                    encode(processor, frame, true);
                }
                // A preview switched on over a still screen has nothing new
                // coming; it gets the last frame once
                if !preview.drawn() {
                    preview.show(frame);
                }
            }
            continue;
        };
        let interval = processor.frame_interval();
        let now = (processor.clock)();
        let at = encode_at(due, now, interval);
        if at > now {
            if let Some(newer) = slot.newest_after(at - now) {
                slot.recycle(std::mem::replace(&mut frame, newer).pixels);
            }
        }
        due = (due + interval).max(at);
        // The frame goes out first: the preview (scale, JPEG, base64, ~4 ms at
        // 1080p on the frames it lands on) never holds it up (OP-F11).
        encode(processor, &frame, false);
        // Fresh frames only: the idle re-encode above repeats `last`, and a
        // still screen does not need the same picture sent to the UI again.
        preview.show(&frame);
        if let Some(old) = last.replace(frame) {
            slot.recycle(old.pixels);
        }
    }
}
