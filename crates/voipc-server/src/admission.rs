//! Admitting connections before they sign in: each address's and site's connect budget,
//! and the slot a connection holds until it is a session.

use super::*;
use voipc_relay_rate::{limit_key, site_key};

/// One IP's connect budget, and when we last saw it. The timestamp is only
/// there so the map can be swept: the limiter itself carries no clock a
/// sweeper could read.
pub(super) struct ConnectRate {
    pub(crate) limiter: RateLimiter,
    pub(crate) last_seen: Instant,
}

/// Connection caps shared by the TCP (page) and QUIC accept loops.
///
/// Two pools. Every connection starts in the pre-authentication pool: page
/// loads, TLS and QUIC handshakes, sign-ins in progress. It moves to the main
/// pool when its session is authenticated (`promote`), and back when the
/// session ends (`demote`), so the accept loop always hands a pre slot back.
/// Idle page connections from a few addresses used to fill the one pool and
/// lock everybody out (1.0 audit H1-01); now they cannot touch what signed-in
/// sessions use, and filling the pre pool takes many addresses.
///
/// A file connection (HTTP/1.1 `/f/`) moves to a third, its own, once it has
/// shown a good ticket (`to_files`): it may run for minutes, and sixteen of
/// them behind one NAT held every pre slot voice joins from there need
/// (R1-06). Signed-in sessions' pool stays theirs too.
pub struct ConnLimits {
    pub(crate) pre_total: AtomicU32,
    pub(crate) pre_per_ip: DashMap<IpAddr, u32>,
    /// Per IPv6 /48 (one site), for the pre pool only: a /48 holds 65 536 /64s.
    pub(crate) pre_per_site: DashMap<IpAddr, u32>,
    pub(crate) files_total: AtomicU32,
    pub(crate) files_per_ip: DashMap<IpAddr, u32>,
    pub(crate) total: AtomicU32,
    /// Ceiling on concurrent connections, derived from `max_users` rather than
    /// fixed: a browser client holds two of these (page plus QUIC session or
    /// TCP tunnel), so a server told to take
    /// 300 users needs room for 600 connections. A constant here was a second,
    /// invisible `max_users` that no configuration could raise.
    pub(crate) max_total: u32,
    /// ...and per address, from `max_connections_per_ip`.
    pub(crate) max_per_ip: u32,
    pub(crate) per_ip: DashMap<IpAddr, u32>,
    /// ...and per IPv6 /48, whose 65 536 /64s each count as an address of their own above.
    pub(crate) max_per_site: u32,
    pub(crate) per_site: DashMap<IpAddr, u32>,
    /// Connect *attempts* per IP, which the counts above do not bound at all:
    /// a peer that opens a connection and drops it again hands its slot back
    /// every time, so the counts stay at one while it makes us pay for a TLS
    /// handshake as fast as it can dial. This is the only thing standing
    /// between that and the CPU.
    pub(crate) connect_rate: DashMap<IpAddr, ConnectRate>,
    /// When the connect-rate map was last swept. The sweep walks the whole map
    /// under every shard's write lock, so it runs on a timer rather than on
    /// every connect past the threshold — see `take_connect_token`.
    pub(crate) last_sweep: std::sync::Mutex<Instant>,
    /// Refused connects and how sessions ended, by `(kind, why)`, since the last
    /// minute's report (`take_counts`): the per-connect lines are debug only.
    pub(crate) counts:
        std::sync::Mutex<std::collections::BTreeMap<(&'static str, &'static str), u64>>,
    /// The last minute's report, one line each, for the admin's Load view.
    pub(crate) last_minute: std::sync::Mutex<Vec<String>>,
    /// The constants below, as this relay's size scales them (`new`).
    pub(crate) pre_total_max: u32,
    pub(crate) pre_per_ip_max: u32,
    pub(crate) pre_per_site_max: u32,
    pub(crate) files_total_max: u32,
    pub(crate) connect_burst: f64,
}

impl ConnLimits {
    /// Pre-authentication connections, per address (an office reconnecting
    /// after a restart arrives from one), per IPv6 /48, and in all. Idle ones
    /// cost a few kilobytes each. These and `CONNECT_BURST` are for the default
    /// `max_connections_per_ip` (32) and grow with it, and the pools in all grow
    /// with `max_users`: a relay with thousands behind one carrier's address raises
    /// the one setting, and a big relay's restart is not let back in 1024 at a time.
    pub(crate) const PRE_PER_IP: u32 = 16;
    pub(crate) const PRE_PER_SITE: u32 = 32;
    pub(crate) const PRE_TOTAL: u32 = 1024;
    /// File connections with a good ticket: as many per address as the pre
    /// pool takes, and as many in all.
    pub(crate) const FILES_TOTAL: u32 = 1024;

    /// Deliberately generous, because the thing this protects against is cheap
    /// to survive and the thing it can break is not.
    ///
    /// What it protects against is a dial-and-drop loop making the server pay
    /// for TLS handshakes; five a second per address is already nothing next
    /// to the work one voice channel does. What it can break is ordinary use:
    /// a browser spends several connects opening one session — the page, its
    /// reloads and the WebTransport handshake are separate attempts — and a
    /// whole office sits behind one address, so twenty people reconnecting
    /// after a server restart arrive as one burst from one IP. A tight bucket
    /// turns that into "the app will not connect", which is exactly what
    /// happened when this was first written with a burst of five.
    pub(crate) const CONNECT_BURST: f64 = 60.0;
    pub(crate) const CONNECT_REFILL: f64 = 5.0;
    /// The connect-rate map is the one thing here that a stranger can make
    /// grow: every IP that dials gets an entry, and the entry has to outlive
    /// the connection it refused or the refusal would be undone by the
    /// disconnect that follows it. So it is swept instead — but only once it
    /// is large enough to be worth sweeping, and only of entries whose bucket
    /// has long since refilled to full and therefore says nothing a fresh one
    /// would not.
    pub(crate) const MAX_RATE_ENTRIES: usize = 4096;
    pub(crate) const RATE_ENTRY_TTL: Duration = Duration::from_secs(60);

    /// A browser holds two slots (the HTTP/2 page connection and its QUIC
    /// session or TCP tunnel), a native client one (QUIC or tunnel) — hence
    /// the doubling, plus a little room for the ones mid-handshake and for a
    /// client racing QUIC against the tunnel.
    pub fn from_config(config: &ServerConfig) -> Self {
        Self::new(
            config.max_users.saturating_mul(2).saturating_add(16),
            config.max_connections_per_ip,
        )
    }

    pub fn new(max_total: u32, max_per_ip: u32) -> Self {
        let per_ip_scale = (max_per_ip / 32).max(1);
        let pools = Self::PRE_TOTAL.max(max_total / 10);
        Self {
            pre_total_max: pools,
            pre_per_ip_max: Self::PRE_PER_IP.saturating_mul(per_ip_scale),
            pre_per_site_max: Self::PRE_PER_SITE.saturating_mul(per_ip_scale),
            files_total_max: Self::FILES_TOTAL.max(pools),
            connect_burst: Self::CONNECT_BURST * per_ip_scale as f64,
            pre_total: AtomicU32::new(0),
            pre_per_ip: DashMap::new(),
            pre_per_site: DashMap::new(),
            files_total: AtomicU32::new(0),
            files_per_ip: DashMap::new(),
            total: AtomicU32::new(0),
            max_total,
            max_per_ip,
            per_ip: DashMap::new(),
            // About a quarter of `max_users` (`max_total` is twice that and a bit): a mobile
            // carrier has many phones in one /48, so it grows with the relay
            max_per_site: max_per_ip.max(max_total / 8),
            per_site: DashMap::new(),
            connect_rate: DashMap::new(),
            last_sweep: std::sync::Mutex::new(Instant::now()),
            counts: Default::default(),
            last_minute: Default::default(),
        }
    }

    /// One more of `(kind, why)` for the minute's report.
    pub fn count(&self, kind: &'static str, why: &'static str) {
        *self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry((kind, why))
            .or_insert(0) += 1;
    }

    /// The last minute's report (`set_last_minute`).
    pub fn last_minute(&self) -> Vec<String> {
        self.last_minute
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn set_last_minute(&self, lines: Vec<String>) {
        *self
            .last_minute
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = lines;
    }

    /// What was counted since the last call.
    pub fn take_counts(&self) -> std::collections::BTreeMap<(&'static str, &'static str), u64> {
        std::mem::take(
            &mut self
                .counts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Take a pre-authentication slot for `ip`. On `Err` nothing was taken;
    /// the value is the reason for the log line.
    pub fn acquire(&self, ip: IpAddr) -> Result<(), &'static str> {
        self.try_acquire(ip)
            .inspect_err(|why| self.count("refused", why))
    }

    pub(super) fn try_acquire(&self, ip: IpAddr) -> Result<(), &'static str> {
        let key = limit_key(ip);
        // First, because it is the cheapest refusal and the one that protects
        // the most expensive work.
        if !self.take_connect_token(key) {
            return Err("connect rate exceeded");
        }
        // Each count is checked and taken in one step (S-028): checked first
        // and added after, two connects at once could both pass at the cap
        if !reserve(&self.pre_total, self.pre_total_max) {
            return Err("pre-authentication limit reached");
        }
        let site = site_key(ip);
        if let Some(site) = site {
            let mut count = self.pre_per_site.entry(site).or_insert(0);
            if *count >= self.pre_per_site_max {
                drop(count);
                unreserve(&self.pre_total);
                return Err("per-site limit reached");
            }
            *count += 1;
        }
        {
            let mut count = self.pre_per_ip.entry(key).or_insert(0);
            if *count >= self.pre_per_ip_max {
                drop(count);
                if let Some(site) = site {
                    decrement(&self.pre_per_site, site);
                }
                unreserve(&self.pre_total);
                return Err("per-IP limit reached");
            }
            *count += 1;
        }
        Ok(())
    }

    /// An authenticated session moves `ip`'s slot from the pre pool to the
    /// main one. On `Err` it stays in the pre pool and the session is refused.
    pub fn promote(&self, ip: IpAddr) -> Result<(), &'static str> {
        self.try_promote(ip)
            .inspect_err(|why| self.count("refused", why))
    }

    pub(super) fn try_promote(&self, ip: IpAddr) -> Result<(), &'static str> {
        let key = limit_key(ip);
        if !reserve(&self.total, self.max_total) {
            return Err("the server has no room for another connection");
        }
        {
            let mut count = self.per_ip.entry(key).or_insert(0);
            if *count >= self.max_per_ip {
                drop(count);
                unreserve(&self.total);
                return Err("too many connections from your address");
            }
            *count += 1;
        }
        if let Some(site) = site_key(ip) {
            let mut count = self.per_site.entry(site).or_insert(0);
            if *count >= self.max_per_site {
                drop(count);
                decrement(&self.per_ip, key);
                unreserve(&self.total);
                return Err("too many connections from your network");
            }
            *count += 1;
        }
        self.release(ip);
        Ok(())
    }

    /// An authenticated session ended: its slot goes back to the pre pool,
    /// which the accept loop then releases.
    pub fn demote(&self, ip: IpAddr) {
        let key = limit_key(ip);
        let _ = self
            .total
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
        decrement(&self.per_ip, key);
        if let Some(site) = site_key(ip) {
            decrement(&self.per_site, site);
        }
        *self.pre_per_ip.entry(key).or_insert(0) += 1;
        if let Some(site) = site_key(ip) {
            *self.pre_per_site.entry(site).or_insert(0) += 1;
        }
        self.pre_total.fetch_add(1, Ordering::Relaxed);
    }

    /// A file connection showed a good ticket: its slot moves from the pre
    /// pool to the file one. `false` when that is full for `ip` or in all; it
    /// then stays in the pre pool.
    pub fn to_files(&self, ip: IpAddr) -> bool {
        let key = limit_key(ip);
        if !reserve(&self.files_total, self.files_total_max) {
            return false;
        }
        {
            let mut count = self.files_per_ip.entry(key).or_insert(0);
            if *count >= self.pre_per_ip_max {
                drop(count);
                unreserve(&self.files_total);
                return false;
            }
            *count += 1;
        }
        self.release(ip);
        true
    }

    /// That file connection ended: its slot goes back to the pre pool, which
    /// the accept loop then releases.
    pub fn back_from_files(&self, ip: IpAddr) {
        let key = limit_key(ip);
        let _ = self
            .files_total
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
        decrement(&self.files_per_ip, key);
        *self.pre_per_ip.entry(key).or_insert(0) += 1;
        if let Some(site) = site_key(ip) {
            *self.pre_per_site.entry(site).or_insert(0) += 1;
        }
        self.pre_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Spend one of `ip`'s connect tokens. Deliberately not undone by
    /// `release`: what is being paid for is the attempt, not the connection.
    pub(super) fn take_connect_token(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        if self.connect_rate.len() > Self::MAX_RATE_ENTRIES && sweep_due(&self.last_sweep) {
            self.connect_rate
                .retain(|_, e| now.duration_since(e.last_seen) < Self::RATE_ENTRY_TTL);
        }
        let mut entry = self.connect_rate.entry(ip).or_insert_with(|| ConnectRate {
            limiter: RateLimiter::new(self.connect_burst, Self::CONNECT_REFILL),
            last_seen: now,
        });
        entry.last_seen = now;
        entry.limiter.try_consume()
    }

    /// `acquire`, as a slot that is handed back when it is dropped.
    pub fn acquire_slot(self: &Arc<Self>, ip: IpAddr) -> Result<PreSlot, &'static str> {
        self.acquire(ip)?;
        Ok(PreSlot {
            limits: self.clone(),
            ip,
        })
    }

    /// Hand back a pre-authentication slot.
    pub fn release(&self, ip: IpAddr) {
        let _ = self
            .pre_total
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
        decrement(&self.pre_per_ip, limit_key(ip));
        if let Some(site) = site_key(ip) {
            decrement(&self.pre_per_site, site);
        }
        // `connect_rate` is untouched on purpose. Evicting the entry here
        // would hand the whole burst back on every disconnect, which is
        // exactly the pattern the budget exists to bound.
    }
}

/// A connection's pre-authentication slot, handed back when it is dropped: at
/// the end of the connection's task however that ends, a panic included
/// (S-025; `CleanupGuard` does the same for sessions, 1.0 audit H1-08).
pub struct PreSlot {
    pub(crate) limits: Arc<ConnLimits>,
    pub(crate) ip: IpAddr,
}

impl Drop for PreSlot {
    fn drop(&mut self) {
        self.limits.release(self.ip);
    }
}

/// Whether a table a stranger can make grow is swept now, `last` being when it last was: at
/// most once a `RATE_ENTRY_TTL`. A sweep is O(entries) and takes every shard's write lock,
/// while the thing that pushes a table past its threshold is a flood of distinct addresses,
/// so one per arrival means everybody pays for the flood, and it frees nothing at all while
/// the entries are younger than the TTL. On a timer a table's ceiling is one TTL of arrivals.
pub(crate) fn sweep_due(last: &std::sync::Mutex<Instant>) -> bool {
    let now = Instant::now();
    let mut last = last
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let due = now.saturating_duration_since(*last) >= ConnLimits::RATE_ENTRY_TTL;
    if due {
        *last = now;
    }
    due
}

/// One more on `counter`, unless it is at `cap`.
pub(super) fn reserve(counter: &AtomicU32, cap: u32) -> bool {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
            (v < cap).then_some(v + 1)
        })
        .is_ok()
}

/// Give back what `reserve` took.
pub(super) fn unreserve(counter: &AtomicU32) {
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_sub(1))
    });
}

pub(super) fn decrement(map: &DashMap<IpAddr, u32>, key: IpAddr) {
    if let Some(mut count) = map.get_mut(&key) {
        *count = count.saturating_sub(1);
        if *count > 0 {
            return;
        }
    }
    // Looked at again under the shard's lock: a connect may have counted itself since
    map.remove_if(&key, |_, count| *count == 0);
}

#[cfg(test)]
mod tests;
