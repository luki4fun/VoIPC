//! The share video this relay drops, counted by why and by share (1.16, row 6.2), for its
//! operator: in the minute's report (the `last minute` log line and the admin's Load view) and
//! one line when a share ends. Whole frames, counted from the cleartext header only: never what
//! a frame holds. What the relay drops on its way to an edge (the edge's feed: its admission, or
//! full at the fan-out) counts here as a viewer's drops do, since every viewer there loses the
//! frame; an edge counts the frames it drops for its own viewers in its own minute line (`frames
//! dropped`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use voipc_protocol::types::SessionId;

#[cfg(test)]
mod tests;

/// Why the relay dropped a frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    /// Over its sharer's budget at the relay (`media::ShareBudget`): it goes to no viewer.
    Budget,
    /// A viewer's stream queue had no room for the whole frame (`VideoAdmission`).
    Admission,
    /// It waited for room in a viewer's window too long, and went with all behind it
    /// (`ViewerLink::wait_ends`).
    Window,
    /// A viewer's queue was full: its media queue (or an edge's feed) when the frame was fanned
    /// out, or the frames waiting for its window past two whole frames.
    Overflow,
    /// A delta, while the viewer's path was queued and its frames late (`ViewerLink::behind`).
    Behind,
    /// A delta after a drop, given up until the keyframe that ends it: nothing could decode it.
    GiveUp,
}

impl Why {
    const ALL: [Why; 6] = [
        Why::Budget,
        Why::Admission,
        Why::Window,
        Why::Overflow,
        Why::Behind,
        Why::GiveUp,
    ];

    /// Its word in the report.
    pub fn name(self) -> &'static str {
        match self {
            Why::Budget => "budget",
            Why::Admission => "admission",
            Why::Window => "window wait",
            Why::Overflow => "overflow",
            Why::Behind => "behind",
            Why::GiveUp => "give-up",
        }
    }
}

/// Frames dropped, by why.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Counts([u64; 6]);

impl Counts {
    fn add(&mut self, why: Why, frames: u64) {
        self.0[why as usize] += frames;
    }

    pub fn get(&self, why: Why) -> u64 {
        self.0[why as usize]
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|&n| n == 0)
    }

    /// "budget 3, behind 12": the reasons that dropped any, in a fixed order.
    pub fn line(&self) -> String {
        Why::ALL
            .iter()
            .filter(|&&why| self.get(why) > 0)
            .map(|&why| format!("{} {}", why.name(), self.get(why)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// A share's counts: this minute's, and since it started.
#[derive(Default)]
struct Share {
    minute: Counts,
    whole: Counts,
}

/// Every share's drops (`ServerState::video_drops`), by its sharer's session.
#[derive(Default)]
pub struct VideoDrops {
    shares: Mutex<HashMap<SessionId, Share>>,
}

impl VideoDrops {
    /// `frames` of `sharer`'s share dropped for `why`.
    pub fn count(&self, sharer: SessionId, why: Why, frames: u64) {
        if frames == 0 {
            return;
        }
        let mut shares = self.shares.lock().unwrap_or_else(|e| e.into_inner());
        let share = shares.entry(sharer).or_default();
        share.minute.add(why, frames);
        share.whole.add(why, frames);
    }

    /// The minute's counts of each share that dropped any, by sharer, which start the next
    /// minute. A share no longer `live` is forgotten once its minute is told (a drop counted
    /// after its end).
    /// `live` is asked with no lock of ours held: it may take the state's own.
    pub fn take_minute(&self, live: impl Fn(SessionId) -> bool) -> BTreeMap<SessionId, Counts> {
        let (minute, known): (BTreeMap<SessionId, Counts>, Vec<SessionId>) = {
            let mut shares = self.shares.lock().unwrap_or_else(|e| e.into_inner());
            let minute = shares
                .iter_mut()
                .filter(|(_, s)| !s.minute.is_empty())
                .map(|(&sharer, s)| (sharer, std::mem::take(&mut s.minute)))
                .collect();
            (minute, shares.keys().copied().collect())
        };
        let gone: Vec<SessionId> = known.into_iter().filter(|&s| !live(s)).collect();
        if !gone.is_empty() {
            let mut shares = self.shares.lock().unwrap_or_else(|e| e.into_inner());
            for sharer in gone {
                // A drop counted meanwhile is told next minute
                if shares.get(&sharer).is_some_and(|s| s.minute.is_empty()) {
                    shares.remove(&sharer);
                }
            }
        }
        minute
    }

    /// `sharer`'s share ended: what it dropped since it started, if anything.
    pub fn share_ended(&self, sharer: SessionId) -> Option<Counts> {
        let mut shares = self.shares.lock().unwrap_or_else(|e| e.into_inner());
        shares
            .remove(&sharer)
            .map(|s| s.whole)
            .filter(|c| !c.is_empty())
    }
}

/// The minute's drops as the report says them: one line a share for the Load view, by its
/// sharer's name (`name_of`; the view names shares so), and one part of the log line, by its
/// sharer's session id (the log names nobody at `info`).
pub fn minute_lines(
    minute: &BTreeMap<SessionId, Counts>,
    name_of: impl Fn(SessionId) -> String,
) -> (Vec<String>, Option<String>) {
    if minute.is_empty() {
        return (Vec::new(), None);
    }
    let load = minute
        .iter()
        .map(|(&sharer, c)| format!("video dropped, {}'s share: {}", name_of(sharer), c.line()))
        .collect();
    let log = minute
        .iter()
        .map(|(sharer, c)| format!("share of session {sharer}: {}", c.line()))
        .collect::<Vec<_>>()
        .join("; ");
    (load, Some(format!("video dropped: {log}")))
}
