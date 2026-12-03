//! The clock the voice pipeline's timing rules read.
//!
//! The jitter buffer's grow cooldown and decay, a lane's idle prune and the
//! mixer's statistics window all read the time. The app runs them on
//! [`WallClock`]; the voice bench (`examples/voice_bench`) passes a virtual
//! clock, so the same code runs a minute of call in a second, repeatably.

use std::time::Instant;

/// Where "now" comes from.
pub trait Clock {
    fn now(&self) -> Instant;
}

/// The real time: [`Instant::now`].
#[derive(Clone, Copy, Debug, Default)]
pub struct WallClock;

impl Clock for WallClock {
    #[inline]
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A clock that only moves when told to, for tests.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestClock {
    base: Instant,
    offset: std::rc::Rc<std::cell::Cell<std::time::Duration>>,
}

#[cfg(test)]
impl TestClock {
    pub(crate) fn new() -> Self {
        Self {
            base: Instant::now(),
            offset: Default::default(),
        }
    }

    pub(crate) fn advance(&self, by: std::time::Duration) {
        self.offset.set(self.offset.get() + by);
    }
}

#[cfg(test)]
impl Clock for TestClock {
    fn now(&self) -> Instant {
        self.base + self.offset.get()
    }
}
