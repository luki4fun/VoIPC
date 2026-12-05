//! The capture thread's hand-over to the encode thread: the newest captured frame, held in one
//! slot that a newer frame overwrites, and the pixel buffers handed back for reuse.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
// Windows capture only ever delivers BGRA; PipeWire delivers the rest
pub enum PixFmt {
    Bgra,
    Bgrx,
    Rgba,
    Rgbx,
    Unknown,
}

/// Raw captured frame data passed from the capture thread to the encode thread.
pub struct CapturedFrame {
    pub pixels: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub fmt: PixFmt,
}

/// Single-slot buffer for passing the latest captured frame to the encode thread.
/// Older frames are silently overwritten — the encoder always processes the most
/// recent frame. This prevents the capture thread from ever blocking on encoding.
pub struct FrameSlot {
    frame: std::sync::Mutex<Option<CapturedFrame>>,
    notify: std::sync::Condvar,
    active: Arc<AtomicBool>,
    /// Consumed pixel buffers returned by the encode thread for reuse.
    /// Without this, `put` only hands back a buffer when it displaces an
    /// unconsumed frame — i.e. the keeping-up case allocates every frame.
    spare: std::sync::Mutex<Vec<Vec<u8>>>,
}

impl FrameSlot {
    pub fn new(active: Arc<AtomicBool>) -> Self {
        Self {
            frame: std::sync::Mutex::new(None),
            notify: std::sync::Condvar::new(),
            active,
            spare: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Return a consumed frame's buffer to the capture thread (capped at 2).
    pub fn recycle(&self, mut buf: Vec<u8>) {
        buf.clear();
        let mut spares = self.spare.lock().unwrap_or_else(PoisonError::into_inner);
        if spares.len() < 2 {
            spares.push(buf);
        }
    }

    /// Grab a recycled buffer, if one is available.
    pub fn take_spare(&self) -> Option<Vec<u8>> {
        self.spare
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
    }

    /// Store a new frame, returning the old one (if any) for buffer reuse.
    pub fn put(&self, frame: CapturedFrame) -> Option<CapturedFrame> {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        let old = slot.replace(frame);
        self.notify.notify_one();
        old
    }

    /// Take the current frame, waiting up to `timeout` for one
    /// (`Duration::ZERO` just looks). `None` on timeout or once active is
    /// cleared.
    pub fn take_timeout(&self, timeout: Duration) -> Option<CapturedFrame> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if !self.active.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(frame) = slot.take() {
                return Some(frame);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            // Capped: teardown only clears `active`, it does not notify
            let (guard, _) = self
                .notify
                .wait_timeout(slot, (deadline - now).min(Duration::from_millis(50)))
                .unwrap_or_else(|p| p.into_inner());
            slot = guard;
        }
    }
}
