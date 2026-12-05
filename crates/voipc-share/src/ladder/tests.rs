use super::*;

#[test]
fn steps_down_on_recent_loss_with_hold_and_up_after_quiet() {
    use Change::*;
    // Fresh loss, long since the last change: one step down
    assert_eq!(next_level(0, 100, 10_000, Down), 1);
    // A burst of reports within the hold time is one step, not many
    assert_eq!(next_level(1, 100, 500, Down), 1);
    // Never past the last rung
    assert_eq!(next_level(3, 100, 10_000, Down), 3);
    // Loss just stopped: hold the level
    assert_eq!(next_level(2, 5_000, 5_000, Down), 2);
    // Quiet long enough (and not right after a change): climb one rung
    assert_eq!(next_level(2, 31_000, 31_000, Down), 1);
    assert_eq!(next_level(2, 31_000, 1_000, Down), 2);
    // Level 0 with no loss ever (loss_ms = 0 → huge age) stays put
    assert_eq!(next_level(0, u64::MAX, 60_000, Up), 0);
    // Every rung keeps at least 1 fps and a positive bitrate
    for (scale, divisor) in LEVELS {
        assert!(scale > 0.0 && divisor >= 1);
    }
}

/// share-rules.test.ts "a share starts one level low...", the same cases.
#[test]
fn a_share_starts_one_level_low_climbs_after_quiet_and_a_climb_meeting_loss_goes_back() {
    use Change::*;
    assert_eq!(START_LEVEL, 1);
    assert_eq!(level_rate(3000, 30, START_LEVEL), (1800, 30));
    let never = u64::MAX;
    assert_eq!(
        next_level(START_LEVEL, never, 4_999, Start),
        1,
        "not before 5 s"
    );
    assert_eq!(
        next_level(START_LEVEL, never, 5_000, Start),
        0,
        "5 s without loss"
    );
    // A loss after the start, 3 s ago and over now: no quick climb on that link
    assert_eq!(next_level(START_LEVEL, 3_000, 6_000, Start), 1);
    // A loss from before this video started does not count
    assert_eq!(next_level(START_LEVEL, 9_000, 6_000, Start), 0);
    // Loss at the start level steps down with the hold, as any loss does
    assert_eq!(next_level(START_LEVEL, 100, 1_000, Start), 1);
    assert_eq!(next_level(START_LEVEL, 100, 3_000, Start), 2);
    // The climb met loss: back at once, without the hold
    assert_eq!(next_level(0, 100, 200, Up), 1);
    assert_eq!(
        next_level(1, 100, 200, Down),
        1,
        "the next step down holds again"
    );
    // After a climb back from loss, the next climb waits the long quiet
    assert_eq!(next_level(1, 10_000, 10_000, Down), 1);
    assert_eq!(next_level(1, 30_000, 30_000, Down), 0);
    // A loss in the start's first second, none since: the long quiet, never stuck at 60 %
    assert_eq!(next_level(START_LEVEL, 40_000, 41_000, Start), 0);
    assert_eq!(next_level(START_LEVEL, 599_500, 600_000, Start), 0);
    assert_eq!(next_level(START_LEVEL, 29_999, 30_500, Start), 1);
    // A loss at the very moment the video started counts as before it
    assert_eq!(next_level(START_LEVEL, 5_000, 5_000, Start), 0);
    // Start at level 0 (a rebuild at the video's start failed): nothing to climb
    assert_eq!(next_level(0, never, 60_000, Start), 0);
    assert_eq!(next_level(0, 100, 3_000, Start), 1);
    // After a successful climb above level 0, the next one waits the long quiet
    assert_eq!(next_level(2, 10_000, 10_000, Up), 2);
    assert_eq!(next_level(2, 30_000, 30_000, Up), 1);
}

/// The browser sharer's rule gives the same table (share-rules.test.ts, same grid and
/// order): a change to one sharer's rule alone fails here or there.
#[test]
fn next_level_gives_the_table_the_browser_sharer_is_held_to() {
    const AGES: [u64; 9] = [
        100,
        1_999,
        2_000,
        3_000,
        4_999,
        5_000,
        6_000,
        30_000,
        1_000_000_000_000,
    ];
    let mut got = String::new();
    for level in 0..LEVELS.len() as u8 {
        for age in AGES {
            for since in AGES {
                for change in [Change::Start, Change::Up, Change::Down] {
                    got.push(char::from(b'0' + next_level(level, age, since, change)));
                }
            }
        }
    }
    let want = include_str!("../../../../client/src/lib/share-ladder-grid.txt").trim();
    assert_eq!(got, want);
}
