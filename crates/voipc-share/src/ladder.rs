//! The share's quality ladder: its levels, when it steps on the loss picture, the rate each level
//! runs at, and the clock loss signals are kept on.

#[cfg(test)]
mod tests;

/// Milliseconds since the Unix epoch — the clock shared by loss signals
/// (`ShareHandles::loss_ms` in the app) and the encoder's ladder.
pub fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// ── Congestion control ───────────────────────────────────────────────────
//
// Viewers report frame loss every 2 s (VideoLossReport, relayed by the
// server) and the sender's own video queue reports backpressure; both land
// in `loss_ms`. The encoder then steps down a ladder of (bitrate scale, fps
// divisor) instead of re-sending ever more keyframes into a link that is
// already too small, and climbs back once the loss stays away.

/// Bitrate scale and fps divisor per level; level 0 is the configured quality.
pub const LEVELS: [(f32, u32); 4] = [(1.0, 1), (0.6, 1), (0.4, 2), (0.25, 2)];
/// A loss signal younger than this counts as current.
const LOSS_RECENT_MS: u64 = 2_000;
/// Minimum time between two step-downs, so one burst of reports is one step.
const STEP_DOWN_HOLD_MS: u64 = 3_000;
/// Loss-free time (and time since the last change) before stepping back up.
const STEP_UP_AFTER_MS: u64 = 30_000;
/// Where a share's video starts: one level below its configured quality.
pub const START_LEVEL: u8 = 1;
/// Loss-free time from the start of a share's video before its first climb.
const FIRST_CLIMB_MS: u64 = 5_000;

/// The ladder's last change: the share's video starting, a climb, or a step down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Start,
    Up,
    Down,
}

/// Next ladder level given the age of the last loss signal, the time since the
/// last level change (both in ms) and what that change was (share-rules.ts
/// nextLevel, verbatim). A share's video starts at [`START_LEVEL`]: started at
/// full quality, it overloaded a small uplink for the seconds before the first
/// loss report came back, and voice lost frames meanwhile (capped-link lane,
/// 2026-11-23). The first climb comes once the link has carried the start
/// [`FIRST_CLIMB_MS`] with no loss at all (counted from the first frame out).
/// Once a loss came after the start, climbs wait [`STEP_UP_AFTER_MS`] of quiet,
/// as every later climb does. A climb that meets loss goes back at once,
/// without the hold, so a link too small for the level above pays one loss
/// report for trying it.
pub fn next_level(level: u8, loss_age_ms: u64, since_change_ms: u64, last: Change) -> u8 {
    let max = (LEVELS.len() - 1) as u8;
    if loss_age_ms < LOSS_RECENT_MS {
        if level < max && (last == Change::Up || since_change_ms >= STEP_DOWN_HOLD_MS) {
            level + 1
        } else {
            level
        }
    } else if level == 0 {
        level
    } else if last == Change::Start && loss_age_ms >= since_change_ms {
        // No loss since the video started (any loss is older than the start)
        if since_change_ms >= FIRST_CLIMB_MS {
            level - 1
        } else {
            level
        }
    } else if loss_age_ms >= STEP_UP_AFTER_MS && since_change_ms >= STEP_UP_AFTER_MS {
        level - 1
    } else {
        level
    }
}

/// Bitrate (kbps) and frame rate of `level` for a share configured at `kbps` and `fps`.
pub fn level_rate(kbps: u32, fps: u32, level: u8) -> (u32, u32) {
    let (scale, divisor) = LEVELS[level as usize];
    (((kbps as f32) * scale) as u32, (fps / divisor).max(1))
}
