//! A viewer's frame path: fragments to whole frames for the share being watched, in frame id
//! order and held to a rate no share sends past, and decoded in that order with the reference
//! chain judged, so only an intact picture is shown.

use l4f_video::decoder::{DecodedFrame, Decoder};
use tracing::info;
use voipc_protocol::types::VideoCodec;
use voipc_protocol::video::{AssembledFrame, FrameAssembler, VideoPacket};

use crate::codec::coder_for;

#[cfg(test)]
mod tests;

/// The watched share's frames, put together from its opened fragments and given back in frame
/// id order (`FrameAssembler`: a frame that overtook one before it waits for it, up to the
/// reorder wait). A different sharer starts it over (the old sharer's audio source just goes
/// idle and is pruned).
#[derive(Default)]
pub struct Assembly {
    assembler: FrameAssembler,
}

impl Assembly {
    /// One fragment, already opened, at `now_ms` (a monotonic clock): the frames it made whole.
    pub fn add(&mut self, packet: &VideoPacket, now_ms: u64) -> Vec<AssembledFrame> {
        self.assembler.add_fragment(packet, now_ms)
    }

    /// The frames that waited past the reorder wait by `now_ms`; due at `deadline()`.
    pub fn poll(&mut self, now_ms: u64) -> Vec<AssembledFrame> {
        self.assembler.poll(now_ms)
    }

    /// When `poll` has frames to give up waiting for.
    pub fn deadline(&self) -> Option<u64> {
        self.assembler.deadline()
    }

    /// Whether a keyframe came since the assembler started (`FrameAssembler::has_keyframe`).
    pub fn has_keyframe(&self) -> bool {
        self.assembler.has_keyframe()
    }

    /// The sharer whose frames these are.
    pub fn sender(&self) -> Option<u32> {
        self.assembler.sender()
    }
}

/// The decoder of the watched share, and whether its picture may be shown. Every frame is
/// decoded, in arrival order, so the decoder keeps its reference state; a picture is shown only
/// while the reference chain is intact (`chain_intact`), and a broken one waits for a keyframe
/// that decodes.
#[derive(Default)]
pub struct Decode {
    decoder: Option<Decoder>,
    /// The share the current decoder belongs to (sharer, codec); a change in
    /// either invalidates its reference frames.
    decoder_for: Option<(u32, VideoCodec)>,
    suppress_render: bool,
}

impl Decode {
    /// The decoder for `sharer`'s share in `codec`. A different codec cannot be read by this
    /// decoder at all, and a different sharer's deltas would decode against the previous share's
    /// reference frames. Either way: start over and wait for a keyframe.
    pub fn open(&mut self, sharer: u32, codec: VideoCodec) -> anyhow::Result<()> {
        if self.decoder_for.is_some_and(|had| had != (sharer, codec)) {
            info!("screen share changed (sharer {sharer}, {codec:?}) — rebuilding the decoder");
            self.decoder = None;
            self.suppress_render = true;
        }
        if self.decoder.is_none() {
            match coder_for(codec).and_then(Decoder::new) {
                Ok(d) => {
                    self.decoder_for = Some((sharer, codec));
                    self.decoder = Some(d);
                }
                Err(e) => {
                    self.suppress_render = true;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// Decode one frame with the open decoder (`open` first).
    pub fn decode(&mut self, frame: &[u8]) -> anyhow::Result<Vec<DecodedFrame>> {
        match self.decoder.as_mut() {
            Some(dec) => dec.decode(frame),
            None => Err(anyhow::anyhow!("no decoder is open")),
        }
    }

    /// The time the last decode spent copying its picture out (Android's decoder).
    #[cfg(target_os = "android")]
    pub fn take_copy_time(&mut self) -> std::time::Duration {
        self.decoder
            .as_mut()
            .map(|d| d.take_copy_time())
            .unwrap_or_default()
    }

    /// Judge the reference chain after a frame: `gap_before`, a frame went missing in front of
    /// it; `decoded`, it decoded.
    pub fn judge(&mut self, gap_before: bool, is_keyframe: bool, decoded: bool) {
        let intact = chain_intact(!self.suppress_render, gap_before, is_keyframe, decoded);
        if intact && self.suppress_render {
            info!("render resumed after keyframe");
        }
        self.suppress_render = !intact;
    }

    /// Whether the picture is held back: the chain broke and no keyframe mended it yet.
    pub fn suppressed(&self) -> bool {
        self.suppress_render
    }
}

/// The most frames decoded between two renders (about 130 ms at 60 fps).
pub const MAX_DECODE_BATCH: usize = 8;

/// The most frames a viewer hands its decoder in a second, on average and in
/// one burst: past any share's 60 fps. A sharer that sends more (tiny frames,
/// thousands a second) makes the viewer drop the rest and ask for a
/// keyframe, never decode without end (S-045).
pub const MAX_VIEW_FPS: f64 = 90.0;

/// A token bucket over the frames handed to the decoder.
pub struct FrameBudget {
    fps: f64,
    tokens: f64,
    at: std::time::Instant,
}

impl FrameBudget {
    /// A share's: `MAX_VIEW_FPS`.
    pub fn new(now: std::time::Instant) -> Self {
        Self::of(MAX_VIEW_FPS, now)
    }

    /// A camera's: `camera::VIEW_FPS_MAX`.
    pub fn camera(now: std::time::Instant) -> Self {
        Self::of(crate::camera::VIEW_FPS_MAX as f64, now)
    }

    fn of(fps: f64, now: std::time::Instant) -> Self {
        FrameBudget {
            fps,
            tokens: fps,
            at: now,
        }
    }

    /// Whether one more frame may be decoded at `now`.
    pub fn take(&mut self, now: std::time::Instant) -> bool {
        let since = now.saturating_duration_since(self.at).as_secs_f64();
        self.tokens = (self.tokens + since * self.fps).min(self.fps);
        self.at = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Whether the decoder's reference chain is intact after one more frame: a
/// keyframe that decoded mends it; a gap in front of a frame, or a frame that
/// failed to decode, breaks it.
pub fn chain_intact(intact: bool, gap_before: bool, is_keyframe: bool, decoded: bool) -> bool {
    decoded && (is_keyframe || (intact && !gap_before))
}
