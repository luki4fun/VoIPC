//! One PipeWire buffer of a camera as a tight picture: its planes packed row by row from the
//! layout the stream negotiated, or why the buffer was dropped (not mapped, marked corrupted by
//! the driver, shorter than its layout), counted so a camera that drops is said once.

use voipc_share::camera_send::CameraPixels;

use super::super::pack_rows;

/// One data block of a buffer, as the stream mapped it.
pub(super) struct Block<'a> {
    /// The mapped memory; None when the stream could not map it.
    pub data: Option<&'a [u8]>,
    /// The chunk: where the picture starts, its row stride, its size (0: not given).
    pub offset: usize,
    pub stride: usize,
    pub size: usize,
    /// The driver marked the frame damaged (a UVC transfer error, often USB bandwidth).
    pub corrupted: bool,
}

/// Why a buffer gave no picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dropped {
    Unmapped,
    Corrupted,
    Short,
}

/// The planes of `pixels` at `width` x `height`: each one's row bytes and rows.
fn planes(pixels: CameraPixels, width: u32, height: u32) -> Vec<(usize, usize)> {
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    match pixels {
        CameraPixels::Yuyv => vec![(4 * cw, h)],
        CameraPixels::Bgrx | CameraPixels::Rgbx => vec![(4 * w, h)],
        CameraPixels::Nv12 => vec![(w, h), (2 * cw, ch)],
        CameraPixels::I420 => vec![(w, h), (cw, ch), (cw, ch)],
    }
}

/// The picture in `blocks`, packed tight.
pub(super) fn pack(
    blocks: &[Block],
    pixels: CameraPixels,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, Dropped> {
    let planes = planes(pixels, width, height);
    if blocks.iter().any(|b| b.corrupted) {
        return Err(Dropped::Corrupted);
    }
    let mut out = Vec::with_capacity(pixels.len(width, height));
    if blocks.len() >= planes.len() {
        // One data block per plane
        for (block, &(row, rows)) in blocks.iter().zip(&planes) {
            let data = usable(block)?;
            if !pack_rows(&mut out, data, block.offset, block.stride, row, rows) {
                return Err(Dropped::Short);
            }
        }
    } else {
        // The planes one after another in the first block, chroma at its share of the stride
        let block = blocks.first().ok_or(Dropped::Unmapped)?;
        let data = usable(block)?;
        let stride = if block.stride == 0 {
            planes[0].0
        } else {
            block.stride
        };
        let mut offset = block.offset;
        for (n, &(row, rows)) in planes.iter().enumerate() {
            let s = if n > 0 && pixels == CameraPixels::I420 {
                stride / 2
            } else {
                stride
            };
            if !pack_rows(&mut out, data, offset, s, row, rows) {
                return Err(Dropped::Short);
            }
            offset += s.max(row) * rows;
        }
    }
    Ok(out)
}

/// The bytes of the one compressed picture in `blocks`.
pub(super) fn whole<'a>(blocks: &[Block<'a>]) -> Result<&'a [u8], Dropped> {
    let block = blocks.first().ok_or(Dropped::Unmapped)?;
    if block.corrupted {
        return Err(Dropped::Corrupted);
    }
    usable(block)?.get(block.offset..).ok_or(Dropped::Short)
}

/// The part of a block that holds this frame: up to its chunk's end when the chunk gives a size.
fn usable<'a>(block: &Block<'a>) -> Result<&'a [u8], Dropped> {
    let data = block.data.ok_or(Dropped::Unmapped)?;
    if block.size == 0 {
        return Ok(data);
    }
    let end = block.offset.saturating_add(block.size).min(data.len());
    Ok(&data[..end])
}

/// The buffers one open dropped, by why.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Drops {
    pub unmapped: u64,
    pub corrupted: u64,
    pub short: u64,
}

impl Drops {
    /// One more dropped for `why`: true when it is the first for that reason (said once).
    pub(super) fn count(&mut self, why: Dropped) -> bool {
        let n = match why {
            Dropped::Unmapped => &mut self.unmapped,
            Dropped::Corrupted => &mut self.corrupted,
            Dropped::Short => &mut self.short,
        };
        *n += 1;
        *n == 1
    }

    pub(super) fn any(&self) -> bool {
        self.unmapped + self.corrupted + self.short > 0
    }
}

#[cfg(test)]
mod tests;
