//! A screen share's media on the wire: its video and sound packets, how a frame is cut into
//! them, and how a viewer puts them back together in frame order (`FrameAssembler`, a bounded
//! reorder window on a local clock, which the desktop viewer and the browser's wasm both run;
//! `voipc-share` holds the rest of the frame path but does not build for wasm).

use crate::error::ProtocolError;

/// Video packet types (0x10-0x1F range, separate from voice 0x01-0x05).
///
/// Each kind of stream has its own types, so its frames are their own nonce domain (the type
/// byte is in the nonce and the AAD, `voipc_crypto::media_keys`) and never mix with another's:
/// the share 0x13/0x14 (and its sound 0x15), the camera 0x16/0x17 (protocol 28).
///
/// **0x18-0x1B are reserved** (protocol 28) for droppable frames, one type per stream kind:
/// frames no later frame refers to (a temporal layer), which a relay thinning a stream for a
/// slow viewer may drop whole, by their type alone, without breaking the picture. Reserved
/// means nothing else takes them; nothing sends them, a relay drops them as it drops every
/// type it does not carry (`voipc-server` `media.rs`), and `from_byte` refuses them. The
/// protocol that gives them meaning (the relay passing them on, a viewer reading them) is
/// a bump of its own; the relay will then see which frames are droppable
/// (`docs/THREAT-MODEL.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoPacketType {
    /// Fragment of a delta frame.
    VideoFragment = 0x10,
    /// Fragment of a keyframe (IDR).
    VideoKeyframeFragment = 0x11,
    /// Screen share audio (Opus-encoded desktop audio).
    ScreenShareAudio = 0x12,
    /// AES-256-GCM encrypted delta frame fragment.
    EncryptedVideoFragment = 0x13,
    /// AES-256-GCM encrypted keyframe fragment.
    EncryptedVideoKeyframeFragment = 0x14,
    /// AES-256-GCM encrypted screen share audio.
    EncryptedScreenShareAudio = 0x15,
    /// AES-256-GCM encrypted camera delta frame fragment (protocol 28): the share's 0x13
    /// header and fragment rules, its own frame counter.
    EncryptedCameraFragment = 0x16,
    /// AES-256-GCM encrypted camera keyframe fragment (protocol 28), as 0x14.
    EncryptedCameraKeyframeFragment = 0x17,
}

impl VideoPacketType {
    pub fn from_byte(b: u8) -> Result<Self, ProtocolError> {
        match b {
            0x10 => Ok(Self::VideoFragment),
            0x11 => Ok(Self::VideoKeyframeFragment),
            0x12 => Ok(Self::ScreenShareAudio),
            0x13 => Ok(Self::EncryptedVideoFragment),
            0x14 => Ok(Self::EncryptedVideoKeyframeFragment),
            0x15 => Ok(Self::EncryptedScreenShareAudio),
            0x16 => Ok(Self::EncryptedCameraFragment),
            0x17 => Ok(Self::EncryptedCameraKeyframeFragment),
            other => Err(ProtocolError::UnknownPacketType(other)),
        }
    }

    pub fn is_keyframe(self) -> bool {
        matches!(
            self,
            Self::VideoKeyframeFragment
                | Self::EncryptedVideoKeyframeFragment
                | Self::EncryptedCameraKeyframeFragment
        )
    }

    pub fn is_encrypted(self) -> bool {
        matches!(
            self,
            Self::EncryptedVideoFragment
                | Self::EncryptedVideoKeyframeFragment
                | Self::EncryptedScreenShareAudio
                | Self::EncryptedCameraFragment
                | Self::EncryptedCameraKeyframeFragment
        )
    }
}

/// Header size: 1 (type) + 4 (session_id) + 4 (frame_id)
///            + 1 (fragment_index) + 1 (fragment_count) + 4 (timestamp) = 15 bytes.
pub const VIDEO_HEADER_SIZE: usize = 15;

/// Encrypted header: standard header + 2 (key_id) + 4 (stream_id) = 21 bytes.
pub const ENCRYPTED_VIDEO_HEADER_SIZE: usize = 21;

/// Maximum total video packet size. Fragments travel on QUIC streams, but
/// keeping them at 1280 bytes bounds per-fragment loss and matches the
/// assembler's 255-fragment ceiling (~316 KB per frame).
pub const MAX_VIDEO_PACKET_SIZE: usize = 1280;

/// Maximum payload per unencrypted video fragment.
pub const MAX_VIDEO_PAYLOAD_SIZE: usize = MAX_VIDEO_PACKET_SIZE - VIDEO_HEADER_SIZE;

/// Maximum payload per encrypted video fragment.
/// Accounts for encrypted header (21 bytes) + AES-256-GCM tag (16 bytes) appended to payload.
pub const MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE: usize =
    MAX_VIDEO_PACKET_SIZE - ENCRYPTED_VIDEO_HEADER_SIZE - 16;

/// Maximum fragments per frame (u8 max).
pub const MAX_FRAGMENTS_PER_FRAME: usize = 255;

/// A single video packet (fragment).
///
/// Wire format:
/// ```text
/// [type: u8] [session_id: u32 BE] [frame_id: u32 BE]
/// [fragment_index: u8] [fragment_count: u8] [timestamp: u32 BE] [payload: variable]
///
/// Encrypted types carry [key_id: u16 BE] [stream_id: u32 BE] before the payload.
/// ```
#[derive(Debug, Clone)]
pub struct VideoPacket {
    pub packet_type: VideoPacketType,
    pub session_id: u32,
    pub frame_id: u32,
    pub fragment_index: u8,
    pub fragment_count: u8,
    pub timestamp: u32,
    pub payload: Vec<u8>,
    /// Media encryption key ID (only used for encrypted packet types).
    pub key_id: u16,
    /// The sender's own nonce prefix, chosen by the sender and never by the
    /// server (only used for encrypted types). See `VoicePacket::stream_id`.
    pub stream_id: u32,
}

impl VideoPacket {
    /// Create a video fragment packet.
    pub fn fragment(
        is_keyframe: bool,
        session_id: u32,
        frame_id: u32,
        fragment_index: u8,
        fragment_count: u8,
        timestamp: u32,
        payload: Vec<u8>,
    ) -> Self {
        Self {
            packet_type: if is_keyframe {
                VideoPacketType::VideoKeyframeFragment
            } else {
                VideoPacketType::VideoFragment
            },
            session_id,
            frame_id,
            fragment_index,
            fragment_count,
            timestamp,
            payload,
            key_id: 0,
            stream_id: 0,
        }
    }

    /// Create an encrypted video fragment packet.
    #[allow(clippy::too_many_arguments)]
    pub fn encrypted_fragment(
        is_keyframe: bool,
        session_id: u32,
        frame_id: u32,
        fragment_index: u8,
        fragment_count: u8,
        timestamp: u32,
        key_id: u16,
        stream_id: u32,
        encrypted_payload: Vec<u8>,
    ) -> Self {
        Self {
            packet_type: if is_keyframe {
                VideoPacketType::EncryptedVideoKeyframeFragment
            } else {
                VideoPacketType::EncryptedVideoFragment
            },
            session_id,
            frame_id,
            fragment_index,
            fragment_count,
            timestamp,
            payload: encrypted_payload,
            key_id,
            stream_id,
        }
    }

    /// Serialize to bytes for transmission.
    pub fn to_bytes(&self) -> Vec<u8> {
        if self.packet_type.is_encrypted() {
            let mut buf = Vec::with_capacity(ENCRYPTED_VIDEO_HEADER_SIZE + self.payload.len());
            buf.push(self.packet_type as u8);
            buf.extend_from_slice(&self.session_id.to_be_bytes());
            buf.extend_from_slice(&self.frame_id.to_be_bytes());
            buf.push(self.fragment_index);
            buf.push(self.fragment_count);
            buf.extend_from_slice(&self.timestamp.to_be_bytes());
            buf.extend_from_slice(&self.key_id.to_be_bytes());
            buf.extend_from_slice(&self.stream_id.to_be_bytes());
            buf.extend_from_slice(&self.payload);
            buf
        } else {
            let mut buf = Vec::with_capacity(VIDEO_HEADER_SIZE + self.payload.len());
            buf.push(self.packet_type as u8);
            buf.extend_from_slice(&self.session_id.to_be_bytes());
            buf.extend_from_slice(&self.frame_id.to_be_bytes());
            buf.push(self.fragment_index);
            buf.push(self.fragment_count);
            buf.extend_from_slice(&self.timestamp.to_be_bytes());
            buf.extend_from_slice(&self.payload);
            buf
        }
    }

    /// Deserialize from raw bytes.
    pub fn from_bytes(data: &[u8]) -> Result<Self, ProtocolError> {
        if data.len() < VIDEO_HEADER_SIZE {
            return Err(ProtocolError::PacketTooShort {
                expected: VIDEO_HEADER_SIZE,
                got: data.len(),
            });
        }

        let packet_type = VideoPacketType::from_byte(data[0])?;
        let session_id = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
        let frame_id = u32::from_be_bytes([data[5], data[6], data[7], data[8]]);
        let fragment_index = data[9];
        let fragment_count = data[10];
        let timestamp = u32::from_be_bytes([data[11], data[12], data[13], data[14]]);

        // Reject packets where fragment_index >= fragment_count
        if fragment_count > 0 && fragment_index >= fragment_count {
            return Err(ProtocolError::InvalidFragmentIndex {
                index: fragment_index,
                count: fragment_count,
            });
        }

        if packet_type.is_encrypted() {
            if data.len() < ENCRYPTED_VIDEO_HEADER_SIZE {
                return Err(ProtocolError::PacketTooShort {
                    expected: ENCRYPTED_VIDEO_HEADER_SIZE,
                    got: data.len(),
                });
            }
            let key_id = u16::from_be_bytes([data[15], data[16]]);
            let stream_id = u32::from_be_bytes([data[17], data[18], data[19], data[20]]);
            let payload = data[ENCRYPTED_VIDEO_HEADER_SIZE..].to_vec();
            Ok(Self {
                packet_type,
                session_id,
                frame_id,
                fragment_index,
                fragment_count,
                timestamp,
                payload,
                key_id,
                stream_id,
            })
        } else {
            let payload = data[VIDEO_HEADER_SIZE..].to_vec();
            Ok(Self {
                packet_type,
                session_id,
                frame_id,
                fragment_index,
                fragment_count,
                timestamp,
                payload,
                key_id: 0,
                stream_id: 0,
            })
        }
    }
}

/// Fragment an encoded video frame into multiple video packets.
///
/// Use `MAX_VIDEO_PAYLOAD_SIZE` for unencrypted packets or
/// `MAX_ENCRYPTED_VIDEO_PAYLOAD_SIZE` when encryption will be applied
/// (to leave room for the GCM tag and key_id header).
pub fn fragment_frame(
    encoded_data: &[u8],
    is_keyframe: bool,
    session_id: u32,
    frame_id: u32,
    timestamp: u32,
    max_payload: usize,
) -> Vec<VideoPacket> {
    let chunks: Vec<&[u8]> = encoded_data.chunks(max_payload).collect();
    if chunks.len() > MAX_FRAGMENTS_PER_FRAME {
        tracing::warn!(
            frame_id,
            total_chunks = chunks.len(),
            max = MAX_FRAGMENTS_PER_FRAME,
            "frame exceeds max fragments, truncating"
        );
    }
    let fragment_count = chunks.len().min(MAX_FRAGMENTS_PER_FRAME) as u8;

    chunks
        .into_iter()
        .enumerate()
        .take(MAX_FRAGMENTS_PER_FRAME)
        .map(|(i, chunk)| {
            VideoPacket::fragment(
                is_keyframe,
                session_id,
                frame_id,
                i as u8,
                fragment_count,
                timestamp,
                chunk.to_vec(),
            )
        })
        .collect()
}

/// What a video frame belongs to besides its sender: one sender's frames of one kind are one
/// sequence of frame ids. A camera has its own packet types and its own kind (protocol 28), so
/// its frames never mix with the share's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamKind {
    Screen,
    Camera,
}

impl VideoPacketType {
    /// The kind of frame a fragment type carries; `None` for share audio.
    pub fn stream_kind(self) -> Option<StreamKind> {
        match self {
            Self::VideoFragment
            | Self::VideoKeyframeFragment
            | Self::EncryptedVideoFragment
            | Self::EncryptedVideoKeyframeFragment => Some(StreamKind::Screen),
            Self::EncryptedCameraFragment | Self::EncryptedCameraKeyframeFragment => {
                Some(StreamKind::Camera)
            }
            Self::ScreenShareAudio | Self::EncryptedScreenShareAudio => None,
        }
    }
}

/// A whole frame out of the assembler, in frame id order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledFrame {
    pub data: Vec<u8>,
    pub is_keyframe: bool,
    /// The sender's timestamp: a hint only, not authenticated (THREAT-MODEL).
    pub timestamp: u32,
    /// Frames before this one were given up (lost, or later than the reorder wait): the
    /// decoder's reference chain is broken here unless this is a keyframe.
    pub gap_before: bool,
}

/// How long a missing frame is waited for when a later one is whole, before it counts as
/// lost: twice the longest lateness seen lately, within these bounds. QUIC delivers every
/// frame stream, but not in order: a WebTransport endpoint hands streams over as their headers
/// are read, and a stream whose first packet is lost comes after the ones behind it (one
/// resend, about a round trip).
pub const REORDER_WAIT_MIN_MS: u64 = 150;
pub const REORDER_WAIT_MAX_MS: u64 = 400;
/// Lateness samples the wait follows.
const LATENESS_SAMPLES: usize = 16;
/// Frames held at once, whole or in part (2 s at 30 fps), and their bytes. Past either, the
/// oldest missing frame is given up at once.
pub const MAX_HELD_FRAMES: usize = 64;
pub const MAX_HELD_BYTES: usize = 4 << 20;
/// A frame this far behind the next one expected, or less, is late or a replay: dropped.
const LATE_WINDOW: u32 = 1000;

/// A frame being put together, or whole and waiting for the ones before it.
struct Held {
    frame_id: u32,
    fragments: Vec<Option<Vec<u8>>>,
    received: usize,
    bytes: usize,
    is_keyframe: bool,
    timestamp: u32,
    /// When its last fragment came (ms, the caller's clock).
    last_at: u64,
}

impl Held {
    fn whole(&self) -> bool {
        self.received == self.fragments.len()
    }

    fn take(self, gap_before: bool) -> AssembledFrame {
        let mut data = Vec::with_capacity(self.bytes);
        for part in self.fragments.into_iter().flatten() {
            data.extend_from_slice(&part);
        }
        AssembledFrame {
            data,
            is_keyframe: self.is_keyframe,
            timestamp: self.timestamp,
            gap_before,
        }
    }
}

/// Reassembles one sender's frames of one kind from their opened fragments, and gives them back
/// whole and in frame id order. Fragments of several frames may arrive interleaved and frames
/// out of order: a frame that is whole while one before it is missing waits for it, up to the
/// reorder wait after the missing one last made progress; then the missing one is given up and
/// the next frame carries `gap_before`. A keyframe never waits: the frames before it are not
/// needed. Nothing is given back before the first keyframe. The assembler belongs to the sender
/// and kind of the first fragment it takes; a fragment of another starts it over.
///
/// Feed it opened fragments only: their frame id is bound into the nonce, so only the sender
/// can make a frame for the window. Anyone on the way can replay one, though: a frame up to
/// `LATE_WINDOW` behind the next one is dropped, an older one counts as ahead, and an old
/// keyframe is given back at once (THREAT-MODEL, the relay about shares). `fragment_count` and
/// `timestamp` are not authenticated. What they make the assembler hold is bounded here
/// (`MAX_HELD_FRAMES`, `MAX_HELD_BYTES`), but a lowered count makes the fragments that came
/// first a whole frame, cut short (THREAT-MODEL).
pub struct FrameAssembler {
    sequence: Option<(u32, StreamKind)>,
    /// The frame id expected next, once the first keyframe was given back.
    next: Option<u32>,
    held: Vec<Held>,
    held_bytes: usize,
    /// Since when a whole frame waits for a missing one before it.
    waiting_since: Option<u64>,
    /// A frame was given up with nothing whole behind it yet: the next one given back says so.
    gap_pending: bool,
    lateness: [u64; LATENESS_SAMPLES],
    lateness_at: usize,
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self {
            sequence: None,
            next: None,
            held: Vec::new(),
            held_bytes: 0,
            waiting_since: None,
            gap_pending: false,
            lateness: [0; LATENESS_SAMPLES],
            lateness_at: 0,
        }
    }

    /// One opened fragment, arrived at `now_ms` (any monotonic millisecond clock, the same for
    /// every call). Gives back the frames it made whole and in order: usually none or one,
    /// several when it filled a gap.
    pub fn add_fragment(&mut self, packet: &VideoPacket, now_ms: u64) -> Vec<AssembledFrame> {
        let Some(kind) = packet.packet_type.stream_kind() else {
            return Vec::new();
        };
        // Reject zero-fragment packets: they'd produce empty frames
        if packet.fragment_count == 0 {
            return Vec::new();
        }
        if self.sequence != Some((packet.session_id, kind)) {
            self.reset();
            self.sequence = Some((packet.session_id, kind));
        }
        let frame_id = packet.frame_id;
        // A frame at or within 1000 behind the next one expected comes too late, or twice:
        // from the relay and an edge across a switch between them, or replayed by an edge.
        // Its id is the sharer's nonce counter, which never goes back, so nothing the sharer
        // sends in order is lost here.
        if let Some(next) = self.next {
            if next.wrapping_sub(frame_id).wrapping_sub(1) < LATE_WINDOW {
                return Vec::new();
            }
        }
        let i = match self.held.iter().position(|h| h.frame_id == frame_id) {
            Some(i) => i,
            None => {
                self.held.push(Held {
                    frame_id,
                    fragments: vec![None; packet.fragment_count as usize],
                    received: 0,
                    bytes: 0,
                    is_keyframe: false,
                    timestamp: packet.timestamp,
                    last_at: now_ms,
                });
                self.held.len() - 1
            }
        };
        let h = &mut self.held[i];
        let idx = packet.fragment_index as usize;
        if idx >= h.fragments.len() || h.whole() {
            return Vec::new();
        }
        if h.fragments[idx].is_none() {
            h.received += 1;
            h.bytes += packet.payload.len();
            self.held_bytes += packet.payload.len();
            h.fragments[idx] = Some(packet.payload.clone());
        }
        h.last_at = now_ms;
        // A keyframe if any fragment says so
        h.is_keyframe |= packet.packet_type.is_keyframe();
        let mut out = Vec::new();
        if self.held[i].whole() {
            if self.held[i].is_keyframe {
                // Nothing before a keyframe is needed: give it back now
                self.skip_to(frame_id);
            } else if self.next == Some(frame_id) {
                if let Some(since) = self.waiting_since {
                    // It came late, behind a whole frame: the wait follows such lateness
                    self.lateness[self.lateness_at] = now_ms.saturating_sub(since);
                    self.lateness_at = (self.lateness_at + 1) % LATENESS_SAMPLES;
                }
            }
        }
        self.release(now_ms, &mut out);
        // Bounded: the oldest missing frame goes first
        while self.held.len() > MAX_HELD_FRAMES || self.held_bytes > MAX_HELD_BYTES {
            self.give_up();
            self.release(now_ms, &mut out);
        }
        out
    }

    /// The frames whose missing predecessors waited past the reorder wait by `now_ms`, given
    /// up. Call it at `deadline()`: no fragment may come to do it.
    pub fn poll(&mut self, now_ms: u64) -> Vec<AssembledFrame> {
        let mut out = Vec::new();
        while self.deadline().is_some_and(|at| at <= now_ms) {
            self.give_up();
            self.release(now_ms, &mut out);
        }
        out
    }

    /// When a whole frame stops waiting for a missing one before it (`poll` then).
    pub fn deadline(&self) -> Option<u64> {
        let since = self.waiting_since?;
        let next = self.next?;
        let progress = self
            .held
            .iter()
            .find(|h| h.frame_id == next)
            .map_or(since, |h| h.last_at.max(since));
        Some(progress + self.reorder_wait())
    }

    /// The reorder wait now: twice the longest lateness of the last few late frames.
    pub fn reorder_wait(&self) -> u64 {
        let longest = self.lateness.iter().copied().max().unwrap_or(0);
        (2 * longest).clamp(REORDER_WAIT_MIN_MS, REORDER_WAIT_MAX_MS)
    }

    /// Whether a keyframe was given back since the start (no frame is before one).
    pub fn has_keyframe(&self) -> bool {
        self.next.is_some()
    }

    /// The sender whose frames these are, once a fragment came.
    pub fn sender(&self) -> Option<u32> {
        self.sequence.map(|(sender, _)| sender)
    }

    /// Start over (e.g., when switching what we're watching): wait for a keyframe again.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Give up every frame before `frame_id` (a keyframe that is whole), which is next now.
    fn skip_to(&mut self, frame_id: u32) {
        let Some(next) = self.next else {
            // The first keyframe: what came before it is not shown, and nothing is lost yet
            self.drop_before(frame_id);
            self.next = Some(frame_id);
            return;
        };
        if next != frame_id {
            self.drop_before(frame_id);
            self.next = Some(frame_id);
            self.gap_pending = true;
        }
    }

    /// Frames before `frame_id`, relative to the next one expected (or the newest held, before
    /// the first keyframe), dropped.
    fn drop_before(&mut self, frame_id: u32) {
        let base = self.next.unwrap_or(frame_id.wrapping_sub(LATE_WINDOW));
        let ahead = frame_id.wrapping_sub(base);
        let mut bytes = 0;
        self.held.retain(|h| {
            let keep = h.frame_id.wrapping_sub(base) >= ahead;
            if !keep {
                bytes += h.bytes;
            }
            keep
        });
        self.held_bytes -= bytes;
    }

    /// Give back the next frame and every whole one after it, in order; note when a whole frame
    /// is left waiting for a missing one.
    fn release(&mut self, now_ms: u64, out: &mut Vec<AssembledFrame>) {
        while let Some(next) = self.next {
            let Some(i) = self
                .held
                .iter()
                .position(|h| h.frame_id == next && h.whole())
            else {
                break;
            };
            let h = self.held.swap_remove(i);
            self.held_bytes -= h.bytes;
            out.push(h.take(std::mem::take(&mut self.gap_pending)));
            self.next = Some(next.wrapping_add(1));
            self.waiting_since = None;
        }
        let blocked = self.next.is_some() && self.held.iter().any(Held::whole);
        if !blocked {
            self.waiting_since = None;
        } else if self.waiting_since.is_none() {
            self.waiting_since = Some(now_ms);
        }
    }

    /// The oldest missing frame is lost: the next one expected becomes the first frame held
    /// after it (a whole one if any), and the frame given back next carries the gap.
    fn give_up(&mut self) {
        let Some(next) = self.next else {
            // Before the first keyframe: the frame that made no progress longest goes
            let stalest = (0..self.held.len()).min_by_key(|&i| self.held[i].last_at);
            if let Some(i) = stalest {
                let h = self.held.swap_remove(i);
                self.held_bytes -= h.bytes;
            }
            return;
        };
        let after = |h: &Held| h.frame_id.wrapping_sub(next);
        let target = self
            .held
            .iter()
            .filter(|h| h.whole())
            .map(after)
            .min()
            .or_else(|| {
                // Nothing whole: the oldest held frame after the missing one, or past it
                self.held.iter().map(after).filter(|&d| d > 0).min()
            })
            .unwrap_or(1);
        self.drop_before(next.wrapping_add(target));
        self.next = Some(next.wrapping_add(target));
        self.gap_pending = true;
        self.waiting_since = None;
    }
}

// ── Per-frame streams ────────────────────────────────────────────────────

/// Largest `[u16 len][packet]` record on a per-frame stream.
pub const MAX_STREAM_RECORD_SIZE: usize = 1500;
/// And the smallest: a record carries a video packet, so one shorter than its
/// header is not one, and a stream of them costs a parse and an allocation
/// per handful of bytes (S-043).
pub const MIN_STREAM_RECORD_SIZE: usize = VIDEO_HEADER_SIZE;

/// Splits a per-frame stream (`[u16 BE len][packet]`, repeated) into its
/// packets; stops at the first short, oversized or truncated record.
pub fn stream_records(data: &[u8]) -> Vec<&[u8]> {
    let mut records = Vec::new();
    let mut off = 0;
    while off + 2 <= data.len() {
        let len = u16::from_be_bytes([data[off], data[off + 1]]) as usize;
        off += 2;
        if !(MIN_STREAM_RECORD_SIZE..=MAX_STREAM_RECORD_SIZE).contains(&len)
            || off + len > data.len()
        {
            break;
        }
        records.push(&data[off..off + len]);
        off += len;
    }
    records
}

/// Incremental version of [`stream_records`]: fragments are handed on as soon
/// as they arrive instead of after the whole frame stream, so neither the
/// server nor a viewer holds a frame for the time it takes to transmit it.
#[derive(Default)]
pub struct RecordReader {
    buf: Vec<u8>,
    broken: bool,
}

impl RecordReader {
    /// Feed the bytes just read and get every record completed by them. A
    /// short or oversized length prefix breaks the reader: the record
    /// boundaries are lost, so nothing more comes out of it.
    pub fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        let mut records = Vec::new();
        if self.broken {
            return records;
        }
        self.buf.extend_from_slice(data);
        let mut off = 0;
        while self.buf.len() - off >= 2 {
            let len = u16::from_be_bytes([self.buf[off], self.buf[off + 1]]) as usize;
            if !(MIN_STREAM_RECORD_SIZE..=MAX_STREAM_RECORD_SIZE).contains(&len) {
                self.broken = true;
                self.buf.clear();
                return records;
            }
            if self.buf.len() - off < 2 + len {
                break; // the rest of this record is still in flight
            }
            records.push(self.buf[off + 2..off + 2 + len].to_vec());
            off += 2 + len;
        }
        // Once per push: draining per record moved the rest of the buffer
        // each time, quadratic in the records one read carries (S-043)
        self.buf.drain(..off);
        records
    }

    /// Whether a malformed length prefix ended this stream's records.
    pub fn is_broken(&self) -> bool {
        self.broken
    }
}

/// Where a video fragment goes: a new per-frame stream or the current one,
/// and whether that stream is complete after it.
#[derive(Debug, PartialEq, Eq)]
pub struct Placement {
    pub new_frame: bool,
    pub last: bool,
}

/// Groups video fragments into per-frame QUIC streams by `frame_id`, reading
/// only `frame_id` (bytes 5..9) and `fragment_count` (byte 10) of the header.
/// A frame's stream is complete once `fragment_count` fragments were placed,
/// or as soon as a different `frame_id` shows up. Used by the server bridge
/// and the native sharer alike.
#[derive(Default)]
pub struct FrameGrouper {
    /// (frame_id, fragments placed) of the open stream.
    current: Option<(u32, u8)>,
}

impl FrameGrouper {
    /// `None` for packets too short to carry a video header (dropped).
    pub fn place(&mut self, packet: &[u8]) -> Option<Placement> {
        if packet.len() < VIDEO_HEADER_SIZE {
            return None;
        }
        let frame_id = u32::from_be_bytes([packet[5], packet[6], packet[7], packet[8]]);
        let count = packet[10];
        let (new_frame, placed) = match self.current {
            Some((id, placed)) if id == frame_id => (false, placed.saturating_add(1)),
            _ => (true, 1),
        };
        let last = count != 0 && placed >= count;
        self.current = if last { None } else { Some((frame_id, placed)) };
        Some(Placement { new_frame, last })
    }
}

// ── Screen share audio packet ────────────────────────────────────────────

/// Header size: 1 (type) + 4 (session_id) + 4 (sequence) + 4 (timestamp) = 13 bytes.
pub const SCREEN_AUDIO_HEADER_SIZE: usize = 13;

/// Encrypted screen audio header: standard + 2 (key_id) + 4 (stream_id) = 19 bytes.
pub const ENCRYPTED_SCREEN_AUDIO_HEADER_SIZE: usize = 19;

/// A screen share audio packet.
///
/// Carries Opus-encoded desktop audio from the screen sharer to viewers.
/// Routed by the server like video packets (only to viewers, not the whole channel).
///
/// Wire format:
/// ```text
/// [0x12: u8] [session_id: u32 BE] [sequence: u32 BE] [timestamp: u32 BE] [opus_data: variable]
///
/// Encrypted (0x15) carries [key_id: u16 BE] [stream_id: u32 BE] before the payload.
/// ```
#[derive(Debug, Clone)]
pub struct ScreenShareAudioPacket {
    pub session_id: u32,
    /// Monotonic sequence number for ordering / loss detection.
    pub sequence: u32,
    /// Milliseconds since screen share started (same clock domain as video timestamps).
    pub timestamp: u32,
    pub opus_data: Vec<u8>,
    /// Whether this packet is encrypted (type 0x15).
    pub encrypted: bool,
    /// Media encryption key ID (only used when encrypted).
    pub key_id: u16,
    /// The sender's own nonce prefix (only used when encrypted).
    /// See `VoicePacket::stream_id`.
    pub stream_id: u32,
}

impl ScreenShareAudioPacket {
    pub fn new(session_id: u32, sequence: u32, timestamp: u32, opus_data: Vec<u8>) -> Self {
        Self {
            session_id,
            sequence,
            timestamp,
            opus_data,
            encrypted: false,
            key_id: 0,
            stream_id: 0,
        }
    }

    pub fn new_encrypted(
        session_id: u32,
        sequence: u32,
        timestamp: u32,
        key_id: u16,
        stream_id: u32,
        encrypted_data: Vec<u8>,
    ) -> Self {
        Self {
            session_id,
            sequence,
            timestamp,
            opus_data: encrypted_data,
            encrypted: true,
            key_id,
            stream_id,
        }
    }

    /// Serialize to bytes for transmission.
    pub fn to_bytes(&self) -> Vec<u8> {
        if self.encrypted {
            let mut buf =
                Vec::with_capacity(ENCRYPTED_SCREEN_AUDIO_HEADER_SIZE + self.opus_data.len());
            buf.push(VideoPacketType::EncryptedScreenShareAudio as u8);
            buf.extend_from_slice(&self.session_id.to_be_bytes());
            buf.extend_from_slice(&self.sequence.to_be_bytes());
            buf.extend_from_slice(&self.timestamp.to_be_bytes());
            buf.extend_from_slice(&self.key_id.to_be_bytes());
            buf.extend_from_slice(&self.stream_id.to_be_bytes());
            buf.extend_from_slice(&self.opus_data);
            buf
        } else {
            let mut buf = Vec::with_capacity(SCREEN_AUDIO_HEADER_SIZE + self.opus_data.len());
            buf.push(VideoPacketType::ScreenShareAudio as u8);
            buf.extend_from_slice(&self.session_id.to_be_bytes());
            buf.extend_from_slice(&self.sequence.to_be_bytes());
            buf.extend_from_slice(&self.timestamp.to_be_bytes());
            buf.extend_from_slice(&self.opus_data);
            buf
        }
    }

    /// Deserialize from raw bytes.
    pub fn from_bytes(data: &[u8]) -> Result<Self, ProtocolError> {
        if data.len() < SCREEN_AUDIO_HEADER_SIZE {
            return Err(ProtocolError::PacketTooShort {
                expected: SCREEN_AUDIO_HEADER_SIZE,
                got: data.len(),
            });
        }

        let packet_type = data[0];

        // Reject packets that aren't screen share audio types
        if packet_type != VideoPacketType::ScreenShareAudio as u8
            && packet_type != VideoPacketType::EncryptedScreenShareAudio as u8
        {
            return Err(ProtocolError::UnknownPacketType(packet_type));
        }

        let session_id = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
        let sequence = u32::from_be_bytes([data[5], data[6], data[7], data[8]]);
        let timestamp = u32::from_be_bytes([data[9], data[10], data[11], data[12]]);

        if packet_type == VideoPacketType::EncryptedScreenShareAudio as u8 {
            if data.len() < ENCRYPTED_SCREEN_AUDIO_HEADER_SIZE {
                return Err(ProtocolError::PacketTooShort {
                    expected: ENCRYPTED_SCREEN_AUDIO_HEADER_SIZE,
                    got: data.len(),
                });
            }
            let key_id = u16::from_be_bytes([data[13], data[14]]);
            let stream_id = u32::from_be_bytes([data[15], data[16], data[17], data[18]]);
            let opus_data = data[ENCRYPTED_SCREEN_AUDIO_HEADER_SIZE..].to_vec();
            Ok(Self {
                session_id,
                sequence,
                timestamp,
                opus_data,
                encrypted: true,
                key_id,
                stream_id,
            })
        } else {
            let opus_data = data[SCREEN_AUDIO_HEADER_SIZE..].to_vec();
            Ok(Self {
                session_id,
                sequence,
                timestamp,
                opus_data,
                encrypted: false,
                key_id: 0,
                stream_id: 0,
            })
        }
    }
}

#[cfg(test)]
mod tests;
