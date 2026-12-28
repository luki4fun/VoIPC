//! The connect budgets and pre-sign-in slots: per address, per IPv6 /64, /48 and /32, and
//! the relay's ceilings.

use super::*;
use std::net::Ipv4Addr;
use voipc_relay_rate::{block_key, limit_key, site_key};

/// The connection *counts* are handed back when a connection ends, so on
/// their own they let one peer dial as fast as it can as long as it hangs
/// up each time — and every one of those dials costs a TLS handshake.
#[test]
fn ipv6_is_counted_per_64_and_mapped_ipv4_as_ipv4() {
    let v6 = |s: &str| IpAddr::V6(s.parse().unwrap());
    let v4 = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));
    assert_eq!(limit_key(v4), v4);
    assert_eq!(
        limit_key(v6("::ffff:192.0.2.7")),
        v4,
        "a dual-stack socket's IPv4 peer"
    );
    assert_ne!(
        limit_key(v6("::ffff:192.0.2.7")),
        limit_key(v6("::ffff:192.0.2.8")),
        "IPv4 peers must not share one key"
    );
    assert_eq!(
        limit_key(v6("2001:db8:1:2::1")),
        limit_key(v6("2001:db8:1:2:ffff::9"))
    );
    assert_ne!(
        limit_key(v6("2001:db8:1:2::1")),
        limit_key(v6("2001:db8:1:3::1"))
    );
}

#[test]
fn a_site_is_a_48_and_a_block_a_32_and_ipv4_has_neither() {
    let v6 = |s: &str| IpAddr::V6(s.parse().unwrap());
    assert_eq!(site_key(v6("2001:db8:1:ffff::9")), Some(v6("2001:db8:1::")));
    assert_ne!(site_key(v6("2001:db8:1::1")), site_key(v6("2001:db8:2::1")));
    assert_eq!(block_key(v6("2001:db8:ffff:1::9")), Some(v6("2001:db8::")));
    assert_ne!(block_key(v6("2001:db8::1")), block_key(v6("2001:db9::1")));
    for ipv4 in [
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)),
        v6("::ffff:192.0.2.7"),
    ] {
        assert_eq!(site_key(ipv4), None);
        assert_eq!(block_key(ipv4), None);
    }
}

/// S-028: connects racing for one site's last pre slots (different /64s
/// of one /48, so neither the address nor the connect rate stops them)
/// never take more than its cap, and a refused one leaves no count.
#[test]
fn racing_connects_never_pass_the_cap() {
    let limits = ConnLimits::from_config(&ServerConfig::default());
    let n = 4 * ConnLimits::PRE_PER_SITE as usize;
    let start = std::sync::Barrier::new(n);
    let taken: u32 = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..n)
            .map(|i| {
                let (limits, start) = (&limits, &start);
                scope.spawn(move || {
                    let ip: IpAddr = format!("2001:db8:7:{i:x}::1").parse().unwrap();
                    start.wait();
                    limits.acquire(ip).is_ok() as u32
                })
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).sum()
    });
    assert_eq!(taken, ConnLimits::PRE_PER_SITE);
    assert_eq!(
        limits.pre_total.load(Ordering::Relaxed),
        ConnLimits::PRE_PER_SITE
    );
    let site: IpAddr = "2001:db8:7::".parse().unwrap();
    assert_eq!(
        *limits.pre_per_site.get(&site).unwrap(),
        ConnLimits::PRE_PER_SITE
    );
}

/// S-025: a slot is handed back when its connection's task ends, a panic
/// included.
#[tokio::test]
async fn a_panicking_connection_still_hands_its_slot_back() {
    let limits = Arc::new(ConnLimits::from_config(&ServerConfig::default()));
    let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9));
    let slot = limits.acquire_slot(ip).unwrap();
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 1);
    let task = tokio::spawn(async move {
        let _slot = slot;
        panic!("a bug in a connection's task");
    });
    assert!(task.await.is_err());
    assert_eq!(limits.pre_total.load(Ordering::Relaxed), 0);
    assert!(limits.pre_per_ip.get(&ip).is_none());
}

/// Rotating through one /64 is the same subscriber dialling again.
#[test]
fn the_per_ip_ceiling_holds_across_a_64() {
    let config = ServerConfig {
        max_connections_per_ip: 2,
        ..ServerConfig::default()
    };
    let limits = ConnLimits::from_config(&config);
    let v6 = |s: &str| IpAddr::V6(s.parse().unwrap());
    let signed_in = |s: &str| limits.acquire(v6(s)).and_then(|()| limits.promote(v6(s)));
    signed_in("2001:db8:1:2::1").unwrap();
    signed_in("2001:db8:1:2::2").unwrap();
    assert_eq!(
        signed_in("2001:db8:1:2::3"),
        Err("too many connections from your address")
    );
    assert!(
        signed_in("2001:db8:1:3::1").is_ok(),
        "the next /64 is somebody else"
    );
    limits.demote(v6("2001:db8:1:2::1"));
    limits.release(v6("2001:db8:1:2::1"));
    assert!(
        signed_in("2001:db8:1:2::4").is_ok(),
        "released under the same key"
    );
}

/// H1-01: connections that never sign in (idle page loads, stalled
/// handshakes) fill only their own pool, per address and per IPv6 site,
/// and never the room signed-in sessions use.
/// The defaults are the limits as they always were; a big relay's settings scale them.
#[test]
fn the_limits_grow_with_the_relay_and_the_address() {
    let small = ConnLimits::from_config(&ServerConfig::default());
    assert_eq!(
        (
            small.pre_total_max,
            small.pre_per_ip_max,
            small.pre_per_site_max
        ),
        (
            ConnLimits::PRE_TOTAL,
            ConnLimits::PRE_PER_IP,
            ConnLimits::PRE_PER_SITE
        )
    );
    assert_eq!(small.files_total_max, ConnLimits::FILES_TOTAL);
    assert_eq!(small.connect_burst, ConnLimits::CONNECT_BURST);

    let config = ServerConfig {
        max_users: 100_000,
        max_connections_per_ip: 640,
        ..ServerConfig::default()
    };
    let big = ConnLimits::from_config(&config);
    assert_eq!(big.pre_total_max, 20_001, "a fifth of max_users");
    assert_eq!(big.files_total_max, 20_001);
    assert_eq!((big.pre_per_ip_max, big.pre_per_site_max), (320, 640));
    assert_eq!(big.connect_burst, 1200.0);
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
    for _ in 0..320 {
        big.acquire(ip).unwrap();
    }
    assert_eq!(big.acquire(ip), Err("per-IP limit reached"));
}

#[test]
fn idle_connections_cannot_take_the_room_signed_in_sessions_use() {
    let limits = ConnLimits::from_config(&ServerConfig::default());
    let a = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7));
    for _ in 0..ConnLimits::PRE_PER_IP {
        limits.acquire(a).unwrap();
    }
    assert_eq!(limits.acquire(a), Err("per-IP limit reached"));
    // Somebody else still gets in, and signs in
    let b = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8));
    limits.acquire(b).unwrap();
    limits.promote(b).unwrap();
    assert_eq!(
        limits.total.load(Ordering::Relaxed),
        1,
        "only the signed-in session takes main room"
    );
    // A whole IPv6 site cannot rotate through its /64s
    let site = |n: u16| IpAddr::V6(std::net::Ipv6Addr::new(0x2001, 0xdb8, 7, n, 0, 0, 0, 1));
    for n in 0..ConnLimits::PRE_PER_SITE as u16 {
        limits.acquire(site(n)).unwrap();
    }
    assert_eq!(limits.acquire(site(999)), Err("per-site limit reached"));
    // A signed-in session that ends hands its slot back through the pre pool
    limits.demote(b);
    limits.release(b);
    assert_eq!(limits.total.load(Ordering::Relaxed), 0);
    assert!(limits.pre_per_ip.get(&b).is_none());
}

#[test]
fn connects_from_one_ip_are_rate_limited() {
    let limits = ConnLimits::from_config(&ServerConfig::default());
    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));

    for _ in 0..ConnLimits::CONNECT_BURST as usize {
        limits.acquire(ip).expect("the burst is allowed through");
        limits.release(ip);
    }

    assert_eq!(
        limits.acquire(ip),
        Err("connect rate exceeded"),
        "releasing the slots handed the connect budget back"
    );

    // Somebody else's budget is their own: one noisy IP must not be able
    // to shut the server to everybody.
    let other = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
    assert!(limits.acquire(other).is_ok());
}

/// A server told to hold more users has to be able to hold their
/// connections. Until 0.9.0 both ceilings were constants, so `max_users`
/// above 256 — or above 128, for browser clients, which take two slots
/// each — was a number in a config file that nothing read.
#[test]
fn the_connection_ceiling_follows_max_users() {
    let config = ServerConfig {
        max_users: 300,
        max_connections_per_ip: 2,
        ..ServerConfig::default()
    };
    let limits = ConnLimits::from_config(&config);
    assert_eq!(limits.max_total, 616, "two slots per user, plus handshakes");
    assert_eq!(limits.max_per_ip, 2);

    let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3));
    for _ in 0..3 {
        limits.acquire(ip).unwrap();
    }
    limits.promote(ip).unwrap();
    limits.promote(ip).unwrap();
    assert_eq!(
        limits.promote(ip),
        Err("too many connections from your address")
    );
}

/// The connect-rate map is the one table a stranger can grow, and the
/// sweep that bounds it walks every entry under every shard's write lock.
/// Running it per connect past the threshold — which is what a flood of
/// distinct addresses produces — puts that walk in the path of every accept
/// on the server, and frees nothing at all while the entries are younger
/// than the TTL they are swept by.
#[test]
fn the_connect_table_is_swept_on_a_timer_not_on_every_connect() {
    let limits = ConnLimits::from_config(&ServerConfig::default());
    for i in 0..=ConnLimits::MAX_RATE_ENTRIES as u32 {
        let ip = IpAddr::V4(Ipv4Addr::from(i.to_be_bytes()));
        let _ = limits.acquire(ip);
    }
    assert!(limits.connect_rate.len() > ConnLimits::MAX_RATE_ENTRIES);

    // Every one of those is fresh, so a sweep would free nothing — and the
    // next connect must not pay for walking them to find that out. The
    // timer was set when the limits were built, so no sweep is due yet.
    let before = *limits.last_sweep.lock().unwrap();
    let _ = limits.acquire(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)));
    assert_eq!(
        *limits.last_sweep.lock().unwrap(),
        before,
        "a sweep ran while the last one was still within its TTL"
    );

    // Once one is due, it runs — and the entries, still fresh, survive it.
    *limits.last_sweep.lock().unwrap() = Instant::now() - ConnLimits::RATE_ENTRY_TTL;
    let _ = limits.acquire(IpAddr::V4(Ipv4Addr::new(9, 9, 9, 8)));
    assert!(*limits.last_sweep.lock().unwrap() > before);
    assert!(limits.connect_rate.len() > ConnLimits::MAX_RATE_ENTRIES);
}

/// One IPv6 site has 65 536 /64s, each an address of its own: signed in, they share a cap too.
#[test]
fn a_site_cannot_take_every_signed_in_slot_through_its_64s() {
    let config = ServerConfig {
        max_users: 2000,
        ..ServerConfig::default()
    };
    let limits = ConnLimits::from_config(&config);
    let site =
        |s: u16, n: u16| IpAddr::V6(std::net::Ipv6Addr::new(0x2001, 0xdb8, s, n, 0, 0, 0, 1));
    let cap = limits.max_per_site as u16;
    assert_eq!(cap, 502, "a quarter of max_users");
    for n in 0..cap {
        limits.acquire(site(7, n)).unwrap();
        limits.promote(site(7, n)).unwrap();
    }
    limits.acquire(site(7, cap)).unwrap();
    assert_eq!(
        limits.promote(site(7, cap)),
        Err("too many connections from your network")
    );
    assert!(
        limits.per_ip.get(&limit_key(site(7, cap))).is_none(),
        "a refused one leaves no count"
    );
    assert_eq!(limits.total.load(Ordering::Relaxed), u32::from(cap));
    // Another site is not held back, and a slot given back is one to take
    limits.acquire(site(8, 0)).unwrap();
    limits.promote(site(8, 0)).unwrap();
    limits.demote(site(7, 0));
    limits.promote(site(7, cap)).unwrap();
}

/// An address's last connection ends while its next one starts: the count the new one just
/// took stays, or it would stand outside its caps for as long as it lives.
#[test]
fn a_count_taken_while_the_last_one_ends_is_not_lost() {
    let counts: DashMap<IpAddr, u32> = DashMap::new();
    let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 11));
    let lost: u32 = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut lost = 0;
                    for _ in 0..100_000 {
                        *counts.entry(ip).or_insert(0) += 1;
                        // Its own is among them until it gives it back
                        lost += counts.get(&ip).is_none_or(|n| *n == 0) as u32;
                        decrement(&counts, ip);
                    }
                    lost
                })
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).sum()
    });
    assert_eq!(lost, 0);
    assert!(counts.is_empty(), "nothing is left of an address that left");
}
