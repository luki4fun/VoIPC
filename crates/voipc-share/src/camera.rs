//! The camera's rules on the desktop, the twin of the page's `client/src/lib/camera-rules.ts`
//! (keep them equal, as `ladder.rs` and `share-rules.ts` are): its face ladder and when it steps,
//! how many of its frames may be on their way, when it sends a keyframe, which cameras a viewer
//! asks the relay for, and which frames a viewer's new tile no longer takes (`ShownFloors`).

use std::collections::HashMap;

#[cfg(test)]
mod tests;

/// One rung of the face ladder: the box a camera's picture fits in, its frame rate and rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rung {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

/// The face ladder (camera-c0 "Sender", `CAMERA_LEVELS` on the page): a face keeps its frame
/// rate and gives up size first, then half its frames, then the camera pauses ("paused: weak
/// link"). The first [`QUALITIES`] rungs are the qualities a person picks from: a camera starts at
/// the one picked ([`top`]) and never climbs above it. The best one stays within what every relay
/// since 1.17.0 lets a camera send (150 fragments a second, some 1.4 Mbit/s).
pub const LEVELS: [Rung; 6] = [
    Rung {
        width: 1280,
        height: 720,
        fps: 30,
        kbps: 1100,
    },
    Rung {
        width: 960,
        height: 540,
        fps: 30,
        kbps: 850,
    },
    Rung {
        width: 640,
        height: 360,
        fps: 30,
        kbps: 600,
    },
    Rung {
        width: 480,
        height: 270,
        fps: 30,
        kbps: 350,
    },
    Rung {
        width: 320,
        height: 180,
        fps: 30,
        kbps: 200,
    },
    Rung {
        width: 320,
        height: 180,
        fps: 15,
        kbps: 120,
    },
];
/// The level past the last rung: nothing is encoded, our own tile says "paused: weak link".
pub const PAUSED: usize = LEVELS.len();
/// How many of the ladder's first rungs a person may pick as their camera's quality.
pub const QUALITIES: usize = 3;
/// The quality of a camera nobody picked one for: 960x540 (`CAMERA_DEFAULT_TOP` on the page).
pub const DEFAULT_TOP: usize = 1;

/// The most frames of one camera a viewer decodes in a second, and in one burst: past the ladder's
/// 30, and far below a share's (`viewer::MAX_VIEW_FPS`). A tile is shown without a click, up to
/// [`CAMERAS_WATCHED_MAX`] at once, and "nothing changed" frames cost their sender next to nothing.
pub const VIEW_FPS_MAX: u64 = 45;
/// The largest camera picture a viewer decodes: twice what the ladder's first rung sends, so a
/// later version's better camera still shows.
pub const VIEW_PIXELS_MAX: u64 = 2_088_960;

/// Whether a frame names a larger picture than a camera may have (`picture_size`). One that names
/// none passes: what comes out of the decoder is measured too ([`picture_too_large`]).
pub fn frame_too_large(codec: voipc_protocol::types::VideoCodec, data: &[u8]) -> bool {
    crate::codec::codec_of(codec)
        .is_some_and(|c| crate::picture_size::any(c, data, picture_too_large))
}

/// Whether a decoded picture is larger than a camera's may be.
pub fn picture_too_large(width: u32, height: u32) -> bool {
    width as u64 * height as u64 > VIEW_PIXELS_MAX
}

/// The safety net: a keyframe at least this often while encoding (the share has its own, 30 s).
pub const KEY_NET_MS: u64 = 20_000;
/// Forced keyframes (viewers' asks) at most this often: 9 tiles joining are not 9 keys.
pub const KEY_SPACING_MS: u64 = 500;
/// A step down waits this long after the last change, so one trouble is one step.
pub const STEP_HOLD_MS: u64 = 2_000;
/// Trouble seen this soon after a change is still the trouble that made it: the relay says one
/// drop at its next tick or two, before the lower rung had time to help.
pub const STEP_SETTLE_MS: u64 = 1_500;
/// A climb (or a paused camera's return) needs this long without trouble since the last one.
pub const CLIMB_AFTER_MS: u64 = 8_000;
/// The most cameras a viewer watches at once: the relay's default cap (`cameras_watched`),
/// `CAMERAS_WATCHED_MAX` on the page.
pub const CAMERAS_WATCHED_MAX: usize = 9;
/// Our camera's frames on their way at once, at least (a link with a short round trip)...
pub const IN_FLIGHT_MIN: usize = 3;
/// ...and at most: each holds one of the relay's 21 frame streams, which the share needs too.
pub const IN_FLIGHT_MAX: usize = 8;
/// How much later than the link's least round trip a frame's ack may come before it is a queue.
pub const ACK_MARGIN_MS: u64 = 50;
/// Frames that had to yield within a second that count as trouble (the page's
/// `YIELDS_FOR_TROUBLE`, web/backend/camera.ts): a share's keyframe spread over two round trips
/// holds a frame or two, which is no trouble.
pub const YIELDS_FOR_TROUBLE: usize = 5;

/// The rung a camera starts at and climbs back to for the quality picked, given by its picture's
/// height (`cameraTop` on the page): [`DEFAULT_TOP`] for none picked, or one that is not offered.
pub fn top(height: Option<u32>) -> usize {
    LEVELS[..QUALITIES]
        .iter()
        .position(|r| Some(r.height) == height)
        .unwrap_or(DEFAULT_TOP)
}

/// The top of a camera picked at `picked` while `cameras_on` cameras are on in its room, ours
/// included (`cameraTopAmong` on the page). Every viewer decodes them all, in tiles the smaller the
/// more there are: two go out at 1280x720 at most, three or four at 960x540, more at 640x360, so
/// they never cost a viewer more than nine cameras at 640x360 do.
pub fn top_among(picked: usize, cameras_on: usize) -> usize {
    picked.max(match cameras_on {
        0..=2 => 0,
        3..=4 => 1,
        _ => 2,
    })
}

/// The rung a level encodes at; None while paused.
pub fn rung(level: usize) -> Option<Rung> {
    LEVELS.get(level).copied()
}

/// The size a camera sends at `level`: the source's shape within the rung's box, which stands
/// for a picture that does (a phone held upright), never larger than the source, in even numbers
/// (H.264's 4:2:0 needs them); (0, 0) while paused (`cameraSize` on the page).
pub fn size(source: (u32, u32), level: usize) -> (u32, u32) {
    let Some(rung) = rung(level) else {
        return (0, 0);
    };
    let (sw, sh) = source;
    if sw == 0 || sh == 0 {
        return (0, 0);
    }
    let (box_w, box_h) = if sh > sw {
        (rung.height, rung.width)
    } else {
        (rung.width, rung.height)
    };
    let scale = 1f64
        .min(f64::from(box_w) / f64::from(sw))
        .min(f64::from(box_h) / f64::from(sh));
    // Math.round on the page: halves up
    let even =
        |n: u32| -> u32 { (2.0 * (f64::from(n) * scale / 2.0 + 0.5).floor()).max(2.0) as u32 };
    (even(sw), even(sh))
}

/// The camera's next level (`cameraNextLevel` on the page). `since_trouble_ms`: since the last
/// sign that the camera is too much (its viewers' links dropped or fell behind,
/// `CameraLinkSummary`; our uplink queued; frames that had to yield to the share); None: never.
/// `since_change_ms`: since the level last changed. Trouble steps it down one rung (to the pause
/// at most), at most once per [`STEP_HOLD_MS`] and only if it went on past [`STEP_SETTLE_MS`]
/// after the last change; a quiet [`CLIMB_AFTER_MS`] climbs one rung, up to `top`, which a camera
/// above it goes down to at once ([`top_among`]).
pub fn next_level(
    level: usize,
    top: usize,
    since_trouble_ms: Option<u64>,
    since_change_ms: u64,
) -> usize {
    if level < top {
        return top;
    }
    let fresh = since_trouble_ms.is_some_and(|t| since_change_ms >= t + STEP_SETTLE_MS);
    if fresh && level < PAUSED && since_change_ms >= STEP_HOLD_MS {
        return level + 1;
    }
    let quiet = since_trouble_ms.is_none_or(|t| t >= CLIMB_AFTER_MS);
    if level > top && quiet && since_change_ms >= CLIMB_AFTER_MS {
        return level - 1;
    }
    level
}

/// How many of our camera's frames may be on their way at once at `fps`, on a link whose least
/// round trip is `least_ms` (`cameraInFlightCap` on the page, cam-a review F1): the frames a round
/// trip and [`ACK_MARGIN_MS`] hold, within [`IN_FLIGHT_MIN`]..=[`IN_FLIGHT_MAX`]. A frame past it
/// yields, since its acks show a queue. No round trip known yet: the least.
pub fn in_flight_cap(fps: u32, least_ms: Option<u64>) -> usize {
    let Some(least) = least_ms.filter(|&ms| ms > 0) else {
        return IN_FLIGHT_MIN;
    };
    if fps == 0 {
        return IN_FLIGHT_MIN;
    }
    let frames = (u64::from(fps) * (least + ACK_MARGIN_MS)).div_ceil(1000) as usize;
    frames.clamp(IN_FLIGHT_MIN, IN_FLIGHT_MAX)
}

/// Whether the camera's link summary counts as trouble (`cameraLinkTrouble` on the page): most of
/// its viewers' links dropped for or behind (as a share's), or most of them reported loss while
/// the relay says so of at least one. Reports alone never count (a share's do from two viewers
/// on, the app's `reports_step_down`): a viewer reports the gap a drop left up to 2 s after the
/// relay counted the drop, and the relay keeps that report for 2 s more, so one drop walked a
/// camera down to its pause; and a lone lost frame is a keyframe's to repair.
pub fn link_trouble(viewers: u32, reporters: u32, dropped: u32, behind: u32) -> bool {
    let said = dropped.max(behind);
    viewers > 0 && said > 0 && 2 * u64::from(said.max(reporters)) > u64::from(viewers)
}

/// Whether the next frame is a keyframe (`cameraWantsKey` on the page): the first since the
/// encoder opened (`since_key_ms` None), a viewer asked (spaced [`KEY_SPACING_MS`] from the last
/// forced one; None: none forced yet), or the [`KEY_NET_MS`] net is due.
pub fn wants_key(asked: bool, since_key_ms: Option<u64>, since_forced_ms: Option<u64>) -> bool {
    if since_key_ms.is_none_or(|ms| ms >= KEY_NET_MS) {
        return true;
    }
    asked && since_forced_ms.is_none_or(|ms| ms >= KEY_SPACING_MS)
}

/// The cameras a viewer asks for (`WatchCameras`): of the tiles on screen, in their order, those
/// of others whose camera is on, each once, at most [`CAMERAS_WATCHED_MAX`]. Off-screen tiles are
/// not in it, so they cost nothing (`camerasToWatch` on the page).
pub fn cameras_to_watch(on_screen: &[u32], cameras_on: impl Fn(u32) -> bool, own: u32) -> Vec<u32> {
    let mut out = Vec::new();
    for &id in on_screen {
        if out.len() >= CAMERAS_WATCHED_MAX {
            break;
        }
        if id != own && cameras_on(id) && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Floors a viewer keeps at most, over every sender and stream: past it those of the sender with
/// the most start over. A sender's stream ids are its own to make up, so one that makes up many
/// loses its own floors, not the others'; a floor lost only narrows less
/// (`CAMERA_SHOWN_FLOORS_MAX` on the page).
pub const SHOWN_FLOORS_MAX: usize = 1024;

/// What a camera viewer has shown of each sender (cam-e2e-review E2, narrowed, not closed): per
/// sender and stream, the highest camera frame id it handed to a tile, kept by the view, not the
/// tile, until the room is left ([`ShownFloors::forget`]). A tile made later (scrolled back, the
/// page shown again, the camera started again) opens with its sender's floors
/// ([`ShownFloors::floor_of`]) and drops every frame at or below them, so a relay replaying a run
/// this viewer already showed puts none of it on screen. A restarted sender always shows: its
/// frame ids start over only with a new stream id (each connection's media key ring draws a
/// random nonce prefix of its own; the desktop's counter is process-wide, the browser's per
/// connection), never under a stream a floor names. Frames sealed while this viewer had no tile
/// are new to it, and an older keyframe inside one tile's life is its assembler's (the 1.16
/// review's E4): closing those needs a signed "now" (protocol 29). `ShownFloors` on the page.
#[derive(Debug, Default)]
pub struct ShownFloors {
    /// By sender, by stream: the highest frame id handed to a tile.
    highest: HashMap<u32, HashMap<u32, u32>>,
}

impl ShownFloors {
    /// A frame (`frame_id`) of `sender`'s `stream` went to its tile, opened.
    pub fn handed(&mut self, sender: u32, stream: u32, frame_id: u32) {
        let known = self
            .highest
            .get(&sender)
            .is_some_and(|streams| streams.contains_key(&stream));
        if !known && self.highest.values().map(HashMap::len).sum::<usize>() >= SHOWN_FLOORS_MAX {
            let most = self.highest.iter().max_by_key(|(_, streams)| streams.len());
            if let Some(most) = most.map(|(&sender, _)| sender) {
                self.highest.remove(&most);
            }
        }
        let streams = self.highest.entry(sender).or_default();
        let floor = streams.entry(stream).or_insert(frame_id);
        *floor = (*floor).max(frame_id);
    }

    /// The floors a new tile of `sender`'s camera opens with.
    pub fn floor_of(&self, sender: u32) -> TileFloor {
        TileFloor(
            self.highest
                .get(&sender)
                .into_iter()
                .flatten()
                .map(|(&stream, &id)| (stream, id))
                .collect(),
        )
    }

    /// The room was left: what was shown in it counts for nothing in the next.
    pub fn forget(&mut self) {
        self.highest.clear();
    }
}

/// A tile's floors, as its view had them when it opened: per stream, the frame id at or below
/// which a frame is one this viewer already showed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TileFloor(Vec<(u32, u32)>);

impl TileFloor {
    /// Whether frame `frame_id` of `stream` is at or below the floor: shown already, dropped.
    pub fn replayed(&self, stream: u32, frame_id: u32) -> bool {
        self.0.iter().any(|&(s, id)| s == stream && frame_id <= id)
    }
}
