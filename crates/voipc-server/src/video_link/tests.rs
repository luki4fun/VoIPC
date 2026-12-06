use super::*;

const SHARER: SessionId = 7;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// Which of a viewer's asks, one each second for `seconds`, reach the sharer.
fn asks_sent(link: &ViewerLink, start: Instant, seconds: u64) -> Vec<u64> {
    (0..seconds)
        .filter(|&s| link.ask_keyframe(SHARER, start + secs(s), || true))
        .collect()
}

#[test]
fn a_viewer_that_keeps_asking_costs_its_share_a_keyframe_per_gap_doubling_to_16_s() {
    // FA-3 F6: a viewer on a bad link asked once a second and got one keyframe a second, which
    // every viewer paid for. Now one per 4 s, then 8, then 16 while it keeps asking.
    let link = ViewerLink::default();
    assert_eq!(asks_sent(&link, Instant::now(), 45), [0, 4, 12, 28, 44]);
}

#[test]
fn a_viewer_that_was_quiet_starts_from_the_first_gap_again() {
    let link = ViewerLink::default();
    let t0 = Instant::now();
    assert!(link.ask_keyframe(SHARER, t0, || true));
    // One more ask inside the gap, then quiet for long
    assert!(!link.ask_keyframe(SHARER, t0 + secs(1), || true));
    assert!(link.ask_keyframe(SHARER, t0 + secs(30), || true));
    // ... so the next gap is the first one again, not a doubled one
    assert!(link.ask_keyframe(SHARER, t0 + secs(34), || true));
    // An ask that comes after the gap with none refused in it keeps the first gap
    assert!(link.ask_keyframe(SHARER, t0 + secs(39), || true));
    assert!(!link.ask_keyframe(SHARER, t0 + secs(42), || true));
}

#[test]
fn an_ask_the_share_refused_costs_the_viewer_nothing() {
    // The share's own budget said no (another viewer's keyframe is on its way, and it reaches
    // this viewer too): the viewer's next ask may go as soon as that budget allows.
    let link = ViewerLink::default();
    let t0 = Instant::now();
    assert!(!link.ask_keyframe(SHARER, t0, || false));
    assert!(link.ask_keyframe(SHARER, t0 + secs(1), || true));
    assert!(!link.ask_keyframe(SHARER, t0 + secs(2), || true));
}

#[test]
fn a_viewer_that_watches_another_share_starts_afresh() {
    let link = ViewerLink::default();
    let t0 = Instant::now();
    assert!(link.ask_keyframe(SHARER, t0, || true));
    assert!(link.ask_keyframe(SHARER + 1, t0 + secs(1), || true));
    assert!(!link.ask_keyframe(SHARER + 1, t0 + secs(2), || true));
}

#[test]
fn a_viewer_is_behind_when_its_path_is_queued_and_its_oldest_frame_waits_past_the_bound() {
    let link = ViewerLink::default();
    let t0 = Instant::now();
    let ms = Duration::from_millis;

    // Without a writer that reports deliveries (the TCP tunnel) nothing is tracked
    link.saw_rtt(ms(50), t0);
    link.saw_rtt(ms(400), t0);
    link.admitted(1, t0);
    assert!(!link.behind(t0 + secs(10)));

    link.track_deliveries();
    link.saw_rtt(ms(80), t0);
    link.saw_rtt(ms(400), t0);
    link.admitted(1, t0);
    link.admitted(2, t0 + ms(30));
    link.admitted(3, t0 + ms(60));
    // Queued (400 ms against a least of 50), and 250 ms past the least round trip
    assert!(!link.behind(t0 + ms(300)));
    assert!(link.behind(t0 + ms(301)));

    // Delivered in order: frame 2 says frame 1 is gone too
    link.delivered(2);
    assert!(!link.behind(t0 + ms(340)));
    assert!(link.behind(t0 + ms(361)));
    // A frame it never admitted (refused, or a feed's) changes nothing
    link.delivered(9);
    assert!(link.behind(t0 + ms(361)));

    // A path that is not queued: frames waiting on a lossy link's retransmissions, or on a
    // keyframe's transfer, are no reason to drop what follows
    link.saw_rtt(ms(350), t0);
    assert!(!link.behind(t0 + secs(5)));
    link.saw_rtt(ms(351), t0);
    assert!(link.behind(t0 + secs(5)));
    link.delivered(3);
    assert!(!link.behind(t0 + secs(60)));
}

#[test]
fn a_round_trip_that_rose_for_good_is_the_paths_after_a_window() {
    // W3 review R8: the least round trip was kept for the connection's life, so a path whose
    // round trip rose by more than `QUEUED_OVER` for good (a QUIC migration onto a longer path,
    // a VPN) was queued for ever, and its viewer behind for ever: deltas refused, keyframes
    // only. Now the least is the least of the last `LEAST_RTT_WINDOW`.
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    link.saw_rtt(ms(50), t0);
    // A frame waits long: behind is whether the path is queued
    link.admitted(1, t0);
    for s in 1..30 {
        link.saw_rtt(ms(400), t0 + secs(s));
        assert!(link.behind(t0 + secs(s)), "queued against 50 ms at {s} s");
    }
    // A window after the 50 ms was last seen, 400 ms is the path's round trip
    link.saw_rtt(ms(400), t0 + secs(30));
    assert!(!link.behind(t0 + secs(30)));
    // ... and a queue on it shows against that
    link.saw_rtt(ms(701), t0 + secs(31));
    assert!(link.behind(t0 + secs(31)));
}

#[test]
fn a_least_seen_again_within_the_window_is_kept() {
    // A viewer behind drains its queue while its deltas are refused, so its path shows its
    // least again now and then: that keeps the least, and its queues show against it
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    link.admitted(1, t0);
    for s in 0..120 {
        // 2 s drained, then 12 s queued, over and over
        let rtt = if s % 14 < 2 { ms(50) } else { ms(1200) };
        link.saw_rtt(rtt, t0 + secs(s));
        assert_eq!(link.behind(t0 + secs(s)), rtt > ms(50), "at {s} s");
    }
}
