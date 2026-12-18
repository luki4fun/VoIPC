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
// Congestion lands in `loss_ms`: the sender's own uplink (its path's round trip, its video
// queue's backpressure), and its viewers' downlinks: a strict majority of them reporting
// frame loss (VideoLossReport, every 2 s), or the relay counting them dropped for or behind
// (ShareLinkSummary, protocol 28), which alone tells one viewer's lossy link from a downlink
// the share overloads (the app's network/send.rs). The encoder then steps down a ladder of
// (bitrate scale, fps divisor) instead of re-sending ever more keyframes into a link that is
// already too small, and climbs back by probing once the congestion stays away.

/// What the share shows, as its sharer chose in the share dialog (row 4.3, owner 2026-12-05): it
/// decides what the ladder gives up under 60 %. Decided on the sharer's device only, never on the
/// wire (invariant 2: nothing derived from the picture).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Content {
    /// "Text & slides" (the default): the picture keeps its size and drops frames.
    #[default]
    Text,
    /// "Video & games": the picture keeps its frames and shrinks.
    Video,
}

impl Content {
    /// The dialog's name for it ("text", "video"); anything else is text.
    pub fn from_name(name: &str) -> Self {
        if name == "video" {
            Content::Video
        } else {
            Content::Text
        }
    }
}

/// Bitrate scale, fps divisor and the share of the size tier's sides per level; level 0 is the
/// configured quality. Text & slides: today's four, then 10 and 5 fps at 30 (FA-3 F10: under
/// 25 % the share turned into keyframes only), the size kept.
pub const LEVELS: [(f32, u32, f32); 6] = [
    (1.0, 1, 1.0),
    (0.6, 1, 1.0),
    (0.4, 2, 1.0),
    (0.25, 2, 1.0),
    (0.15, 3, 1.0),
    (0.08, 6, 1.0),
];
/// Video & games: the frames kept while the picture shrinks (1080p to 720p, 540p), then half the
/// frames at 540p and 360p.
pub const VIDEO_LEVELS: [(f32, u32, f32); 6] = [
    (1.0, 1, 1.0),
    (0.6, 1, 1.0),
    (0.4, 1, 2.0 / 3.0),
    (0.25, 1, 0.5),
    (0.15, 2, 0.5),
    (0.08, 2, 1.0 / 3.0),
];
/// The bottom rung, the same for both.
pub const BOTTOM: u8 = (LEVELS.len() - 1) as u8;

/// Whether a frame waits instead of being encoded (row 4.3): on the bottom rung video yields
/// to voice, so a frame goes only once nothing of ours waits to go out (`waiting`: the video
/// sink still holds fragments its connection has not sent on). Above it the share's own pacing
/// and the sink's room decide, as before. The browser sharer's gate is the same rule (share.ts:
/// the pacer's queue must be empty on `BOTTOM_LEVEL`).
pub fn yields_to_voice(level: u8, waiting: bool) -> bool {
    level >= BOTTOM && waiting
}

/// `level`'s rung for `content`: (bitrate scale, fps divisor, share of the tier's sides).
pub fn rung(content: Content, level: u8) -> (f32, u32, f32) {
    let table = match content {
        Content::Text => &LEVELS,
        Content::Video => &VIDEO_LEVELS,
    };
    table[(level as usize).min(table.len() - 1)]
}
/// A loss signal younger than this counts as current.
const LOSS_RECENT_MS: u64 = 2_000;
/// Minimum time between two step-downs, so one burst of reports is one step.
const STEP_DOWN_HOLD_MS: u64 = 3_000;
/// Climbs probe (row 4.1, FA-3 P3c): after a step down, the first climb is tried after this
/// much quiet (and time since the change). A climb that meets congestion before its own wait
/// is over doubles the wait for the next, up to [`CLIMB_MAX_MS`]; one that held that long
/// starts it over. Until 1.16 every climb waited 30 s, one rung at a time, so one report cost
/// a minute below the share's quality (FA-3 F4). Not 10 s: a share 1 % over a 150 ms uplink is
/// found 15 s after a climb, and probing it every 10 s kept voice late (share-rules.ts).
pub const CLIMB_AFTER_MS: u64 = 15_000;
pub const CLIMB_MAX_MS: u64 = 60_000;
/// Where a share's video starts: one level below its configured quality.
pub const START_LEVEL: u8 = 1;

/// Where a share's video starts on its carrier: one level lower over the TCP fallback (row 4.4,
/// FA-3 P8c), where its uplink's queue shows late (one TCP queue for voice and video, found from
/// pings over seconds) and the start's frames meanwhile hold voice back.
pub fn start_level(tunnel: bool) -> u8 {
    if tunnel {
        START_LEVEL + 1
    } else {
        START_LEVEL
    }
}

/// How a share's ladder runs: what it gives up ([`Content`]) and where it starts ([`start_level`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub content: Content,
    pub start: u8,
}
/// Loss-free time from the start of a share's video before its first climb.
pub const FIRST_CLIMB_MS: u64 = 5_000;
/// How long a start above [`START_LEVEL`] (the TCP fallback's, [`start_level`]) carries its
/// frames with no loss before it climbs to [`START_LEVEL`]: the path showed room. A frame held
/// back for want of room is loss here (sender.rs), and the browser sharer's own wait after one
/// is as long (share-rules.ts ROOM_SHOWN_MS = HELD_BLOCKS_CLIMB_MS).
pub const ROOM_SHOWN_MS: u64 = 2_000;

/// The ladder's last change: the share's video starting, a climb, or a step down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Start,
    Up,
    Down,
}

/// Next ladder level given the age of the last loss signal, the time since the
/// last level change (both in ms), what that change was and how long climbs wait now
/// (`climb_wait_ms`, [`climb_wait_after`]) (share-rules.ts nextLevel, verbatim). A share's
/// video starts at [`START_LEVEL`]: started at full quality, it overloaded a small uplink for
/// the seconds before the first loss report came back, and voice lost frames meanwhile
/// (capped-link lane, 2026-11-23). The first climb comes once the link has carried the start
/// [`FIRST_CLIMB_MS`] with no loss at all (counted from the first frame out). A start above
/// it (the TCP fallback's extra level, [`start_level`]) is no step down: it climbs to
/// [`START_LEVEL`] as soon as the path shows room, [`ROOM_SHOWN_MS`] without loss, and the
/// climb after that one waits [`FIRST_CLIMB_MS`], as the plain start's first does
/// ([`climb_wait_after`]). Once a loss came after the start, climbs wait `climb_wait_ms` of
/// quiet, as every later climb does. A climb that meets loss goes back at once, without the
/// hold, so a link too small for the level above pays one loss report for trying it.
pub fn next_level(
    level: u8,
    loss_age_ms: u64,
    since_change_ms: u64,
    last: Change,
    climb_wait_ms: u64,
) -> u8 {
    let max = BOTTOM;
    if loss_age_ms < LOSS_RECENT_MS {
        if level < max && (last == Change::Up || since_change_ms >= STEP_DOWN_HOLD_MS) {
            level + 1
        } else {
            level
        }
    } else if level == 0 {
        level
    } else if last == Change::Start && level > START_LEVEL {
        // The carrier's extra start level: down to the plain start once the path showed room
        if loss_age_ms >= ROOM_SHOWN_MS && since_change_ms >= ROOM_SHOWN_MS {
            level - 1
        } else {
            level
        }
    } else if last == Change::Start && loss_age_ms >= since_change_ms {
        // No loss since the video started (any loss is older than the start)
        if since_change_ms >= FIRST_CLIMB_MS {
            level - 1
        } else {
            level
        }
    } else if loss_age_ms >= climb_wait_ms && since_change_ms >= climb_wait_ms {
        level - 1
    } else {
        level
    }
}

/// How long climbs wait after the ladder changes from `last` to `next`, leaving `from`,
/// `since_change_ms` after `last` (share-rules.ts climbWaitAfter). The climb that ends a start
/// above [`START_LEVEL`] (the TCP fallback's, [`start_level`]) leaves the next climb the plain
/// start's wait, [`FIRST_CLIMB_MS`]: that start was no step down. It is a climb all the same: a
/// loss right after it steps back at once ([`next_level`]), not after the start's hold, which is
/// there for the start key's own loss reports (review R2). A step down right after a climb,
/// within the wait, is a climb that failed: the wait doubles, from [`CLIMB_AFTER_MS`] at least,
/// to [`CLIMB_MAX_MS`] at most. A climb, or a step down, after a climb that held for the wait
/// starts it over at [`CLIMB_AFTER_MS`]. Anything else keeps it.
pub fn climb_wait_after(
    wait_ms: u64,
    from: u8,
    last: Change,
    next: Change,
    since_change_ms: u64,
) -> u64 {
    if last == Change::Start && next == Change::Up && from > START_LEVEL {
        return FIRST_CLIMB_MS;
    }
    if last != Change::Up {
        return wait_ms;
    }
    if since_change_ms >= wait_ms {
        CLIMB_AFTER_MS
    } else if next == Change::Down {
        (wait_ms.max(CLIMB_AFTER_MS) * 2).min(CLIMB_MAX_MS)
    } else {
        wait_ms
    }
}

/// Bitrate (kbps) and frame rate of `level` for a share configured at `kbps` and `fps`.
pub fn level_rate(kbps: u32, fps: u32, level: u8, content: Content) -> (u32, u32) {
    let (scale, divisor, _) = rung(content, level);
    (((kbps as f32) * scale) as u32, (fps / divisor).max(1))
}

/// The size tier's box at `level` for `content`: each side times the rung's share, even, at
/// least 2 (`size::send_size` then keeps the source's shape within its pixels).
pub fn level_tier(tier: (u32, u32), level: u8, content: Content) -> (u32, u32) {
    let (_, _, share) = rung(content, level);
    let side = |s: u32| ((((s as f32) * share).round() as u32) & !1).max(2);
    (side(tier.0), side(tier.1))
}
