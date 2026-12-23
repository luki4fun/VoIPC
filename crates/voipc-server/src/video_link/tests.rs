use super::*;
use crate::video_stream::Stream;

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

/// Which of a viewer's asks, one each second for `seconds`, reach the sharer, whose share goes
/// on meanwhile.
fn asks_sent(link: &ViewerLink, start: Instant, seconds: u64) -> Vec<u64> {
    (0..seconds)
        .filter(|&s| {
            link.saw_share(start + secs(s));
            link.ask_keyframe(SHARER, start + secs(s), || true)
        })
        .collect()
}

/// A viewer's link whose path has room: deliveries reported, its round trip at its least.
fn with_room(t0: Instant) -> ViewerLink {
    let link = ViewerLink::default();
    link.track_deliveries();
    link.saw_rtt(Duration::from_millis(50), t0);
    link
}

/// A viewer's link that cannot carry the share: its path showed a queue (120 ms against a
/// least of 50) and a drop came then, which holds it until a keyframe is delivered.
fn held(t0: Instant) -> ViewerLink {
    let link = with_room(t0);
    link.saw_rtt(Duration::from_millis(120), t0);
    link.saw_share(t0);
    link.dropped(t0);
    link
}

#[test]
fn a_viewer_whose_path_has_room_has_its_keyframe_asked_within_2_s() {
    // FA-3 F6: a viewer on a bad link asked once a second and got one keyframe a second, which
    // every viewer paid for. On a lossy path that carries the share: one per 2 s (W5: 4 s
    // doubling to 16 s froze the share bench's lossy viewer of two for 6-16 s).
    let t0 = Instant::now();
    let link = with_room(t0);
    assert_eq!(asks_sent(&link, t0, 11), [0, 2, 4, 6, 8, 10]);
}

#[test]
fn a_viewer_that_cannot_carry_the_share_costs_it_a_keyframe_per_gap_doubling_to_16_s() {
    // Each keyframe goes whole into a link that cannot carry the share, and the viewer's voice
    // waits behind it (W3f: a keyframe every 2 s made the bench's slow viewer hear its sharer
    // late 34-41 % of the time): one per 4 s, then 8, then 16 while it keeps asking
    let t0 = Instant::now();
    assert_eq!(asks_sent(&held(t0), t0, 45), [0, 4, 12, 28, 44]);
    // So too where nothing tells how the path is (the TCP tunnel: no deliveries reported)
    assert_eq!(
        asks_sent(&ViewerLink::default(), t0, 45),
        [0, 4, 12, 28, 44]
    );
}

#[test]
fn a_viewer_that_was_quiet_starts_from_the_first_gap_again() {
    let t0 = Instant::now();
    let link = held(t0);
    assert!(link.ask_keyframe(SHARER, t0, || true));
    // One more ask inside the gap, then quiet for long
    assert!(!link.ask_keyframe(SHARER, t0 + secs(1), || true));
    assert!(link.ask_keyframe(SHARER, t0 + secs(30), || true));
    // ... so the next gap is the first one again, not a doubled one
    assert!(link.ask_keyframe(SHARER, t0 + secs(34), || true));
    // An ask that comes after the gap with none refused in it keeps the first gap
    assert!(link.ask_keyframe(SHARER, t0 + secs(39), || true));
    link.saw_share(t0 + secs(42));
    assert!(!link.ask_keyframe(SHARER, t0 + secs(42), || true));
}

#[test]
fn the_gap_follows_the_path() {
    // W5: the gap is the path's now, counted from the last ask, whichever gap that one kept
    let t0 = Instant::now();
    let ms = Duration::from_millis;
    let link = held(t0);
    assert!(link.ask_keyframe(SHARER, t0, || true));
    assert!(
        !link.ask_keyframe(SHARER, t0 + secs(2), || true),
        "held: 4 s"
    );
    // The drop's keyframe is delivered: held `HELD_FOR` more, then the path has room
    link.admitted(1, 1_000, true, t0 + secs(2));
    link.delivered(1, t0 + ms(2500), true);
    assert!(
        !link.ask_keyframe(SHARER, t0 + ms(3000), || true),
        "held: 4 s"
    );
    assert!(
        link.ask_keyframe(SHARER, t0 + ms(4500), || true),
        "room: 2 s"
    );
    assert!(
        !link.ask_keyframe(SHARER, t0 + ms(6000), || true),
        "room: 2 s"
    );
    assert!(
        link.ask_keyframe(SHARER, t0 + ms(6500), || true),
        "room: 2 s"
    );
    // A queue and a drop again: held, the gap 4 s from the last ask, doubled after it as the
    // viewer kept asking
    link.saw_rtt(ms(121), t0 + secs(7));
    link.dropped(t0 + secs(7));
    for s in 7..=10 {
        link.saw_share(t0 + secs(s));
        assert!(
            !link.ask_keyframe(SHARER, t0 + secs(s), || true),
            "held: 4 s, at {s} s"
        );
    }
    assert!(link.ask_keyframe(SHARER, t0 + ms(10_500), || true));
    link.saw_share(t0 + secs(18));
    assert!(
        !link.ask_keyframe(SHARER, t0 + ms(18_499), || true),
        "held: 8 s"
    );
    assert!(link.ask_keyframe(SHARER, t0 + ms(18_500), || true));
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

/// When a drop's asks reach the sharer, its frames refused every 100 ms from `from` for
/// `seconds` (the drop starting with the first), and how many asks its gap was asked for.
fn drop_asks_sent(link: &ViewerLink, from: Instant, seconds: u64) -> (Vec<Duration>, usize) {
    let mut tried = 0;
    let sent = (0..seconds * 10)
        .map(|tenth| Duration::from_millis(100 * tenth))
        .filter(|&after| {
            link.saw_share(from + after);
            link.drop_waits(SHARER, from + after, after.is_zero(), || {
                tried += 1;
                true
            })
        })
        .collect();
    (sent, tried)
}

#[test]
fn a_drop_that_starts_inside_the_gap_is_asked_for_when_the_gap_opens() {
    // W3 review R1: a drop asked for its keyframe only when it started. One that started
    // while the viewer's gap was closed (behind again right after the keyframe that ended the
    // last one) asked nobody, and the viewer, which got that keyframe whole, had nothing to
    // ask by: it froze until whatever keyframe came, the sharer's 30 s one at worst.
    let t0 = Instant::now();
    let link = with_room(t0);
    // The first drop asks at once; its keyframe ends it at once
    assert_eq!(drop_asks_sent(&link, t0, 1), (vec![Duration::ZERO], 1));
    // Behind again half a second later, for long: asked within 2 s of its start (the gap
    // opens 2 s after the first ask), then each time the gap opens again
    let from = t0 + Duration::from_millis(500);
    let (sent, _) = drop_asks_sent(&link, from, 9);
    let at = |after: &Duration| (from + *after - t0).as_millis();
    assert_eq!(
        sent.iter().map(at).collect::<Vec<_>>(),
        [2500, 4500, 6500, 8500]
    );
    // A path that cannot carry the share is asked for when a drop starts, within its gap, and
    // not again: each keyframe goes whole into it, and its voice waits behind that (W5)
    let link = held(t0);
    assert_eq!(drop_asks_sent(&link, t0, 1), (vec![Duration::ZERO], 1));
    assert_eq!(drop_asks_sent(&link, from, 14), (vec![], 0));
    assert_eq!(
        drop_asks_sent(&link, t0 + secs(15), 1),
        (vec![Duration::ZERO], 1)
    );
}

#[test]
fn a_drop_tries_its_gap_at_most_once_a_second() {
    // As an app that waits for a keyframe: a refused frame every 100 ms tries the gap once a
    // second, so a drop whose keyframe comes within a second asks once and no more
    let t0 = Instant::now();
    let link = with_room(t0);
    assert_eq!(drop_asks_sent(&link, t0, 1), (vec![Duration::ZERO], 1));
    // A second drop 30 s later starts afresh and tries again at once
    let link = with_room(t0);
    assert!(link.drop_waits(SHARER, t0, true, || true));
    assert!(!link.drop_waits(SHARER, t0 + Duration::from_millis(900), false, || true));
    let later = t0 + secs(30);
    assert!(link.drop_waits(SHARER, later, true, || true));
    assert!(!link.drop_waits(SHARER, later + secs(1), false, || true));
    assert!(link.drop_waits(SHARER, later + secs(2), false, || true));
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
        link.saw_share(t0 + secs(s));
        assert_eq!(link.window(t0 + secs(s)), Some(12_000), "at {s} s");
    }
    // The drop's keyframe goes alone, and the delta behind it waits for room
    let key_at = t0 + secs(10);
    link.admitted(3, 20_000, true, key_at);
    assert!(!link.fits(1, key_at));
    // One the viewer stopped does not end the drop
    link.delivered(3, key_at + ms(10), false);
    link.saw_share(key_at + secs(5));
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

/// A share that ends in a drop (its sharer stopped, the viewer closed it or went to an edge)
/// sends no keyframe over this link any more: the drop's hold ends with it, or the viewer's
/// cameras would give way to nothing until it reconnects.
#[test]
fn a_drops_hold_ends_with_the_share() {
    let t0 = Instant::now();
    let link = ViewerLink::default();
    link.track_deliveries();
    link.saw_rtt(Duration::from_millis(50), t0);
    link.admitted(1, 10_000, false, t0);
    link.delivered(1, t0 + Duration::from_millis(100), true);
    assert!(window_queued(&link, t0).is_some());
    link.saw_share(t0);
    link.dropped(t0);
    // Its refused frames go on: held, however long
    link.saw_share(t0 + secs(20));
    assert!(link.window(t0 + secs(20) + SHARE_LATELY / 2).is_some());
    // They end
    assert_eq!(link.window(t0 + secs(20) + SHARE_LATELY), None);
}

/// A frame of camera 8.
fn camera(id: u32) -> FrameKey {
    FrameKey {
        stream: Stream::camera(8),
        id,
    }
}

/// `link` measures a round trip of about `rtt` every 40 ms for `lasts` (somebody talks), with a
/// frame of a camera let in each time cameras need not yield, and delivered before the next.
/// When it ended.
fn cameras_come(link: &ViewerLink, rtt: Duration, lasts: Duration, from: Instant) -> Instant {
    let mut now = from;
    let mut wobble = Duration::ZERO;
    while now < from + lasts {
        link.saw_rtt(rtt + wobble, now);
        wobble = Duration::from_micros(300) - wobble;
        if !link.cameras_yield(now) {
            link.admitted(camera(1), 500, false, now);
            link.delivered(camera(1), now + Duration::from_millis(20), true);
        }
        now += Duration::from_millis(40);
    }
    now
}

/// A round trip that rises and stays so whether the cameras send or not (a download on the same
/// line, a longer way) is that path from then on: they wait until the least one is forgotten.
#[test]
fn a_rise_that_stays_holds_cameras_back_until_the_least_round_trip_is_forgotten() {
    let t0 = Instant::now();
    let link = with_room(t0);
    let raised = Duration::from_millis(105);
    let gives_way = |now| link.cameras_yield(now) && link.window(now).is_some();
    let now = cameras_come(&link, raised, Duration::from_millis(1_500), t0);
    assert!(gives_way(now));
    let now = cameras_come(&link, raised, LEAST_RTT_WINDOW + HELD_FOR, now);
    assert!(!gives_way(now), "that is its way now");
}

/// A second is long when the queue grows fast: one deeper than Wi-Fi's delays stops them at once.
#[test]
fn a_deep_queue_stops_cameras_without_waiting_a_second() {
    let t0 = Instant::now();
    let link = with_room(t0);
    link.saw_rtt(Duration::from_millis(145), t0 + Duration::from_millis(40));
    assert!(!link.cameras_yield(t0 + Duration::from_millis(40)));
    link.saw_rtt(Duration::from_millis(155), t0 + Duration::from_millis(80));
    assert!(link.cameras_yield(t0 + Duration::from_millis(80)));
}

/// In a call where nobody talks nothing measures the round trip while the cameras are refused:
/// each refused frame brings the old value again. That is no queue, or one hiccup would hold them
/// until the least round trip is forgotten. With a frame still on its way it is one.
#[test]
fn a_round_trip_nobody_measured_again_shows_no_queue() {
    let deep = Duration::from_millis(400);
    for on_its_way in [false, true] {
        let t0 = Instant::now();
        let link = with_room(t0);
        link.admitted(camera(0), 500, false, t0);
        link.delivered(camera(0), t0 + Duration::from_millis(20), true);
        if on_its_way {
            link.admitted(camera(1), 500, false, t0);
        }
        for frame in 0..=50 {
            link.saw_rtt(deep, t0 + Duration::from_millis(40) * frame);
        }
        assert_eq!(link.window(t0 + HELD_FOR).is_some(), on_its_way);
        // Its next measurement counts again
        link.saw_rtt(deep - Duration::from_millis(1), t0 + HELD_FOR);
        assert!(link.window(t0 + HELD_FOR).is_some());
    }
}

/// A queue that goes when the cameras stop was theirs: they wait their time.
#[test]
fn a_queue_that_drains_without_the_cameras_was_theirs() {
    let t0 = Instant::now();
    let link = with_room(t0);
    let now = cameras_come(
        &link,
        Duration::from_millis(120),
        Duration::from_millis(1_500),
        t0,
    );
    let now = cameras_come(&link, Duration::from_millis(50), secs(10), now);
    assert!(link.cameras_yield(now));
}

/// The voice that queued behind the cameras' last frame keeps the round trip up for seconds
/// after it was acked, on a link the voice fills to a good part: still their queue, and with
/// nobody talking it is not even measured again.
#[test]
fn what_the_cameras_queue_leaves_behind_is_still_their_queue() {
    let t0 = Instant::now();
    let link = with_room(t0);
    let step = Duration::from_millis(40);
    link.admitted(camera(1), 100_000, false, t0);
    let mut now = t0;
    for more in 0..100u32 {
        link.saw_rtt(Duration::from_millis(1_600 + u64::from(more)), now);
        now += step;
    }
    link.delivered(camera(1), now, true);
    // 150 kbit/s with somebody talking: 0.43 s less a second
    for tenth in 0..75u32 {
        link.saw_rtt(Duration::from_millis(1_600) - step * tenth * 43 / 100, now);
        assert!(link.cameras_yield(now), "{:?} in", now - t0);
        now += step;
    }
    for _ in 0..250 {
        link.saw_rtt(Duration::from_millis(400), now);
        assert!(link.cameras_yield(now), "{:?} in", now - t0);
        now += step;
    }
}

/// A share the viewer's link could not carry says nothing of its cameras: once it is gone, a
/// round trip raised for a moment stops none.
#[test]
fn a_shares_queue_does_not_make_the_path_too_small_for_cameras() {
    let t0 = Instant::now();
    let link = with_room(t0);
    let raised = Duration::from_millis(120);
    for tenth in 0..80 {
        let at = t0 + Duration::from_millis(100) * tenth;
        link.saw_share(at);
        link.saw_rtt(raised, at);
    }
    let gone = t0 + secs(8) + SHARE_LATELY;
    link.saw_rtt(Duration::from_millis(50), gone);
    link.saw_rtt(raised, gone + secs(1));
    assert!(!link.cameras_yield(gone + secs(1)));
}

/// A path whose queue lasted once is tried again after a while; one that is too small each time
/// is tried less and less, since each trial costs the viewer's voice a second in that queue.
#[test]
fn a_path_that_stays_too_small_for_cameras_is_tried_less_and_less() {
    let link = with_room(Instant::now());
    let mut now = Instant::now();
    // The queue shows for `QUEUE_LASTS`, then drains: until when cameras yield to it after that
    let mut yields_for = |after: Duration| {
        now += after;
        link.saw_rtt(Duration::from_millis(50), now);
        for wobble in 0..11 {
            link.saw_rtt(Duration::from_micros(120_000 + wobble), now);
            now += Duration::from_millis(100);
        }
        link.saw_rtt(Duration::from_millis(50), now);
        let from = now - Duration::from_millis(100);
        (0..600)
            .map(secs)
            .find(|&s| !link.cameras_yield(from + s))
            .unwrap()
    };
    assert_eq!(yields_for(secs(1)), SMALL_FIRST);
    assert_eq!(yields_for(secs(31)), 2 * SMALL_FIRST);
    assert_eq!(yields_for(secs(70)), 4 * SMALL_FIRST);
    assert_eq!(yields_for(secs(150)), SMALL_MOST);
    assert_eq!(yields_for(secs(260)), SMALL_MOST, "no longer than that");
    assert_eq!(
        yields_for(secs(600)),
        SMALL_FIRST,
        "a path that was fine since"
    );
}

/// With no share over the link lately a raised round trip holds no camera back, so a camera's
/// keyframe is asked for within the short gap; beside a share, within the long one.
#[test]
fn a_cameras_asks_keep_the_long_gap_only_beside_a_share() {
    let t0 = Instant::now();
    let link = with_room(t0);
    for s in [0, 2, 4] {
        link.saw_rtt(Duration::from_millis(120 + s), t0 + secs(s));
        assert!(
            link.ask_camera_keyframe(8, t0 + secs(s), || true),
            "alone, at {s} s"
        );
    }
    let t1 = t0 + secs(6);
    link.saw_share(t1);
    link.saw_rtt(Duration::from_millis(120), t1);
    assert!(!link.ask_camera_keyframe(8, t1, || unreachable!()));
    link.saw_rtt(Duration::from_millis(121), t0 + secs(8));
    assert!(link.ask_camera_keyframe(8, t0 + secs(8), || true));
}

/// 1.17: a camera's frames share the link's flight (they are on the path) but none of the
/// share's own: a camera's keyframe is no keyframe of the share's (it ends no drop hold), a
/// camera's frame of the same id is another frame, and its drops and keyframe asks are its
/// own, per camera, never in the share's link counts or gap.
#[test]
fn a_cameras_frames_share_the_flight_but_not_the_shares_drops_or_gap() {
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    let share = |id| FrameKey {
        stream: Stream::share(7),
        id,
    };
    link.admitted(share(1), 1000, false, t0);
    link.admitted(camera(1), 500, true, t0);
    assert_eq!(link.in_flight_bytes(), 1500);
    // The camera's frame 1 delivered: the share's frame 1 is still in flight
    link.delivered(camera(1), t0 + Duration::from_millis(10), true);
    assert_eq!(link.in_flight_bytes(), 1000);
    link.delivered(share(1), t0 + Duration::from_millis(20), true);
    assert_eq!(link.in_flight_bytes(), 0);

    // A camera's drop is that camera's, not the share's
    let t1 = t0 + Duration::from_millis(30);
    link.camera_dropped(8, t1);
    assert!(link.camera_dropped_lately(8, t1));
    assert!(!link.camera_dropped_lately(9, t1));
    assert!(!link.dropped_lately(t1));
    assert!(!link.camera_dropped_lately(8, t1 + DROPPED_LATELY));

    // Asks: each camera its own gap, apart from the share's
    let mut sent = 0;
    assert!(link.ask_camera_keyframe(8, t1, || {
        sent += 1;
        true
    }));
    assert!(
        !link.ask_camera_keyframe(8, t1, || unreachable!()),
        "within its gap"
    );
    assert!(link.ask_camera_keyframe(9, t1, || {
        sent += 1;
        true
    }));
    assert!(link.ask_keyframe(7, t1, || {
        sent += 1;
        true
    }));
    assert_eq!(sent, 3);
    // An ask its sender's budget refused costs the viewer no gap
    assert!(!link.ask_camera_keyframe(10, t1, || false));
    assert!(link.ask_camera_keyframe(10, t1, || true));
    assert_eq!(link.cameras_kept(), 3);
    link.forget_camera(8);
    assert_eq!(link.cameras_kept(), 2);
    assert!(
        link.ask_camera_keyframe(8, t1, || true),
        "forgotten: a fresh gap"
    );
}

/// 1.17: a camera's keyframe in flight is none of the share's: a drop's hold waits for the
/// share's keyframe, not a camera's.
#[test]
fn a_cameras_keyframe_ends_no_drop_hold_of_the_shares() {
    use crate::video_stream::{FrameKey, Stream};
    let link = ViewerLink::default();
    link.track_deliveries();
    let t0 = Instant::now();
    link.saw_rtt(Duration::from_millis(50), t0);
    // A rate, then a queue: the path is held, and a drop holds it
    link.admitted(FrameKey::from(100), 10_000, false, t0);
    link.delivered(FrameKey::from(100), t0 + Duration::from_millis(10), true);
    let t1 = t0 + Duration::from_millis(20);
    link.saw_rtt(Duration::from_millis(150), t1);
    link.dropped(t1);
    let camera_key = FrameKey {
        stream: Stream::camera(8),
        id: 1,
    };
    link.admitted(camera_key, 500, true, t1);
    link.delivered(camera_key, t1 + Duration::from_millis(5), true);
    // Long past the queue: still held, the share's keyframe has not come
    let later = t1 + HELD_FOR * 3;
    link.saw_share(later);
    assert!(
        link.window(later).is_some(),
        "a camera's keyframe ended the share's hold"
    );
    link.admitted(FrameKey::from(101), 1000, true, later);
    link.delivered(FrameKey::from(101), later + Duration::from_millis(5), true);
    assert!(
        link.window(later + Duration::from_millis(5) + HELD_FOR)
            .is_none(),
        "the share's keyframe ends it"
    );
}
