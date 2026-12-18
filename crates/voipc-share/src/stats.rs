//! What the sharer's stats show of its share as it goes out (row 6.1): the ladder level, size and
//! frame rate of the last frame that went out, not the setting picked in the dialog. Counted on the
//! sharer's device; nothing of it is sent.

use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
mod tests;

/// The share as its last frame went out: one word, so a reader never sees half of a change.
#[derive(Default)]
pub struct GoingOut(AtomicU64);

/// [`GoingOut`] read: what the last frame went out at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Out {
    /// The ladder level (0: the configured quality).
    pub level: u8,
    pub width: u16,
    pub height: u16,
    /// The frame rate that level sends at (the frames counted going out are the measured one).
    pub fps: u8,
}

/// Set in the word: none of a real share's fields is all zero together, so 0 reads as "none".
const SET: u64 = 1 << 63;

impl GoingOut {
    /// A frame went out at `level`, `size` and `fps`.
    pub fn set(&self, level: u8, size: (u32, u32), fps: u32) {
        let w = size.0.min(u16::MAX as u32) as u64;
        let h = size.1.min(u16::MAX as u32) as u64;
        let fps = fps.min(u8::MAX as u32) as u64;
        self.0.store(
            SET | (level as u64) << 40 | fps << 32 | w << 16 | h,
            Ordering::Relaxed,
        );
    }

    /// A new share: nothing went out yet.
    pub fn clear(&self) {
        self.0.store(0, Ordering::Relaxed);
    }

    /// What the last frame went out at; `None` before one did.
    pub fn get(&self) -> Option<Out> {
        let v = self.0.load(Ordering::Relaxed);
        (v & SET != 0).then_some(Out {
            level: (v >> 40) as u8,
            fps: (v >> 32) as u8,
            width: (v >> 16) as u16,
            height: v as u16,
        })
    }
}
