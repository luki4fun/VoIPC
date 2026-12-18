use super::*;

const MS: Duration = Duration::from_millis(1);

#[test]
fn the_oldest_probe_out_past_the_least_round_trip_is_the_sockets_queue() {
    let p = TunnelProbes::default();
    let t0 = Instant::now();
    assert_eq!(p.wait(t0), Duration::ZERO, "none out: no queue known");
    assert!(p.due(t0));
    p.sent(1, t0);
    assert!(!p.due(t0 + 100 * MS));
    assert!(p.due(t0 + 333 * MS));
    // Answered after 40 ms: the link's least
    assert!(p.answered(1, t0 + 40 * MS));
    assert!(!p.answered(1, t0 + 41 * MS), "once");
    assert!(
        !p.answered(99, t0 + 41 * MS),
        "a keepalive's pong is not ours"
    );
    // The next one waits 200 ms: 160 ms of our video ahead of it in the socket
    p.sent(2, t0 + 400 * MS);
    assert_eq!(p.wait(t0 + 440 * MS), Duration::ZERO);
    assert_eq!(p.wait(t0 + 600 * MS), 160 * MS);
    // Answered: nothing out, no wait
    assert!(p.answered(2, t0 + 600 * MS));
    assert_eq!(p.wait(t0 + 600 * MS), Duration::ZERO);
}

#[test]
fn a_probe_answered_takes_the_older_ones_with_it_and_a_lost_one_times_nothing() {
    let p = TunnelProbes::default();
    let t0 = Instant::now();
    p.sent(1, t0);
    p.sent(2, t0 + 333 * MS);
    assert!(p.answered(2, t0 + 400 * MS));
    assert!(!p.answered(1, t0 + 401 * MS), "an older one is not coming");
    // One the relay dropped: past PROBE_LOST it no longer holds the camera
    p.sent(3, t0 + 1000 * MS);
    assert!(p.wait(t0 + 2900 * MS) > Duration::ZERO);
    assert_eq!(p.wait(t0 + 3001 * MS), Duration::ZERO);
}
