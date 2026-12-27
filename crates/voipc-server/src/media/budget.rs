//! A sharer's media budget at the relay (1.16, row 4.5): how much share video and share sound
//! one session may have fanned out per second, spent so that one refusal costs one frame.
//!
//! Video is charged one token per fragment, as before (FA-3 H1: no share the bench measured
//! comes near it; it bites above ~12 Mbit/s or ~500 KB at once). What changed, in the safe
//! form the skeptic gave (sk3 P9): once a fragment of a frame is refused, the rest of that
//! frame is refused too, without spending, since no viewer can decode it (before, the budget
//! refilled mid-frame and let later fragments of a broken frame out to every viewer); and a
//! fragment whose index is not below its frame's fragment count is dropped, since no frame
//! has it (deciding a whole frame by its first fragment's count, as first proposed, would let
//! a sharer that claims one fragment send any number). The share's sound (0x15) spends from a
//! bucket of its own, so a share's video at its budget no longer silences its sound.
//!
//! A camera (0x16, 0x17; 1.17) spends from a budget of its own by the same frame rule
//! (`FrameBudget::camera`), so a camera can never eat its sender's share's picture or sound.

use std::time::{Duration, Instant};

use voipc_protocol::video::VIDEO_HEADER_SIZE;
use voipc_relay_rate::RateLimiter;

/// What a video may send against the rate it is counted at (its ceiling): encoders overshoot
/// for a second or two, and each fragment has its header.
const SLACK: f64 = 1.6;

/// How long after a share was refused a higher ceiling it may ask again.
const RAISE_AGAIN: Duration = Duration::from_secs(1);

/// What a sharer's packet may do (`ShareBudget::spend`).
#[derive(Debug, PartialEq, Eq)]
pub enum Spent {
    /// Fan it out.
    Pass,
    /// Over the budget: dropped, and its frame is broken; the relay asks the sharer for the
    /// keyframe that ends it (once a frame: its other fragments are `Rest`).
    Refused,
    /// A later fragment of a frame already refused, or a sound packet over its own budget:
    /// dropped, nothing asked.
    Rest,
    /// No frame has it (too short, or its index is not below its count): dropped.
    Malformed,
}

/// One session's budget as a sharer (`UserSession::share_budget`).
pub struct ShareBudget {
    /// Video fragments (0x13, 0x14): 1200 a second ≈ 12 Mbit/s of 1280-byte fragments, which
    /// covers 1080p60 (~7.5 Mbit/s) with headroom; a burst of 400 takes a whole keyframe (up
    /// to 255 fragments).
    ///
    /// Their bytes too, by the ceiling the share is counted at (`SLACK`). One that needs more
    /// is counted at the next ceiling when the relay has room (`ServerState::raise_share`):
    /// an app may go on to a larger picture without a word.
    video: FrameBudget,
    /// What `video` was made for (kbit/s).
    ceiling: u32,
    /// When a higher ceiling was refused last.
    raise_refused: Option<Instant>,
    /// Share sound (0x15): one Opus frame per 20 ms is 50 a second; 120 leaves room for a
    /// delayed copy of each while loss is reported (row 5.4), the burst 2 s of it.
    sound: RateLimiter,
}

impl Default for ShareBudget {
    fn default() -> Self {
        Self::of(SHARE_TOP_KBPS)
    }
}

/// The highest rate a share is counted at (`share_ceiling_kbps`).
pub const SHARE_TOP_KBPS: u32 = 7500;

impl ShareBudget {
    /// The budget of a share counted at `ceiling` kbit/s.
    pub fn of(ceiling: u32) -> Self {
        Self {
            video: FrameBudget::new(400.0, 1200.0).at(ceiling),
            ceiling,
            raise_refused: None,
            sound: RateLimiter::new(100.0, 120.0),
        }
    }

    /// The ceiling it was made for, if a higher one may be asked for now.
    pub fn wants_more(&self) -> Option<u32> {
        let again = self
            .raise_refused
            .is_none_or(|at| at.elapsed() >= RAISE_AGAIN);
        (again && self.ceiling < SHARE_TOP_KBPS).then_some(self.ceiling)
    }

    /// The relay has no room for a higher ceiling now.
    pub fn no_more(&mut self) {
        self.raise_refused = Some(Instant::now());
    }

    /// A budget with these buckets, (burst, per second) each (tests).
    #[cfg(test)]
    pub fn with(video: (f64, f64), sound: (f64, f64)) -> Self {
        Self {
            video: FrameBudget::new(video.0, video.1),
            ceiling: SHARE_TOP_KBPS,
            raise_refused: None,
            sound: RateLimiter::new(sound.0, sound.1),
        }
    }

    /// Spend for `packet`, a share video fragment (0x13, 0x14) or share sound (0x15). Reads
    /// only the type, and for video `frame_id` (bytes 5..9), `fragment_index` (9) and
    /// `fragment_count` (10).
    pub fn spend(&mut self, packet: &[u8]) -> Spent {
        if packet.first() == Some(&0x15) {
            return if self.sound.try_consume() {
                Spent::Pass
            } else {
                Spent::Rest
            };
        }
        self.video.spend(packet)
    }
}

/// One kind of video's fragments, one token each; once a fragment of a frame is refused, the
/// rest of that frame is refused too, without spending.
pub struct FrameBudget {
    bucket: RateLimiter,
    /// Its bytes, where they are counted.
    bytes: Option<RateLimiter>,
    /// The frame one of whose fragments was refused last: the rest of it goes nowhere.
    refused_frame: Option<u32>,
}

impl FrameBudget {
    /// A bucket of `burst` fragments refilled at `per_second`.
    pub fn new(burst: f64, per_second: f64) -> Self {
        Self {
            bucket: RateLimiter::new(burst, per_second),
            bytes: None,
            refused_frame: None,
        }
    }

    /// Its bytes counted too, for a video counted at `ceiling` kbit/s (`SLACK`); the burst is
    /// that of a keyframe with every fragment full, twice over.
    fn at(mut self, ceiling: u32) -> Self {
        let per_second = ceiling as f64 * 1000.0 / 8.0 * SLACK;
        self.bytes = Some(RateLimiter::new(640.0 * 1024.0, per_second));
        self
    }

    /// A camera's (`UserSession::camera_budget`): 220 fragments a second ≈ 2.2 Mbit/s of
    /// 1280-byte fragments, over half as much again as a camera's best quality takes (1280x720 at
    /// 30 fps, 1100 kbit/s: some 130, since a frame's last fragment is rarely full); a burst of 100
    /// takes a camera's keyframe (some 20-40 fragments) twice over. Relays before 1.18.0 allow 150.
    pub fn camera() -> Self {
        Self::new(100.0, 220.0).at(crate::state::CAMERA_TOP_KBPS)
    }

    /// Spend for `packet`, a video fragment. Reads only `frame_id` (bytes 5..9),
    /// `fragment_index` (9) and `fragment_count` (10).
    pub fn spend(&mut self, packet: &[u8]) -> Spent {
        if packet.len() < VIDEO_HEADER_SIZE || packet[9] >= packet[10] {
            return Spent::Malformed;
        }
        let frame = u32::from_be_bytes([packet[5], packet[6], packet[7], packet[8]]);
        if self.refused_frame == Some(frame) {
            return Spent::Rest;
        }
        let bytes = packet.len() as f64;
        if self.bucket.try_consume() && self.bytes.as_mut().is_none_or(|b| b.try_consume_n(bytes)) {
            Spent::Pass
        } else {
            self.refused_frame = Some(frame);
            Spent::Refused
        }
    }
}

#[cfg(test)]
mod tests;
