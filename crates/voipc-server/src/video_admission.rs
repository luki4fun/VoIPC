//! Whether a viewer's video frame goes to its stream writer now, waits whole for room in its
//! window, or is dropped whole until the next keyframe, and why it was dropped
//! (`VideoAdmission`), read from the frame id and fragment count of its fragments' headers.
//! One admission per stream a viewer gets: its share's, and each camera's (1.17), which never
//! waits.

use std::collections::{HashMap, VecDeque};

use bytes::Bytes;
use tokio::time::Instant;
use voipc_protocol::types::SessionId;
use voipc_protocol::video::{MAX_FRAGMENTS_PER_FRAME, MAX_VIDEO_PACKET_SIZE, VIDEO_HEADER_SIZE};

use crate::video_drops::Why;
use crate::video_stream::{FrameKey, Stream};

/// Whole-frame admission of video fragments into one viewer's stream queue.
///
/// Dropping single fragments on a full queue cost the viewer the frame anyway
/// and let every delta after it through to be discarded on arrival. A frame
/// is now let in on its first fragment only if all of it fits; after a
/// refusal, deltas are refused until the keyframe they all depend on. Deltas
/// also leave room for a whole keyframe, so the one that ends a drop is never
/// refused for a queue the deltas filled.
///
/// By time too (1.16, row 4.2): a delta is refused while its viewer is behind
/// (`ViewerLink::behind`: its path is queued, its round trip 300 ms over its least, and its
/// oldest frame not yet delivered waits more than 250 ms past that least), so a viewer whose
/// link is smaller than the share loses frames instead of filling its link's queue, where its
/// voice waits too. A keyframe is never refused for that: it is what ends a drop.
///
/// By its window (W3f): a frame that does not fit the viewer's window (`ViewerLink::fits`)
/// waits here, whole, and every frame after it waits behind it, until deliveries make room
/// (`ready`). A delta that waited too long (`ViewerLink::wait_ends`) is dropped with all that
/// wait behind it, and deltas are refused until the next keyframe (`drop_all_waiting`). A keyframe
/// waits as long as it takes and never splits; one that arrives ends the wait of every frame
/// before it, which it makes needless.
///
/// A camera's (`yields`, 1.17): a frame that would wait is refused instead (`Why::Yield`), so a
/// viewer short of room loses its cameras' frames before its share's, and the frames waiting
/// for the window are only ever the share's.
#[derive(Default)]
pub(crate) struct VideoAdmission {
    /// (frame_id, verdict) of the frame being queued.
    current: Option<(u32, Admit)>,
    /// How many fragments of `current` are still to come, by what its first said, while it
    /// passes: the room was decided on that many.
    to_come: usize,
    /// The longest a fragment of `current` may be, by its first (`fragment_bytes`): the room was
    /// decided on that too.
    longest: usize,
    /// A frame was refused: nothing decodes again before a keyframe.
    pub(crate) await_key: bool,
    /// A drop of ours started (not the wait at the start, `start_on_key`, which asks nobody):
    /// the deltas it refuses ask for the keyframe that ends it (`drop_asks`).
    pub(crate) asks: bool,
    /// Frames waiting for room, oldest first: a keyframe only ever first.
    waiting: VecDeque<Waiting>,
    /// Their fragments.
    waiting_fragments: usize,
    /// The frames dropped since `take_drops`: whose stream, why, how many (row 6.2).
    drops: Vec<(Stream, Why, u64)>,
    /// A camera's: nothing waits, a frame that would is refused (`Why::Yield`).
    yields: bool,
}

/// What `VideoAdmission::admit` made of a fragment's frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Admit {
    /// To the stream writer now.
    Pass,
    /// Dropped.
    Refused,
    /// Kept with its frame, which waits for room.
    Waits,
}

/// A frame waiting for room in its viewer's window.
pub(crate) struct Waiting {
    pub(crate) id: u32,
    pub(crate) key: bool,
    pub(crate) bytes: u64,
    /// Whose stream, for the keyframe its drop asks for.
    stream: Stream,
    /// When it began to wait.
    since: Instant,
    /// Its fragments so far.
    pub(crate) packets: Vec<Bytes>,
}

impl Waiting {
    /// Which frame it is, among every stream its viewer gets.
    pub(crate) fn frame(&self) -> FrameKey {
        FrameKey {
            stream: self.stream,
            id: self.id,
        }
    }
}

/// Fragments waiting at most: past it a waiting keyframe keeps only itself, and the deltas
/// are dropped (two whole frames of the largest kind).
const MAX_WAITING_FRAGMENTS: usize = 2 * MAX_FRAGMENTS_PER_FRAME;

impl VideoAdmission {
    /// `start_on_key`: refuse deltas until the first keyframe, as after a
    /// refusal.
    pub(crate) fn new(start_on_key: bool) -> Self {
        Self {
            await_key: start_on_key,
            ..Self::default()
        }
    }

    /// A camera's, for a viewer that starts watching it mid-stream: deltas are refused until
    /// its first keyframe, and nothing waits (`yields`).
    pub(crate) fn camera() -> Self {
        Self {
            await_key: true,
            yields: true,
            ..Self::default()
        }
    }

    /// `decide` with no window (the TCP tunnel, an edge's feed): whether the fragment passed.
    #[cfg(test)]
    pub(crate) fn admit(
        &mut self,
        packet: &[u8],
        room: usize,
        behind: impl FnOnce() -> bool,
    ) -> bool {
        let packet = Bytes::copy_from_slice(packet);
        let now = Instant::now();
        self.decide(&packet, room, now, behind, |_| true) == Admit::Pass
    }

    /// `room` is the free space in the queue, in fragments; `behind` says whether the
    /// viewer is behind, asked only of a delta that would be let in otherwise; `fits`
    /// whether a frame of so many bytes fits the viewer's window now. Reads only `frame_id`
    /// (bytes 5..9) and `fragment_count` (byte 10), like `FrameGrouper`.
    pub(crate) fn decide(
        &mut self,
        packet: &Bytes,
        room: usize,
        now: Instant,
        behind: impl FnOnce() -> bool,
        fits: impl FnOnce(u64) -> bool,
    ) -> Admit {
        if packet.len() < VIDEO_HEADER_SIZE {
            return Admit::Refused;
        }
        let frame_id = frame_id(packet);
        if let Some((id, verdict)) = self.current {
            if id == frame_id {
                if packet.len() > self.longest {
                    return Admit::Refused;
                }
                return match verdict {
                    Admit::Waits => self.wait_with(packet.clone()),
                    // More than it said it has: past them it would pass without end
                    Admit::Pass if self.to_come == 0 => Admit::Refused,
                    Admit::Pass => {
                        self.to_come -= 1;
                        Admit::Pass
                    }
                    Admit::Refused => Admit::Refused,
                };
            }
        }
        let key = matches!(packet[0], 0x14 | 0x17);
        let need = packet[10] as usize + if key { 0 } else { MAX_FRAGMENTS_PER_FRAME };
        if key {
            // Every frame before it is needless now
            self.waiting.clear();
            self.waiting_fragments = 0;
        }
        // In this order, as before: `behind` is asked only of a delta let in otherwise
        let refused = if !key && self.await_key {
            Some(Why::GiveUp)
        } else if room < need {
            Some(Why::Admission)
        } else if !key && behind() {
            Some(Why::Behind)
        } else {
            None
        };
        let mut verdict = if refused.is_some() {
            Admit::Refused
        } else if !self.waiting.is_empty() || !fits(frame_bytes(packet)) {
            Admit::Waits
        } else {
            Admit::Pass
        };
        // A camera's frame never waits: it yields to the share's
        let refused = if verdict == Admit::Waits && self.yields {
            verdict = Admit::Refused;
            Some(Why::Yield)
        } else {
            refused
        };
        if let Some(why) = refused {
            self.drops.push((Stream::of(packet), why, 1));
        }
        self.asks |= verdict == Admit::Refused && !self.await_key;
        self.await_key = verdict == Admit::Refused;
        self.current = Some((frame_id, verdict));
        self.to_come = usize::from(packet[10]).saturating_sub(1);
        self.longest = fragment_bytes(packet);
        if verdict == Admit::Waits {
            self.waiting.push_back(Waiting {
                id: frame_id,
                key,
                bytes: frame_bytes(packet),
                stream: Stream::of(packet),
                since: now,
                packets: Vec::new(),
            });
            return self.wait_with(packet.clone());
        }
        verdict
    }

    /// One more fragment for the last frame waiting; past `MAX_WAITING_FRAGMENTS` the deltas
    /// waiting are dropped (a keyframe first keeps waiting, alone). What became of its frame.
    /// A frame takes no more of them than its first said it has: a waiting keyframe is never
    /// dropped, so one sent over and over would fill the memory.
    fn wait_with(&mut self, packet: Bytes) -> Admit {
        if let Some(last) = self.waiting.back_mut() {
            let first = last.packets.first();
            if first.is_none_or(|first| last.packets.len() < usize::from(first[10])) {
                last.packets.push(packet);
                self.waiting_fragments += 1;
            }
        }
        if self.waiting_fragments > MAX_WAITING_FRAGMENTS {
            let keep = usize::from(self.waiting.front().is_some_and(|frame| frame.key));
            self.drop_waiting(keep, Why::Overflow);
        }
        self.current.map_or(Admit::Refused, |(_, verdict)| verdict)
    }

    /// Drop the waiting frames after the first `keep`, for `why`: deltas are refused until a
    /// keyframe.
    fn drop_waiting(&mut self, keep: usize, why: Why) {
        for frame in self.waiting.drain(keep..) {
            self.waiting_fragments -= frame.packets.len();
            if self.current.is_some_and(|(id, _)| id == frame.id) {
                self.current = Some((frame.id, Admit::Refused));
            }
            self.drops.push((frame.stream, why, 1));
        }
        self.asks |= !self.await_key;
        self.await_key = true;
    }

    /// Whether frames wait for room.
    pub(crate) fn is_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    /// The bytes of the frames waiting.
    pub(crate) fn waiting_bytes(&self) -> u64 {
        self.waiting.iter().map(|frame| frame.bytes).sum()
    }

    /// When the oldest frame waiting began to wait, if it is a delta (a keyframe waits as long
    /// as it takes).
    pub(crate) fn oldest_delta(&self) -> Option<Instant> {
        self.waiting
            .front()
            .filter(|frame| !frame.key)
            .map(|frame| frame.since)
    }

    /// The oldest frame waiting, if it fits now (`fits`) and the stream queue has `room` for
    /// all of it, and a delta for a whole keyframe after it too (as `decide`): it goes to the
    /// stream writer; its fragments still to come go there too.
    pub(crate) fn ready(&mut self, fits: impl FnOnce(u64) -> bool, room: usize) -> Option<Waiting> {
        let first = self.waiting.front()?;
        let total = self
            .current
            .filter(|&(id, _)| id == first.id)
            .map_or(first.packets.len(), |_| usize::from(first.packets[0][10]));
        let need = total
            + if first.key {
                0
            } else {
                MAX_FRAGMENTS_PER_FRAME
            };
        if room < need || !fits(first.bytes) {
            return None;
        }
        let frame = self.waiting.pop_front()?;
        self.waiting_fragments -= frame.packets.len();
        if self.current.is_some_and(|(id, _)| id == frame.id) {
            self.current = Some((frame.id, Admit::Pass));
            self.to_come = total.saturating_sub(frame.packets.len());
        }
        Some(frame)
    }

    /// The viewer cannot carry the share now: every frame waiting is dropped, deltas are
    /// refused until a keyframe, and the sharer the drop asks is returned (none if nothing
    /// waited).
    pub(crate) fn drop_all_waiting(&mut self) -> Option<SessionId> {
        let sharer = self.waiting.front()?.stream.sender;
        self.drop_waiting(0, Why::Window);
        Some(sharer)
    }

    /// The frames dropped since the last call, whose stream each was and why (row 6.2):
    /// the pump counts them where the relay keeps its counts (`video_drops`).
    pub(crate) fn take_drops(&mut self) -> std::vec::Drain<'_, (Stream, Why, u64)> {
        self.drops.drain(..)
    }

    /// Whether `packet` starts a frame this admission has not decided yet.
    pub(crate) fn starts_frame(&self, packet: &[u8]) -> bool {
        packet.len() >= VIDEO_HEADER_SIZE
            && self.current.is_none_or(|(id, _)| id != frame_id(packet))
    }
}

/// Each camera's admission for one viewer (1.17), by its sender: made at the camera's first
/// fragment (`VideoAdmission::camera`, so it starts on a keyframe), the one quiet longest
/// forgotten past `MAX_CAMERAS`.
///
/// Up to `cameras_watched` cameras' frames are interleaved in the one cameras' queue, so each
/// camera's admission decides against the room the others' frames let in and not yet whole
/// still need (`room_for`): two keyframes admitted against the same room could otherwise
/// together not fit, and the second would lose its tail in the queue, uncounted (cam-a review
/// F7).
#[derive(Default)]
pub(crate) struct CameraAdmissions {
    by_sender: HashMap<SessionId, Camera>,
    /// When each fragment still in the queue went into it, oldest first, and maybe some of those
    /// the writer took since (`late`).
    queued_at: VecDeque<Instant>,
}

/// One camera's admission, when it was last used, and the fragments of its frame let in that
/// are still to come.
struct Camera {
    admission: VideoAdmission,
    used: Instant,
    owed: usize,
}

/// Camera admissions kept at most: a viewer watches `[media] cameras_watched` (9 by default).
const MAX_CAMERAS: usize = 32;

/// How long the rest of a camera's frame let in is owed room after its last fragment came: a
/// frame's fragments come within milliseconds of each other.
const OWED_FOR: std::time::Duration = std::time::Duration::from_secs(1);

/// How long a camera's fragment may wait for a writer that nothing tells the path of (the TCP
/// tunnel's) before the cameras' deltas are refused: past it they show the past, and only a
/// drop tells their senders to send less.
const LATE_AFTER: std::time::Duration = std::time::Duration::from_millis(500);

impl CameraAdmissions {
    /// `sender`'s camera's admission, used `now`.
    pub(crate) fn of(&mut self, sender: SessionId, now: Instant) -> &mut VideoAdmission {
        if !self.by_sender.contains_key(&sender) && self.by_sender.len() >= MAX_CAMERAS {
            let quiet = self
                .by_sender
                .iter()
                .min_by_key(|(_, camera)| camera.used)
                .map(|(&id, _)| id);
            if let Some(quiet) = quiet {
                self.by_sender.remove(&quiet);
            }
        }
        let camera = self.by_sender.entry(sender).or_insert_with(|| Camera {
            admission: VideoAdmission::camera(),
            used: now,
            owed: 0,
        });
        camera.used = now;
        &mut camera.admission
    }

    /// The room in a queue with `free` fragments free that `sender`'s camera may decide its
    /// frame against `now`: what the other cameras' frames let in and not yet whole leave of
    /// it. A frame whose rest has not come for `OWED_FOR` (its camera stopped mid-frame) is
    /// owed nothing.
    pub(crate) fn room_for(&self, sender: SessionId, free: usize, now: Instant) -> usize {
        let owed: usize = self
            .by_sender
            .iter()
            .filter(|(&id, camera)| id != sender && now.duration_since(camera.used) < OWED_FOR)
            .map(|(_, camera)| camera.owed)
            .sum();
        free.saturating_sub(owed)
    }

    /// Whether the oldest of the `waiting` fragments in the queue went in longer than
    /// `LATE_AFTER` before `now`.
    pub(crate) fn late(&mut self, waiting: usize, now: Instant) -> bool {
        let taken = self.queued_at.len().saturating_sub(waiting);
        self.queued_at.drain(..taken);
        self.queued_at
            .front()
            .is_some_and(|&at| now.duration_since(at) > LATE_AFTER)
    }

    /// `packet`, a fragment of `sender`'s camera that passed, is in the queue since `now`
    /// (`starts`: the first of its frame): the rest of its frame is owed room.
    pub(crate) fn queued(&mut self, sender: SessionId, packet: &[u8], starts: bool, now: Instant) {
        self.queued_at.push_back(now);
        if let Some(camera) = self.by_sender.get_mut(&sender) {
            camera.owed = if starts {
                usize::from(packet[10]).saturating_sub(1)
            } else {
                camera.owed.saturating_sub(1)
            };
        }
    }
}

/// A video fragment's frame id (header bytes 5..9); the caller checked its length.
pub(crate) fn frame_id(packet: &[u8]) -> u32 {
    u32::from_be_bytes([packet[5], packet[6], packet[7], packet[8]])
}

/// Whether a video fragment is its frame's last (index, byte 9, one short of its count, byte
/// 10); the caller checked its length.
pub(crate) fn is_last(packet: &[u8]) -> bool {
    usize::from(packet[9]) + 1 == usize::from(packet[10])
}

/// A video fragment's sender (header bytes 1..5); the caller checked its length.
pub(crate) fn sharer_of(packet: &[u8]) -> SessionId {
    u32::from_be_bytes([packet[1], packet[2], packet[3], packet[4]])
}

/// The longest a frame's fragments can be, from the one that came first: every app cuts a frame
/// into pieces of one length but the last. The last of several says nothing about the others.
fn fragment_bytes(packet: &[u8]) -> usize {
    if packet[10] > 1 && is_last(packet) {
        packet.len().max(MAX_VIDEO_PACKET_SIZE)
    } else {
        packet.len()
    }
}

/// What a frame costs its viewer's stream at most, from the fragment that came first: as many
/// as it says, each as long as they can be (`fragment_bytes`), with their length prefixes.
pub(crate) fn frame_bytes(packet: &[u8]) -> u64 {
    u64::from(packet[10]) * (fragment_bytes(packet) as u64 + 2)
}

#[cfg(test)]
mod tests;
