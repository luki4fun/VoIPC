//! The voice format this engine speaks: 48 kHz mono Opus in 20 ms frames at a
//! constant bitrate. A wire format that carries these frames has to agree with
//! it; the app checks that at compile time.

/// Samples per second.
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
/// Samples in one 20 ms frame.
pub const OPUS_FRAME_SIZE: usize = 960;
/// Encoder bitrate, in bits per second.
pub const OPUS_BITRATE: i32 = 48_000;
/// Every packet's Opus payload: the encoder runs at a constant bitrate with no
/// DTX, so a packet's length never depends on what is said.
pub const OPUS_CBR_PACKET_BYTES: usize = OPUS_BITRATE as usize * 20 / 1000 / 8;
