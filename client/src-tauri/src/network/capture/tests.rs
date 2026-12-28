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

#[test]
fn a_players_move_ends_the_games_hold_and_not_their_own_key() {
    let state = AppState::new();
    assert!(!take_sdk_hold(&state), "no game holds it");
    state.ptt_sdk.store(true, Ordering::Relaxed);
    state.ptt_user.store(true, Ordering::Relaxed);
    assert!(take_sdk_hold(&state));
    assert!(!state.ptt_sdk.load(Ordering::Relaxed));
    assert!(
        state.ptt_user.load(Ordering::Relaxed),
        "their own key stays"
    );
    // Ended once, on the move itself (`on_channel_changed`)
    assert!(!take_sdk_hold(&state));
    let seat = include_str!("../seat.rs");
    let moved = seat.split("fn on_channel_changed").nth(1).unwrap();
    assert!(moved.contains("end_sdk_hold(app_handle)"));
}
