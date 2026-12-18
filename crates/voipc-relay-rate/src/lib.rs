//! The budgets the relay keeps: token buckets (how much of something a connection, an
//! address or a share may still do, refilled at a steady rate up to a cap), and the
//! address key a budget is kept under.

use std::net::IpAddr;
use std::time::Instant;

/// A token bucket over an explicit clock.
pub struct Bucket {
    left: f64,
    cap: f64,
    per_sec: f64,
    at: Instant,
}

impl Bucket {
    pub fn new(cap: f64, per_sec: f64, now: Instant) -> Bucket {
        Bucket {
            left: cap,
            cap,
            per_sec,
            at: now,
        }
    }

    pub fn has(&mut self, n: f64, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.left = (self.left + dt * self.per_sec).min(self.cap);
        self.at = self.at.max(now);
        self.left >= n
    }

    pub fn full(&mut self, now: Instant) -> bool {
        self.has(self.cap, now)
    }

    /// Spend `n` that [`Bucket::has`] already found, when two buckets must
    /// both have it before either is spent.
    pub fn spend(&mut self, n: f64) {
        self.left -= n;
    }

    /// Spend `n` if there is that much.
    pub fn take(&mut self, n: f64, now: Instant) -> bool {
        let ok = self.has(n, now);
        if ok {
            self.left -= n;
        }
        ok
    }
}

/// A [`Bucket`] on the real clock, counted in messages.
pub struct RateLimiter(Bucket);

impl RateLimiter {
    pub fn new(max_tokens: f64, refill_rate: f64) -> Self {
        Self(Bucket::new(max_tokens, refill_rate, Instant::now()))
    }

    /// Whether the bucket has refilled completely.
    pub fn is_full(&mut self) -> bool {
        self.0.full(Instant::now())
    }

    /// Whether one token is there, without taking it.
    pub fn has_token(&mut self) -> bool {
        self.0.has(1.0, Instant::now())
    }

    /// Try to consume one token. Returns true if allowed, false if rate-limited.
    pub fn try_consume(&mut self) -> bool {
        self.0.take(1.0, Instant::now())
    }

    /// `try_consume`, for a budget counted in something other than messages.
    pub fn try_consume_n(&mut self, n: f64) -> bool {
        self.0.take(n, Instant::now())
    }
}

/// An IPv6 address's /48, the usual size of one site's allocation; `None` for
/// IPv4, where a shared prefix is as often a carrier's NAT as one site.
pub fn site_key(ip: IpAddr) -> Option<IpAddr> {
    match ip.to_canonical() {
        IpAddr::V6(v6) => Some(IpAddr::V6((u128::from(v6) & !((1u128 << 80) - 1)).into())),
        IpAddr::V4(_) => None,
    }
}

/// An IPv6 address's /32, the usual size of what one network holds and leases out;
/// `None` for IPv4, as `site_key`.
pub fn block_key(ip: IpAddr) -> Option<IpAddr> {
    match ip.to_canonical() {
        IpAddr::V6(v6) => Some(IpAddr::V6((u128::from(v6) & !((1u128 << 96) - 1)).into())),
        IpAddr::V4(_) => None,
    }
}

/// Who a connection is counted against: an IPv4 address, or an IPv6 /64.
///
/// One subscriber gets a whole /64 — 2^64 addresses to dial from — so per
/// address, the per-IP ceiling and the connect-rate bucket bounded nothing for
/// anyone on IPv6. Canonical first: a dual-stack socket reports IPv4 peers as
/// `::ffff:a.b.c.d`, and masking that would count every IPv4 client as one.
pub fn limit_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let prefix = u128::from(v6) & !((1u128 << 64) - 1);
            IpAddr::V6(prefix.into())
        }
        v4 => v4,
    }
}
