use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::keys::{HEARTBEAT, TOP_UPS};
use crate::sender::tests::{advance, captured, processor, test_now, Scripted, Wire, DELTA, KEY};

/// A capture thread on the test clock: a frame at each scripted instant (µs from the script's
/// start), then nothing until `end_us`, where the share stops. Every wait moves the clock;
/// encodes take no time.
pub(crate) struct Script {
    /// When the script started, on the test clock.
    pub(crate) start: Instant,
    at: RefCell<VecDeque<Instant>>,
    end: Instant,
    pub(crate) active: Arc<AtomicBool>,
}

impl Script {
    pub(crate) fn new(at_us: &[u64], end_us: u64) -> Script {
        let start = test_now();
        let us = |t: u64| start + Duration::from_micros(t);
        Script {
            start,
            at: RefCell::new(at_us.iter().map(|t| us(*t)).collect()),
            end: us(end_us),
            active: Arc::new(AtomicBool::new(true)),
        }
    }

    /// When a frame came, in µs from the script's start.
    pub(crate) fn us_of(&self, frame: &CapturedFrame) -> u64 {
        frame.at.saturating_duration_since(self.start).as_micros() as u64
    }
}

/// The frame captured at `at`.
fn frame_at(at: Instant) -> CapturedFrame {
    CapturedFrame { at, ..captured() }
}

impl FrameSource for Script {
    fn take_timeout(&self, timeout: Duration) -> Option<CapturedFrame> {
        let now = test_now();
        let next = self.at.borrow().front().copied();
        match next {
            Some(t) if t <= now + timeout => {
                advance(t.saturating_duration_since(now));
                self.at.borrow_mut().pop_front();
                Some(frame_at(t))
            }
            _ if next.is_some() || now + timeout < self.end => {
                advance(timeout);
                None
            }
            _ => {
                self.active.store(false, Ordering::Relaxed);
                None
            }
        }
    }

    fn newest_after(&self, wait: Duration) -> Option<CapturedFrame> {
        advance(wait);
        let now = test_now();
        let mut at = self.at.borrow_mut();
        let mut newest = None;
        while let Some(t) = at.front().copied().filter(|t| *t <= now) {
            at.pop_front();
            newest = Some(t);
        }
        newest.map(frame_at)
    }

    fn recycle(&self, _: Vec<u8>) {}
}

/// The sharer's preview: none here.
pub(crate) struct NoPreview;

impl Preview for NoPreview {
    fn drawn(&self) -> bool {
        true
    }

    fn show(&mut self, _: &CapturedFrame) {}
}

/// Indices of the arrivals the encode loop encodes fresh, at level 0 (no fps divisor).
fn encoded(arrivals_us: &[u64], fps: u32) -> Vec<usize> {
    let script = Script::new(arrivals_us, arrivals_us.last().copied().unwrap_or(0) + 1);
    let mut p = processor(Scripted::at(0), Wire::default());
    p.level = 0;
    p.base_fps = fps;
    p.active = script.active.clone();
    let mut out = Vec::new();
    encode_loop(&script, &mut p, NoPreview, |_, frame, idle| {
        if !idle {
            let t = script.us_of(frame);
            out.push(
                arrivals_us
                    .iter()
                    .position(|a| *a == t)
                    .expect("a scripted frame"),
            );
        }
    });
    out
}

#[test]
fn pacing_holds_the_rate_without_dropping_the_last_frame() {
    // Paired buffers (two process callbacks in one loop pass) at 60 fps
    let paired: Vec<u64> = (0..60)
        .map(|k| (k / 2) * 33_333 + (k % 2) * 1_000)
        .collect();
    assert_eq!(encoded(&paired, 60).len(), 60);
    // A 144 Hz compositor paced to 60 fps, ending on its last frame
    let fast: Vec<u64> = (0..144).map(|k| k * 6_944).collect();
    let out = encoded(&fast, 60);
    assert!((59..=61).contains(&out.len()), "{} encoded", out.len());
    assert_eq!(out.last(), Some(&143));
}

/// 2.3 on the real loop: a share that goes still after its first frame sends that frame's key,
/// then the same picture as deltas on the next ten idle ticks (200 ms apart), then one a second,
/// and never a periodic key (it was a key every 4 s, each one coarser: FA-2 F2).
#[test]
fn a_still_screen_is_topped_up_then_kept_alive_and_never_sent_a_periodic_key() {
    let script = Script::new(&[0], 40_000_000);
    let wire = Wire::default();
    let mut p = processor(Scripted::at(0), wire.clone());
    // Watched at level 0 from the start: no ladder step, which would rebuild on a key
    p.level = 0;
    p.watched = true;
    p.keys.watch_started();
    p.active = script.active.clone();
    let mut out: Vec<(u64, u8)> = Vec::new();
    encode_loop(&script, &mut p, NoPreview, |p, frame, idle| {
        p.process(frame, !idle);
        let ms = test_now()
            .saturating_duration_since(script.start)
            .as_millis() as u64;
        out.extend(wire.0.take().iter().map(|bytes| (ms, bytes[0])));
    });
    assert_eq!(out[0], (0, KEY), "the first frame");
    let rest = &out[1..];
    assert!(
        rest.iter().all(|(_, t)| *t == DELTA),
        "deltas only: {rest:?}"
    );
    let at: Vec<u64> = rest.iter().map(|(ms, _)| *ms).collect();
    let top_ups: Vec<u64> = (1..=TOP_UPS as u64).map(|k| k * 200).collect();
    assert_eq!(&at[..TOP_UPS as usize], &top_ups[..]);
    let beat = HEARTBEAT.as_millis() as u64;
    assert!(
        at[TOP_UPS as usize..]
            .windows(2)
            .all(|w| w[1] - w[0] == beat),
        "then one a second: {at:?}"
    );
    assert_eq!(at.len(), TOP_UPS as usize + 37, "3 s to 39 s: {at:?}");
}

/// 2.7: each fresh frame is encoded (and sent) before the sharer's own preview sees it, so the
/// preview's scale, JPEG and base64 (~4 ms at 1080p, on up to 10 frames a second) never hold a
/// frame up on its way out (OP-F11).
#[test]
fn a_frame_goes_out_before_the_preview_sees_it() {
    struct Logged(std::rc::Rc<RefCell<Vec<&'static str>>>);
    impl Preview for Logged {
        fn drawn(&self) -> bool {
            true
        }

        fn show(&mut self, _: &CapturedFrame) {
            self.0.borrow_mut().push("preview");
        }
    }
    let log = std::rc::Rc::new(RefCell::new(Vec::new()));
    let script = Script::new(&[0, 33_333, 66_667], 70_000);
    let mut p = processor(Scripted::at(0), Wire::default());
    p.active = script.active.clone();
    encode_loop(&script, &mut p, Logged(log.clone()), |_, _, idle| {
        if !idle {
            log.borrow_mut().push("encode");
        }
    });
    assert_eq!(
        *log.borrow(),
        ["encode", "preview", "encode", "preview", "encode", "preview"]
    );
}
