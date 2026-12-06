use super::*;

const SHARER: SessionId = 7;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// The link's window at `at`, its path queued then (a round trip of 120 ms against a least of
/// 50 shows a queue).
fn window_queued(link: &ViewerLink, at: Instant) -> Option<u64> {
    link.saw_rtt(Duration::from_millis(120), at);
    link.window(at)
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
    link.admitted(1, 1000, false, t0);
    assert!(!link.behind(t0 + secs(10)));

    link.track_deliveries();
    link.saw_rtt(ms(80), t0);
    link.saw_rtt(ms(400), t0);
    link.admitted(1, 1000, false, t0);
    link.admitted(2, 1000, false, t0 + ms(30));
    link.admitted(3, 1000, false, t0 + ms(60));
    // Queued (400 ms against a least of 50), and 250 ms past the least round trip
    assert!(!link.behind(t0 + ms(300)));
    assert!(link.behind(t0 + ms(301)));

    // Frames are reported as their streams complete: frame 2 first, frame 1 still waits
    link.delivered(2, t0, true);
    assert!(link.behind(t0 + ms(340)));
    link.delivered(1, t0, true);
    assert!(!link.behind(t0 + ms(340)));
    assert!(link.behind(t0 + ms(361)));
    // A frame it never admitted (refused, or a feed's) changes nothing
    link.delivered(9, t0, true);
    assert!(link.behind(t0 + ms(361)));

    // A path that is not queued: frames waiting on a lossy link's retransmissions, or on a
    // keyframe's transfer, are no reason to drop what follows
    link.saw_rtt(ms(350), t0);
    assert!(!link.behind(t0 + secs(5)));
    link.saw_rtt(ms(351), t0);
    assert!(link.behind(t0 + secs(5)));
    link.delivered(3, t0, true);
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
    link.admitted(1, 1000, false, t0);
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
    link.admitted(1, 1000, false, t0);
    for s in 0..120 {
        // 2 s drained, then 12 s queued, over and over
        let rtt = if s % 14 < 2 { ms(50) } else { ms(1200) };
        link.saw_rtt(rtt, t0 + secs(s));
        assert_eq!(link.behind(t0 + secs(s)), rtt > ms(50), "at {s} s");
    }
}

#[test]
fn a_viewers_window_is_what_its_path_carries_in_two_least_round_trips_and_a_margin() {
    // W3f: the video handed to a viewer's connection and not yet delivered is bounded by
    // what its path carries, so a smaller link than the share no longer holds seconds of it
    // (quinn's 512 KiB send window) ahead of the viewer's voice.
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    // Nothing known yet: no bound
    assert_eq!(window_queued(&link, t0), None);
    assert!(link.fits(u64::MAX / 2, t0));
    link.saw_rtt(ms(50), t0);
    assert_eq!(window_queued(&link, t0), None, "a window without a rate");
    // 10 000 bytes into an empty path, delivered 100 ms later: 100 000 bytes a second
    link.admitted(1, 10_000, false, t0);
    link.delivered(1, t0 + ms(100), true);
    // 100 000 B/s x (2 x 50 ms + 20 ms)
    assert_eq!(window_queued(&link, t0), Some(12_000));
    // Alone, a frame larger than the window goes whole
    assert!(link.fits(1_000_000, t0));
    link.admitted(2, 8_000, false, t0 + ms(100));
    assert_eq!(link.in_flight_bytes(), 8_000);
    assert!(link.fits(4_000, t0));
    assert!(!link.fits(4_001, t0));
    // Delivered: room again
    link.delivered(2, t0 + ms(100), true);
    assert_eq!(link.in_flight_bytes(), 0);
    assert!(link.fits(1_000_000, t0));
}

#[test]
fn the_rate_is_the_most_delivered_lately_while_the_path_was_busy() {
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    link.saw_rtt(ms(50), t0);
    // Two frames back to back: the second one's sample runs from the first one's start (the
    // path was busy when it was handed over), 20 000 bytes in 200 ms
    link.admitted(1, 10_000, false, t0);
    link.admitted(2, 10_000, false, t0 + ms(10));
    link.delivered(1, t0 + ms(150), true);
    link.delivered(2, t0 + ms(200), true);
    // 100 000 B/s (the first: 10 000 in 150 ms is less) x 120 ms
    assert_eq!(window_queued(&link, t0), Some(12_000));
    // A slower sample does not lower it within the window ...
    link.admitted(3, 1_000, false, t0 + secs(1));
    link.delivered(3, t0 + secs(1) + ms(100), true);
    assert_eq!(window_queued(&link, t0), Some(12_000));
    // ... nor does a frame the viewer stopped (no sample), which leaves the flight all the same
    link.admitted(4, 1_000_000, false, t0 + secs(2));
    link.delivered(4, t0 + secs(2) + ms(1), false);
    assert_eq!(window_queued(&link, t0), Some(12_000));
    assert_eq!(link.in_flight_bytes(), 0);
    // A rate seen last more than `RATE_WINDOW` ago is forgotten: the path's rate is what it
    // delivers now
    link.admitted(5, 1_000, false, t0 + secs(6));
    link.delivered(5, t0 + secs(6) + ms(100), true);
    link.admitted(6, 1_000, false, t0 + secs(11));
    link.delivered(6, t0 + secs(11) + ms(100), true);
    // 10 000 B/s x 120 ms
    assert_eq!(window_queued(&link, t0), Some(1_200));
}

#[test]
fn a_link_whose_writer_reports_no_deliveries_has_no_window() {
    // The TCP tunnel: its writer has no per-frame acks
    let link = ViewerLink::default();
    let t0 = Instant::now();
    link.saw_rtt(Duration::from_millis(50), t0);
    link.admitted(1, 10_000, false, t0);
    link.delivered(1, t0 + Duration::from_millis(100), true);
    assert_eq!(window_queued(&link, t0), None);
    assert!(link.fits(u64::MAX / 2, t0));
}

#[test]
fn a_frames_time_in_flight_starts_when_all_of_it_was_handed_over() {
    // A sharer on a capped link sends a frame over tens of milliseconds: the time its viewer's
    // path needs starts when the relay has all of it, so its rate sample is the path's, not
    // the sharer's
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    link.saw_rtt(ms(50), t0);
    link.admitted(1, 10_000, false, t0);
    link.complete(1, t0 + ms(400));
    link.delivered(1, t0 + ms(500), true);
    // 10 000 bytes in 100 ms, not in 500: 100 000 B/s x 120 ms
    assert_eq!(window_queued(&link, t0), Some(12_000));
}

#[test]
fn a_viewer_cannot_carry_the_share_when_more_waits_than_its_path_delivered_lately() {
    // What waits at the relay against what the path delivered in the last 250 ms past its
    // least round trip: more waiting than that would not be through in that long either
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    link.saw_rtt(ms(50), t0);
    link.admitted(1, 1_000, false, t0);
    link.delivered(1, t0 + ms(100), true);
    assert!(!link.cannot_carry(1_000, t0 + ms(400)));
    assert!(link.cannot_carry(1_001, t0 + ms(400)));
    // 300 ms on, that delivery is no longer "lately"
    assert!(link.cannot_carry(1, t0 + ms(401)));
}

#[test]
fn a_path_that_shows_no_queue_is_not_held_to_its_window() {
    // On a lossy or jittery path a frame's stream often takes longer than two least round
    // trips: held to its window it would carry less than the share, and its rate samples
    // less again. Its window holds only while (and 2 s after) it showed a queue.
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    link.saw_rtt(ms(50), t0);
    link.admitted(1, 10_000, false, t0);
    link.delivered(1, t0 + ms(100), true);
    assert_eq!(link.window(t0), None);
    link.saw_rtt(ms(100), t0);
    assert_eq!(
        link.window(t0),
        None,
        "a round trip 50 ms over its least is no queue"
    );
    link.saw_rtt(ms(101), t0);
    assert_eq!(link.window(t0), Some(12_000));
    assert_eq!(link.window(t0 + ms(1999)), Some(12_000));
    assert_eq!(link.window(t0 + secs(2)), None);
}

#[test]
fn a_drop_while_held_keeps_the_window_until_its_keyframe_is_delivered() {
    // W3f review R1: a viewer that cannot carry the share is dropped until the next keyframe.
    // In that drop nothing flows, its path drains and shows no queue, and its hold lapsed after
    // 2 s: the keyframe and every delta behind it then went into its connection unbounded
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    link.saw_rtt(ms(50), t0);
    link.admitted(1, 10_000, false, t0);
    link.delivered(1, t0 + ms(100), true);
    assert_eq!(window_queued(&link, t0), Some(12_000));
    // A keyframe in flight when the drop comes is not the one that ends it
    link.admitted(2, 20_000, true, t0);
    link.dropped(t0);
    link.delivered(2, t0 + ms(300), true);
    // Ten seconds of a drained path (its least round trip): still held
    for s in 1..=10 {
        link.saw_rtt(ms(50), t0 + secs(s));
        assert_eq!(link.window(t0 + secs(s)), Some(12_000), "at {s} s");
    }
    // The drop's keyframe goes alone, and the delta behind it waits for room
    let key_at = t0 + secs(10);
    link.admitted(3, 20_000, true, key_at);
    assert!(!link.fits(1, key_at));
    // One the viewer stopped does not end the drop
    link.delivered(3, key_at + ms(10), false);
    assert_eq!(link.window(key_at + secs(5)), Some(12_000));
    // The next one delivered does, `HELD_FOR` later as after a queue the path showed
    link.admitted(4, 20_000, true, key_at + secs(5));
    let delivered = key_at + secs(5) + ms(200);
    link.delivered(4, delivered, true);
    assert_eq!(link.window(delivered + ms(1999)), Some(12_000));
    assert_eq!(link.window(delivered + secs(2)), None);

    // A drop on a path that is not held holds nothing
    let other = ViewerLink::default();
    other.track_deliveries();
    other.saw_rtt(ms(50), t0);
    other.admitted(1, 10_000, false, t0);
    other.delivered(1, t0 + ms(100), true);
    other.dropped(t0);
    assert_eq!(other.window(t0), None);
}
