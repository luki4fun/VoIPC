//! How long the TCP fallback's socket holds our video (1.17): a ping sent through it waits
//! behind every byte sent before it, so the oldest one still unanswered, past the link's least
//! round trip, is the queue there (the browser's `socketWaitMs`, web/backend/transport.ts). Our
//! camera's lane on the tunnel times its pings by this and waits while the queue is past the
//! camera's ack margin (cam-b review F3): Windows has no `TCP_NOTSENT_LOWAT` to keep the
//! kernel's part small, so an empty lane alone said nothing of the link there.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// A probe at most this often, while the camera sends (`PROBE_EVERY_MS`, lib/video-pacer.ts).
pub(crate) const PROBE_EVERY: Duration = Duration::from_millis(333);
/// A probe unanswered this long was dropped on the way (the relay may drop a ping): it times
/// nothing more (`PROBE_LOST_MS`).
pub(crate) const PROBE_LOST: Duration = Duration::from_secs(2);
/// Probes kept out at most.
const PROBES_KEPT: usize = 16;

/// The probes of one tunnel: sent by the camera's lane, answered through the datagram receiver.
#[derive(Default)]
pub(crate) struct TunnelProbes {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Out and not answered, oldest first: the stamp and when it went.
    out: VecDeque<(u32, Instant)>,
    /// The least round trip any probe took: the link with no queue of ours.
    least: Option<Duration>,
    last_sent: Option<Instant>,
}

impl TunnelProbes {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the next probe is due at `now`.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.inner()
            .last_sent
            .is_none_or(|t| now.saturating_duration_since(t) >= PROBE_EVERY)
    }

    /// The probe stamped `stamp` went into the tunnel at `now`.
    pub(crate) fn sent(&self, stamp: u32, now: Instant) {
        let mut inner = self.inner();
        inner.out.push_back((stamp, now));
        while inner.out.len() > PROBES_KEPT {
            inner.out.pop_front();
        }
        inner.last_sent = Some(now);
    }

    /// A pong for `stamp` came at `now`. Whether it answered a probe of ours (then it is not
    /// the latency the page shows). Answered in order: an older probe is not coming.
    pub(crate) fn answered(&self, stamp: u32, now: Instant) -> bool {
        let mut inner = self.inner();
        let Some(i) = inner.out.iter().position(|&(s, _)| s == stamp) else {
            return false;
        };
        let rtt = now.saturating_duration_since(inner.out[i].1);
        inner.least = Some(inner.least.map_or(rtt, |l| l.min(rtt)));
        inner.out.drain(..=i);
        true
    }

    /// How long the oldest probe still out has waited past the link's least round trip: our
    /// video waits in the socket at least that long. Zero with none out.
    pub(crate) fn wait(&self, now: Instant) -> Duration {
        let inner = self.inner();
        inner
            .out
            .iter()
            .map(|&(_, at)| now.saturating_duration_since(at))
            .find(|&age| age < PROBE_LOST)
            .map_or(Duration::ZERO, |age| {
                age.saturating_sub(inner.least.unwrap_or_default())
            })
    }
}

#[cfg(test)]
mod tests;
