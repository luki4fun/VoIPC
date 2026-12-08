//! The video this relay drops, counted by why and by stream (a share or a camera, 1.16 row 6.2,
//! 1.17), for its operator: in the minute's report (the `last minute` log line and the admin's
//! Load view) and one line when a share ends. Whole frames, counted from the cleartext header
//! only: never what a frame holds. What the relay drops on its way to an edge (the edge's feed:
//! its admission, or full at the fan-out) counts here as a viewer's drops do, since every viewer
//! there loses the frame; an edge counts the frames it drops for its own viewers in its own
//! minute line (`frames dropped`).

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use voipc_protocol::types::SessionId;

use crate::video_stream::{Kind, Stream};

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
    /// A camera's frame while the viewer had no room for it beside its share: its path held
    /// to its window, or the share's frames waiting for it (`VideoAdmission`, 1.17). A camera
    /// yields first.
    Yield,
}

impl Why {
    const ALL: [Why; 7] = [
        Why::Budget,
        Why::Admission,
        Why::Window,
        Why::Overflow,
        Why::Behind,
        Why::GiveUp,
        Why::Yield,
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
            Why::Yield => "yield",
        }
    }
}

/// Frames dropped, by why.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Counts([u64; 7]);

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

/// A stream's counts: this minute's, and since it started.
#[derive(Default)]
struct Tally {
    minute: Counts,
    whole: Counts,
}

/// Every stream's drops (`ServerState::video_drops`), by its sender's session and its kind.
#[derive(Default)]
pub struct VideoDrops {
    streams: Mutex<HashMap<Stream, Tally>>,
}

impl VideoDrops {
    /// `frames` of `stream` (a bare session: its share) dropped for `why`.
    pub fn count(&self, stream: impl Into<Stream>, why: Why, frames: u64) {
        if frames == 0 {
            return;
        }
        let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let tally = streams.entry(stream.into()).or_default();
        tally.minute.add(why, frames);
        tally.whole.add(why, frames);
    }

    /// The minute's counts of each stream that dropped any, which start the next minute. A
    /// stream no longer `live` is forgotten once its minute is told (a drop counted after its
    /// end). `live` is asked with no lock of ours held: it may take the state's own.
    pub fn take_minute(&self, live: impl Fn(Stream) -> bool) -> BTreeMap<Stream, Counts> {
        let (minute, known): (BTreeMap<Stream, Counts>, Vec<Stream>) = {
            let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
            let minute = streams
                .iter_mut()
                .filter(|(_, s)| !s.minute.is_empty())
                .map(|(&stream, s)| (stream, std::mem::take(&mut s.minute)))
                .collect();
            (minute, streams.keys().copied().collect())
        };
        let gone: Vec<Stream> = known.into_iter().filter(|&s| !live(s)).collect();
        if !gone.is_empty() {
            let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
            for stream in gone {
                // A drop counted meanwhile is told next minute
                if streams.get(&stream).is_some_and(|s| s.minute.is_empty()) {
                    streams.remove(&stream);
                }
            }
        }
        minute
    }

    /// `stream` (a bare session: its share) ended: what it dropped since it started, if
    /// anything.
    pub fn ended(&self, stream: impl Into<Stream>) -> Option<Counts> {
        let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        streams
            .remove(&stream.into())
            .map(|s| s.whole)
            .filter(|c| !c.is_empty())
    }
}

/// The minute's drops as the report says them: one line a stream for the Load view, by its
/// sender's name (`name_of`; the view names shares so), and one part of the log line, by its
/// sender's session id (the log names nobody at `info`).
pub fn minute_lines(
    minute: &BTreeMap<Stream, Counts>,
    name_of: impl Fn(SessionId) -> String,
) -> (Vec<String>, Option<String>) {
    if minute.is_empty() {
        return (Vec::new(), None);
    }
    let load = minute
        .iter()
        .map(|(stream, c)| {
            let name = name_of(stream.sender);
            format!(
                "video dropped, {name}'s {}: {}",
                word(stream.kind),
                c.line()
            )
        })
        .collect();
    let log = minute
        .iter()
        .map(|(stream, c)| {
            let sender = stream.sender;
            format!("{} of session {sender}: {}", word(stream.kind), c.line())
        })
        .collect::<Vec<_>>()
        .join("; ");
    (load, Some(format!("video dropped: {log}")))
}

/// A stream's kind in the report.
fn word(kind: Kind) -> &'static str {
    match kind {
        Kind::Share => "share",
        Kind::Camera => "camera",
    }
}
