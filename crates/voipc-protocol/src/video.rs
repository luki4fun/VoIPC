use crate::error::ProtocolError;

/// Video packet types (0x10-0x1F range, separate from voice 0x01-0x05).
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
            other => Err(ProtocolError::UnknownPacketType(other)),
        }
    }

    pub fn is_keyframe(self) -> bool {
        matches!(
            self,
            Self::VideoKeyframeFragment | Self::EncryptedVideoKeyframeFragment
        )
    }

    pub fn is_encrypted(self) -> bool {
        matches!(
            self,
            Self::EncryptedVideoFragment
                | Self::EncryptedVideoKeyframeFragment
                | Self::EncryptedScreenShareAudio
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

/// Result of feeding a video fragment into the assembler.
pub struct FragmentResult {
    /// Assembled frame data and keyframe flag, if a complete frame was assembled.
    pub frame: Option<(Vec<u8>, bool)>,
    /// Whether an incomplete previous frame was discarded to start assembling a new one.
    /// When true, the caller should request a keyframe to recover decoder state.
    pub frame_dropped: bool,
}

/// Reassembles video frame fragments back into complete encoded frames.
pub struct FrameAssembler {
    current_frame_id: Option<u32>,
    fragments: Vec<Option<Vec<u8>>>,
    fragment_count: u8,
    received_count: u8,
    is_keyframe: bool,
    has_received_keyframe: bool,
    /// Tracks the last successfully completed frame_id so we can detect gaps
    /// where entire frames were lost (no fragments arrived at all).
    last_completed_frame_id: Option<u32>,
}

impl Default for FrameAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self {
            current_frame_id: None,
            fragments: Vec::new(),
            fragment_count: 0,
            received_count: 0,
            is_keyframe: false,
            has_received_keyframe: false,
            last_completed_frame_id: None,
        }
    }

    /// Feed a video packet into the assembler.
    /// Returns a `FragmentResult` indicating whether a complete frame is ready
    /// and whether an incomplete frame was discarded (signaling potential decoder corruption).
    pub fn add_fragment(&mut self, packet: &VideoPacket) -> FragmentResult {
        let frame_id = packet.frame_id;
        let mut frame_dropped = false;

        // Reject zero-fragment packets — they'd produce empty frames
        if packet.fragment_count == 0 {
            return FragmentResult {
                frame: None,
                frame_dropped: false,
            };
        }

        // New frame arrived — discard any incomplete previous frame
        if self.current_frame_id != Some(frame_id) {
            // A frame at or within 1000 behind the last one completed comes too late, or
            // twice: from the relay and an edge across a switch between them, or replayed
            // by an edge. Its id is the sharer's nonce counter, which never goes back, so
            // nothing the sharer sends is lost here. `current_frame_id` alone would not
            // catch it, being cleared once a frame completes.
            if let Some(last) = self.last_completed_frame_id {
                if last.wrapping_sub(frame_id) < 1000 {
                    return FragmentResult {
                        frame: None,
                        frame_dropped: false,
                    };
                }
            }
            if let Some(cur) = self.current_frame_id {
                // Wraparound-safe: treat frames within 1000 behind current as old
                let behind = cur.wrapping_sub(frame_id);
                if behind > 0 && behind < 1000 {
                    // Old/out-of-order frame, ignore
                    return FragmentResult {
                        frame: None,
                        frame_dropped: false,
                    };
                }
                // We were assembling a frame that never completed — signal loss
                if self.received_count > 0 && self.received_count < self.fragment_count {
                    frame_dropped = true;
                }
            }
            self.current_frame_id = Some(frame_id);
            self.fragment_count = packet.fragment_count;
            self.received_count = 0;
            self.is_keyframe = packet.packet_type.is_keyframe();
            self.fragments.clear();
            self.fragments.resize(packet.fragment_count as usize, None);
        }

        let idx = packet.fragment_index as usize;
        if idx >= self.fragments.len() {
            return FragmentResult {
                frame: None,
                frame_dropped,
            };
        }

        // Don't double-count
        if self.fragments[idx].is_none() {
            self.received_count += 1;
        }
        self.fragments[idx] = Some(packet.payload.clone());

        // Mark keyframe if any fragment says so
        if packet.packet_type.is_keyframe() {
            self.is_keyframe = true;
        }

        // Check if frame is complete
        if self.received_count == self.fragment_count {
            let mut frame_data = Vec::new();
            for data in self.fragments.iter().flatten() {
                frame_data.extend_from_slice(data);
            }
            let is_keyframe = self.is_keyframe;
            if is_keyframe {
                self.has_received_keyframe = true;
            }

            // Free fragment payloads immediately to avoid holding ~50-100KB
            self.fragments.clear();

            // Only emit if we've seen at least one keyframe
            if self.has_received_keyframe {
                // Detect frame_id gaps: if we skipped one or more frame_ids entirely
                // (no fragments arrived at all), those frames were lost in transit.
                if let Some(prev) = self.last_completed_frame_id {
                    if frame_id.wrapping_sub(prev) > 1 {
                        frame_dropped = true;
                    }
                }
                self.last_completed_frame_id = Some(frame_id);
                self.current_frame_id = None;
                return FragmentResult {
                    frame: Some((frame_data, is_keyframe)),
                    frame_dropped,
                };
            }
        }

        FragmentResult {
            frame: None,
            frame_dropped,
        }
    }

    /// Whether a keyframe has completed since the last reset (no frame is emitted before one).
    pub fn has_keyframe(&self) -> bool {
        self.has_received_keyframe
    }

    /// Reset the assembler state (e.g., when switching what we're watching).
    pub fn reset(&mut self) {
        self.current_frame_id = None;
        self.fragments.clear();
        self.fragment_count = 0;
        self.received_count = 0;
        self.is_keyframe = false;
        self.has_received_keyframe = false;
        self.last_completed_frame_id = None;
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
