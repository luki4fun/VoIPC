//! Which video stream a fragment belongs to, and which of its frames: its sender and its kind
//! (a share, 0x13/0x14, or a camera, 0x16/0x17), read from the cleartext header only. A
//! viewer gets one share and up to `[media] cameras_watched` cameras over one link, each
//! stream with its own frame counter, so whatever the relay keeps per frame or per stream
//! (a viewer's frames in flight, its admissions, its writer's open streams, the drop counts)
//! keys by these and never by a frame id alone.

use voipc_protocol::types::SessionId;
use voipc_protocol::video::VIDEO_HEADER_SIZE;

/// A sender's kind of video stream.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Kind {
    /// Its screen share: 0x13 delta, 0x14 keyframe.
    Share,
    /// Its camera (protocol 28): 0x16 delta, 0x17 keyframe.
    Camera,
}

impl Kind {
    /// The kind of a video fragment's type byte; none for anything else (share sound
    /// included).
    pub fn of_type(byte: u8) -> Option<Kind> {
        match byte {
            0x13 | 0x14 => Some(Kind::Share),
            0x16 | 0x17 => Some(Kind::Camera),
            _ => None,
        }
    }
}

/// One sender's stream of one kind.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Stream {
    pub sender: SessionId,
    pub kind: Kind,
}

impl Stream {
    pub fn share(sender: SessionId) -> Self {
        Stream {
            sender,
            kind: Kind::Share,
        }
    }

    pub fn camera(sender: SessionId) -> Self {
        Stream {
            sender,
            kind: Kind::Camera,
        }
    }

    /// The stream of a video fragment (header bytes 0..5); the caller checked its length.
    /// A type that is not a camera's counts as the share's: only video reaches here.
    pub fn of(packet: &[u8]) -> Self {
        Stream {
            sender: u32::from_be_bytes([packet[1], packet[2], packet[3], packet[4]]),
            kind: Kind::of_type(packet[0]).unwrap_or(Kind::Share),
        }
    }

    pub fn is_camera(self) -> bool {
        self.kind == Kind::Camera
    }
}

/// A bare session is its share, as the relay counted before cameras.
impl From<SessionId> for Stream {
    fn from(sender: SessionId) -> Self {
        Stream::share(sender)
    }
}

/// One frame of one stream.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FrameKey {
    pub stream: Stream,
    pub id: u32,
}

impl FrameKey {
    /// The frame of a video fragment (header bytes 0..9); none if it is too short to have
    /// a video header.
    pub fn of(packet: &[u8]) -> Option<Self> {
        (packet.len() >= VIDEO_HEADER_SIZE).then(|| FrameKey {
            stream: Stream::of(packet),
            id: u32::from_be_bytes([packet[5], packet[6], packet[7], packet[8]]),
        })
    }
}

/// A frame of a share from session 0 (tests that name frames by number alone).
#[cfg(test)]
impl From<u32> for FrameKey {
    fn from(id: u32) -> Self {
        FrameKey {
            stream: Stream::share(0),
            id,
        }
    }
}

#[cfg(test)]
mod tests;
