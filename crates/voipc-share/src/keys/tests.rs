use super::*;

const MS: Duration = Duration::from_millis(1);

#[test]
fn periodic_idr_is_timed() {
    assert!(idr_due(None));
    assert!(!idr_due(Some(Instant::now())));
}

/// 2.3: the periodic key is a 30 s safety net (it was every 4 s), and only a fresh frame takes
/// it: a still screen's frame encoded again never does.
#[test]
fn the_periodic_key_is_a_30_s_net_on_fresh_frames_only() {
    let t0 = Instant::now();
    let mut keys = Keys::default();
    let asked = AtomicU32::new(0);
    keys.sent(t0);
    assert!(!keys.force(&asked, t0 + 4000 * MS, true), "no key at 4 s");
    assert!(!keys.force(&asked, t0 + 29_999 * MS, true));
    assert!(
        !keys.force(&asked, t0 + 31_000 * MS, false),
        "encoded again: never the periodic key"
    );
    assert!(keys.force(&asked, t0 + 30_000 * MS, true));
}

/// A request from outside: one more on the connection's count.
fn ask(requests: &AtomicU32) {
    requests.fetch_add(1, Ordering::Relaxed);
}

/// 2.3: one key at a watch's start. The start causes one request of its own, the viewer's,
/// which comes a round trip later: after the key went out when the viewer is further from the
/// relay than the encoder takes to start. The key answers it; a key the sender owes itself is
/// never answered away, and past the grace a request is a real one.
#[test]
fn the_start_key_answers_the_request_its_start_causes() {
    let t0 = Instant::now();
    let mut keys = Keys::default();
    let requests = AtomicU32::new(0);
    keys.watch_started();
    assert!(keys.force(&requests, t0, true), "the start's key");
    keys.sent(t0); // encoded and sent in one call (`FrameProcessor::process`)
    ask(&requests); // the viewer's, a round trip later
    assert!(!keys.wanted(&requests, t0 + 300 * MS));
    assert!(
        !keys.force(&requests, t0 + 330 * MS, true),
        "taken: a fresh frame, a delta"
    );
    keys.owe(); // a delta that did not go out
    assert!(
        keys.force(&requests, t0 + 500 * MS, true),
        "owed by the sender"
    );

    let mut keys = Keys::default();
    keys.watch_started();
    assert!(keys.force(&requests, t0, true));
    keys.sent(t0);
    ask(&requests);
    assert!(
        keys.force(&requests, t0 + 1000 * MS, true),
        "past the grace: a real request"
    );
}

/// R2: only the start's own request is answered by its key. Someone who starts watching after
/// that key went out (the relay asks for them, and they ask themselves), or a viewer that lost
/// a frame after it, gets a key at once, not a second later at its next ask.
#[test]
fn a_later_viewers_request_after_the_start_key_gets_its_key() {
    let t0 = Instant::now();
    let requests = AtomicU32::new(0);

    // The first viewer is near: its own request came while the start's key was still owed
    let mut keys = Keys::default();
    keys.watch_started();
    ask(&requests);
    assert!(keys.wanted(&requests, t0), "the start's key is owed");
    assert!(keys.force(&requests, t0, true), "the start's key");
    keys.sent(t0);
    ask(&requests); // a second viewer's, 200 ms after the key went out
    assert!(
        keys.force(&requests, t0 + 200 * MS, true),
        "the start's own came already: this one is a later viewer's"
    );

    // The first viewer is far: its own request comes after the key, then a later viewer's
    let mut keys = Keys::default();
    keys.watch_started();
    assert!(keys.force(&requests, t0, true));
    keys.sent(t0);
    ask(&requests);
    assert!(
        !keys.force(&requests, t0 + 250 * MS, true),
        "the start's own"
    );
    ask(&requests);
    assert!(
        keys.force(&requests, t0 + 400 * MS, true),
        "a later viewer's, inside the grace"
    );

    // Both between two frames: one is the start's own, the other gets its key
    let mut keys = Keys::default();
    keys.watch_started();
    assert!(keys.force(&requests, t0, true));
    keys.sent(t0);
    ask(&requests);
    ask(&requests);
    assert!(keys.force(&requests, t0 + 300 * MS, true));
    assert!(
        !keys.force(&requests, t0 + 333 * MS, true),
        "and the count is taken"
    );
}

/// 2.3: a still screen's idle ticks (200 ms apart) send the frame again as a delta ten times,
/// then once a second; a key only when one is owed or asked for.
#[test]
fn a_still_screen_gets_top_ups_then_a_heartbeat_and_a_key_only_when_wanted() {
    let t0 = Instant::now();
    let mut keys = Keys::default();
    let asked = AtomicU32::new(0);
    keys.encoded(t0, true, true);
    keys.sent(t0);
    let mut out = Vec::new();
    for tick in 1..=60u32 {
        let now = t0 + 200 * tick * MS;
        if let Some(what) = keys.idle(&asked, now) {
            let key = keys.force(&asked, now, false);
            assert_eq!(key, what == Idle::Key);
            keys.encoded(now, false, key);
            out.push(tick * 200);
        }
    }
    assert_eq!(
        &out[..TOP_UPS as usize],
        &[200, 400, 600, 800, 1000, 1200, 1400, 1600, 1800, 2000]
    );
    assert_eq!(
        &out[TOP_UPS as usize..],
        &(3..=12).map(|s| s * 1000).collect::<Vec<_>>()[..]
    );

    ask(&asked);
    let now = t0 + 12_200 * MS;
    assert_eq!(keys.idle(&asked, now), Some(Idle::Key), "asked: at once");
    assert!(keys.force(&asked, now, false));
    keys.encoded(now, false, true);
    assert_eq!(
        keys.idle(&asked, now + 200 * MS),
        Some(Idle::Refine),
        "top-ups again after a key"
    );
}
