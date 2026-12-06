use super::*;

#[test]
fn steps_down_on_recent_loss_with_hold_and_up_after_quiet() {
    use Change::*;
    // Fresh loss, long since the last change: one step down
    assert_eq!(next_level(0, 100, 10_000, Down, 30_000), 1);
    // A burst of reports within the hold time is one step, not many
    assert_eq!(next_level(1, 100, 500, Down, 30_000), 1);
    // Never past the last rung (row 4.3: two more under the old four)
    assert_eq!(next_level(3, 100, 10_000, Down, 30_000), 4);
    assert_eq!(next_level(BOTTOM, 100, 10_000, Down, 30_000), BOTTOM);
    // Loss just stopped: hold the level
    assert_eq!(next_level(2, 5_000, 5_000, Down, 30_000), 2);
    // Quiet long enough (and not right after a change): climb one rung
    assert_eq!(next_level(2, 31_000, 31_000, Down, 30_000), 1);
    assert_eq!(next_level(2, 31_000, 1_000, Down, 30_000), 2);
    // Level 0 with no loss ever (loss_ms = 0 → huge age) stays put
    assert_eq!(next_level(0, u64::MAX, 60_000, Up, 30_000), 0);
    // Every rung keeps at least 1 fps and a positive bitrate
    for (scale, divisor, size) in LEVELS.into_iter().chain(VIDEO_LEVELS) {
        assert!(scale > 0.0 && divisor >= 1 && size > 0.0 && size <= 1.0);
    }
}

/// share-rules.test.ts "a share starts one level low...", the same cases.
#[test]
fn a_share_starts_one_level_low_climbs_after_quiet_and_a_climb_meeting_loss_goes_back() {
    use Change::*;
    assert_eq!(START_LEVEL, 1);
    assert_eq!(level_rate(3000, 30, START_LEVEL, Content::Text), (1800, 30));
    let never = u64::MAX;
    assert_eq!(
        next_level(START_LEVEL, never, 4_999, Start, 30_000),
        1,
        "not before 5 s"
    );
    assert_eq!(
        next_level(START_LEVEL, never, 5_000, Start, 30_000),
        0,
        "5 s without loss"
    );
    // A loss after the start, 3 s ago and over now: no quick climb on that link
    assert_eq!(next_level(START_LEVEL, 3_000, 6_000, Start, 30_000), 1);
    // A loss from before this video started does not count
    assert_eq!(next_level(START_LEVEL, 9_000, 6_000, Start, 30_000), 0);
    // Loss at the start level steps down with the hold, as any loss does
    assert_eq!(next_level(START_LEVEL, 100, 1_000, Start, 30_000), 1);
    assert_eq!(next_level(START_LEVEL, 100, 3_000, Start, 30_000), 2);
    // The climb met loss: back at once, without the hold
    assert_eq!(next_level(0, 100, 200, Up, 30_000), 1);
    assert_eq!(
        next_level(1, 100, 200, Down, 30_000),
        1,
        "the next step down holds again"
    );
    // After a climb back from loss, the next climb waits the long quiet
    assert_eq!(next_level(1, 10_000, 10_000, Down, 30_000), 1);
    assert_eq!(next_level(1, 30_000, 30_000, Down, 30_000), 0);
    // A loss in the start's first second, none since: the long quiet, never stuck at 60 %
    assert_eq!(next_level(START_LEVEL, 40_000, 41_000, Start, 30_000), 0);
    assert_eq!(next_level(START_LEVEL, 599_500, 600_000, Start, 30_000), 0);
    assert_eq!(next_level(START_LEVEL, 29_999, 30_500, Start, 30_000), 1);
    // A loss at the very moment the video started counts as before it
    assert_eq!(next_level(START_LEVEL, 5_000, 5_000, Start, 30_000), 0);
    // Start at level 0 (a rebuild at the video's start failed): nothing to climb
    assert_eq!(next_level(0, never, 60_000, Start, 30_000), 0);
    assert_eq!(next_level(0, 100, 3_000, Start, 30_000), 1);
    // After a successful climb above level 0, the next one waits the long quiet
    assert_eq!(next_level(2, 10_000, 10_000, Up, 30_000), 2);
    assert_eq!(next_level(2, 30_000, 30_000, Up, 30_000), 1);
}

/// The browser sharer's rule gives the same table (share-rules.test.ts, same grid and
/// order): a change to one sharer's rule alone fails here or there.
#[test]
fn next_level_gives_the_table_the_browser_sharer_is_held_to() {
    const AGES: [u64; 11] = [
        100,
        1_999,
        2_000,
        3_000,
        4_999,
        5_000,
        6_000,
        14_999,
        15_000,
        30_000,
        1_000_000_000_000,
    ];
    let mut got = String::new();
    for level in 0..LEVELS.len() as u8 {
        for age in AGES {
            for since in AGES {
                for change in [Change::Start, Change::Up, Change::Down] {
                    got.push(char::from(
                        b'0' + next_level(level, age, since, change, CLIMB_AFTER_MS),
                    ));
                }
            }
        }
    }
    let want = include_str!("../../../../client/src/lib/share-ladder-grid.txt").trim();
    assert_eq!(got, want);
}

/// Row 4.1: climbs probe. After a step down the first climb waits 15 s of quiet; a climb that
/// meets congestion within its wait doubles the next wait (30, 60 s, no more); one that held
/// starts it over; the share's start, and everything not after a climb, keeps it.
#[test]
fn climbs_probe_doubling_on_a_failed_climb_and_reset_by_one_that_held() {
    use Change::*;
    let w0 = CLIMB_AFTER_MS;
    assert!(w0 < 30_000, "faster than the old fixed 30 s");
    // Quiet for the wait: one rung up; not before
    assert_eq!(next_level(2, w0, w0, Down, w0), 1);
    assert_eq!(next_level(2, w0 - 1, w0, Down, w0), 2);
    assert_eq!(next_level(2, w0, w0 - 1, Down, w0), 2);
    // A climb that met congestion 2 s later: back at once, and the next waits twice as long
    assert_eq!(next_level(1, 100, 2_000, Up, w0), 2);
    let w = climb_wait_after(w0, 1, Up, Down, 2_000);
    assert_eq!(w, 2 * w0);
    assert_eq!(next_level(2, w - 1, w - 1, Down, w), 2);
    assert_eq!(next_level(2, w, w, Down, w), 1);
    // ...and again, to CLIMB_MAX_MS and never more
    let w = climb_wait_after(w, 1, Up, Down, 5_000);
    assert_eq!(w, CLIMB_MAX_MS);
    assert_eq!(climb_wait_after(w, 1, Up, Down, 5_000), CLIMB_MAX_MS);
    // A climb that held its wait starts it over, whatever came next
    assert_eq!(
        climb_wait_after(CLIMB_MAX_MS, 0, Up, Down, CLIMB_MAX_MS),
        w0
    );
    assert_eq!(climb_wait_after(2 * w0, 1, Up, Up, 2 * w0), w0);
    // A step down after a step down, or after the start, keeps it; so does the plain start's climb
    assert_eq!(climb_wait_after(2 * w0, 2, Down, Down, 3_000), 2 * w0);
    assert_eq!(climb_wait_after(2 * w0, 1, Start, Down, 1_000), 2 * w0);
    assert_eq!(climb_wait_after(w0, START_LEVEL, Start, Up, 5_000), w0);
}

/// Row 4.3: two rungs under 25 %. Text & slides keeps its size and drops frames (10 and 5 fps at
/// 30); Video & games keeps its frames to 25 % while the picture shrinks (720p, 540p), then
/// halves them at 540p and 360p. The ladder reaches the bottom rung and no further.
#[test]
fn rungs_below_a_quarter_text_keeps_its_size_and_video_its_frames() {
    assert_eq!((LEVELS.len(), VIDEO_LEVELS.len(), BOTTOM), (6, 6, 5));
    assert_eq!(level_rate(5000, 30, 4, Content::Text), (750, 10));
    assert_eq!(level_rate(5000, 30, 5, Content::Text), (400, 5));
    assert_eq!(level_tier((1920, 1080), 5, Content::Text), (1920, 1080));
    assert_eq!(level_rate(5000, 30, 3, Content::Video), (1250, 30));
    assert_eq!(level_tier((1920, 1080), 1, Content::Video), (1920, 1080));
    assert_eq!(level_tier((1920, 1080), 2, Content::Video), (1280, 720));
    assert_eq!(level_tier((1920, 1080), 3, Content::Video), (960, 540));
    assert_eq!(level_rate(5000, 30, 5, Content::Video), (400, 15));
    assert_eq!(level_tier((1920, 1080), 5, Content::Video), (640, 360));
    // The top two rungs are the same for both (a share starts on rung 1)
    for level in 0..=START_LEVEL {
        assert_eq!(rung(Content::Text, level), rung(Content::Video, level));
    }
    assert_eq!(next_level(4, 100, 10_000, Change::Down, CLIMB_AFTER_MS), 5);
    assert_eq!(next_level(5, 100, 10_000, Change::Down, CLIMB_AFTER_MS), 5);
    assert_eq!(Content::from_name("video"), Content::Video);
    assert_eq!(Content::from_name("text"), Content::Text);
    assert_eq!(Content::from_name("anything"), Content::Text);
}

/// P4b item 1 (share-rules.test.ts the same cases): the TCP fallback's start ([`start_level`])
/// climbs to the plain start once the path showed room ([`ROOM_SHOWN_MS`] without loss, a held
/// frame being loss), and the climb after it waits the plain start's [`FIRST_CLIMB_MS`], not
/// [`CLIMB_AFTER_MS`] (full quality at 20 s on the share bench). That climb is a climb: a loss
/// right after it steps back at once, and a climb that failed so doubles the wait (review R2).
#[test]
fn the_tunnels_start_climbs_once_the_path_showed_room_and_then_as_the_plain_start() {
    use Change::*;
    let tunnel = start_level(true);
    let never = u64::MAX;
    assert_eq!(
        next_level(tunnel, never, ROOM_SHOWN_MS - 1, Start, CLIMB_AFTER_MS),
        tunnel,
        "not before the path showed room"
    );
    assert_eq!(
        next_level(tunnel, never, ROOM_SHOWN_MS, Start, CLIMB_AFTER_MS),
        START_LEVEL
    );
    // A frame refused right after the start key is no reason to wait the 15 s quiet
    assert_eq!(
        next_level(
            tunnel,
            ROOM_SHOWN_MS - 4,
            ROOM_SHOWN_MS - 4,
            Start,
            CLIMB_AFTER_MS
        ),
        tunnel
    );
    assert_eq!(
        next_level(
            tunnel,
            ROOM_SHOWN_MS,
            ROOM_SHOWN_MS + 4,
            Start,
            CLIMB_AFTER_MS
        ),
        START_LEVEL
    );
    // Loss at the tunnel's start steps it down with the hold, as at any start
    assert_eq!(
        next_level(tunnel, 100, 1_000, Start, CLIMB_AFTER_MS),
        tunnel
    );
    assert_eq!(
        next_level(tunnel, 100, 3_000, Start, CLIMB_AFTER_MS),
        tunnel + 1
    );
    // After that climb the next one comes as the plain start's first: 5 s later
    let wait = climb_wait_after(CLIMB_AFTER_MS, tunnel, Start, Up, ROOM_SHOWN_MS);
    assert_eq!(wait, FIRST_CLIMB_MS);
    assert_eq!(next_level(START_LEVEL, never, 4_999, Up, wait), START_LEVEL);
    assert_eq!(next_level(START_LEVEL, never, 5_000, Up, wait), 0);
    // ...which held, so the wait starts over at CLIMB_AFTER_MS, as after the plain start's
    assert_eq!(
        climb_wait_after(wait, START_LEVEL, Up, Up, 5_000),
        CLIMB_AFTER_MS
    );
    // A loss 100 ms after that climb: back at once, not 3 s later (review R2) ...
    assert_eq!(next_level(START_LEVEL, 100, 100, Up, wait), tunnel);
    // ... and the next try waits twice the wait after a step down, as before P4b
    assert_eq!(
        climb_wait_after(wait, START_LEVEL, Up, Down, 100),
        2 * CLIMB_AFTER_MS
    );
    // The climb after a step down still waits CLIMB_AFTER_MS
    assert_eq!(
        next_level(tunnel, never, 5_000, Down, CLIMB_AFTER_MS),
        tunnel
    );
}
