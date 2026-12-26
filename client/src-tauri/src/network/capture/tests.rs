use super::*;
use std::time::{Duration, Instant};

/// NAT-7 (rc.8): a microphone that went away without an error left the meter at its last value,
/// and our own speaking light on while nobody could hear us.
#[test]
fn a_microphone_that_brings_nothing_reads_as_silence() {
    let level = AtomicI32::new(-1200);
    let last_frame = Instant::now();
    // Between two frames, and over a device's own hiccup, the last value stands
    quiet_when_starved(&level, last_frame, last_frame + Duration::from_millis(400));
    assert_eq!(level.load(Ordering::Relaxed), -1200);
    quiet_when_starved(&level, last_frame, last_frame + STARVED);
    assert_eq!(level.load(Ordering::Relaxed), SILENCE);
}
