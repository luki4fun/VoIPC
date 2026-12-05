use super::*;
use std::time::{Duration, Instant};

/// Indices of the arrivals `run_encode_loop` encodes, on a fake clock
/// (the loop's pacing with the sleeps taken out).
fn encoded(arrivals_us: &[u64], fps: u32) -> Vec<usize> {
    let t0 = Instant::now();
    let t = |us: u64| t0 + Duration::from_micros(us);
    let interval = Duration::from_secs(1) / fps;
    let (mut due, mut out, mut i) = (t0, Vec::new(), 0);
    while i < arrivals_us.len() {
        let at = encode_at(due, t(arrivals_us[i]), interval);
        while i + 1 < arrivals_us.len() && t(arrivals_us[i + 1]) <= at {
            i += 1;
        }
        out.push(i);
        due = (due + interval).max(at);
        i += 1;
    }
    out
}

#[test]
fn pacing_holds_the_rate_without_dropping_the_last_frame() {
    // Paired buffers (two process callbacks in one loop pass) at 60 fps
    let paired: Vec<u64> = (0..60)
        .map(|k| (k / 2) * 33_333 + (k % 2) * 1_000)
        .collect();
    assert_eq!(encoded(&paired, 60).len(), 60);
    // A 144 Hz compositor paced to 60 fps, ending on its last frame
    let fast: Vec<u64> = (0..144).map(|k| k * 6_944).collect();
    let out = encoded(&fast, 60);
    assert!((59..=61).contains(&out.len()), "{} encoded", out.len());
    assert_eq!(out.last(), Some(&143));
}

#[test]
fn periodic_idr_is_timed() {
    assert!(idr_due(None));
    assert!(!idr_due(Some(Instant::now())));
}
