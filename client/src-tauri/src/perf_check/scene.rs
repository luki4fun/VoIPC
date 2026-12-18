//! The pictures the performance check encodes, the same on every run: a screen (text that
//! scrolls, a box that moves, a patch of noise, BGRA as a screen capture gives it) and a face (a
//! shape that moves and talks, NV12 as a camera gives it), each drawn into one buffer it reuses.

#[cfg(test)]
mod tests;

/// The page's background and the text's ink, BGRA.
const PAPER: [u8; 4] = [0xF2, 0xF0, 0xEE, 0xFF];
const INK: [u8; 4] = [0x30, 0x2A, 0x26, 0xFF];
const BOX: [u8; 4] = [0xD0, 0x70, 0x20, 0xFF];
/// A line of text: its height, the rows its letters take, and how far it scrolls a frame.
const LINE: usize = 28;
const LETTERS: std::ops::Range<usize> = 8..20;
const SCROLL: usize = 3;

/// A screen being shared: a document scrolling on the left two thirds, a box moving and a patch
/// of noise (a video playing) on the right. BGRA, rows packed tight.
pub(crate) struct Screen {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
    paper: Vec<u8>,
    /// One text line's lettered row, and the line it was made for.
    lettered: Vec<u8>,
    lettered_for: Option<usize>,
}

impl Screen {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width as usize, height as usize);
        let mut paper = vec![0; width * 4];
        fill(&mut paper, PAPER);
        Screen {
            width,
            height,
            pixels: vec![0; width * height * 4],
            paper,
            lettered: vec![0; width * 4],
            lettered_for: None,
        }
    }

    /// Bytes per row.
    pub(crate) fn stride(&self) -> usize {
        self.width * 4
    }

    /// Picture `n` of the scene.
    pub(crate) fn frame(&mut self, n: u64) -> &[u8] {
        let (w, h) = (self.width, self.height);
        let text_end = w * 2 / 3;
        let scroll = n as usize * SCROLL;
        for y in 0..h {
            let at = y * w * 4;
            let line = (y + scroll) / LINE;
            let in_letters = LETTERS.contains(&((y + scroll) % LINE));
            if in_letters && !blank(line) {
                if self.lettered_for != Some(line) {
                    letter_row(&mut self.lettered, &self.paper, line, 4 * w / 100, text_end);
                    self.lettered_for = Some(line);
                }
                self.pixels[at..at + w * 4].copy_from_slice(&self.lettered);
            } else {
                self.pixels[at..at + w * 4].copy_from_slice(&self.paper);
            }
        }
        // The box bounces in the right third's top half
        let side = (h / 7).max(2);
        let room_x = (w - text_end).saturating_sub(side).max(1);
        let room_y = (h / 2).saturating_sub(side).max(1);
        let bx = text_end + bounce(n as usize * 7, room_x);
        let by = bounce(n as usize * 5, room_y);
        for y in by..(by + side).min(h) {
            let at = (y * w + bx) * 4;
            let end = (y * w + (bx + side).min(w)) * 4;
            fill(&mut self.pixels[at..end], BOX);
        }
        // Noise in the right third's bottom half, new every picture
        let patch = (h / 6).max(2);
        let (px, py) = (
            text_end + (w - text_end).saturating_sub(patch) / 2,
            h * 2 / 3,
        );
        let mut seed = (n as u32).wrapping_mul(2_654_435_761) | 1;
        for y in py..(py + patch).min(h) {
            for x in px..(px + patch).min(w) {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let v = (seed >> 24) as u8;
                let at = (y * w + x) * 4;
                self.pixels[at..at + 4].copy_from_slice(&[v, v, v, 0xFF]);
            }
        }
        &self.pixels
    }
}

/// Every seventh line is a paragraph's end: no letters.
fn blank(line: usize) -> bool {
    line % 7 == 6
}

/// `row` as a lettered row of text line `line`: words of the line's own widths from `margin` to
/// `end`, on paper.
fn letter_row(row: &mut [u8], paper: &[u8], line: usize, margin: usize, end: usize) {
    row.copy_from_slice(paper);
    let mut seed = (line as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut x = margin;
    // A line ends short now and then
    let stop = end.saturating_sub(margin + (splitmix(&mut seed) % 4) as usize * end / 8);
    while x < stop {
        let word = 12 + (splitmix(&mut seed) % 90) as usize;
        let to = (x + word).min(stop);
        fill(&mut row[x * 4..to * 4], INK);
        x = to + 10;
    }
}

fn splitmix(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *seed;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A position that goes from 0 to `room` and back as `t` grows.
fn bounce(t: usize, room: usize) -> usize {
    let p = t % (2 * room);
    if p < room {
        p
    } else {
        2 * room - p
    }
}

fn fill(row: &mut [u8], px: [u8; 4]) {
    for p in row.as_chunks_mut::<4>().0 {
        *p = px;
    }
}

/// A face in front of a camera: an oval that sways and nods, two eyes, a mouth that talks, on a
/// soft background. NV12 (a Y plane, then U and V interleaved at half size), packed tight.
pub(crate) struct Face {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Face {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width as usize, height as usize);
        let chroma = width.div_ceil(2) * height.div_ceil(2) * 2;
        Face {
            width,
            height,
            pixels: vec![0; width * height + chroma],
        }
    }

    /// Picture `n` of the scene, at 30 a second.
    pub(crate) fn frame(&mut self, n: u64) -> &[u8] {
        let (w, h) = (self.width as f64, self.height as f64);
        let t = n as f64 / 30.0;
        let (cx, cy) = (
            w / 2.0 + w / 16.0 * (t * 1.3).sin(),
            h / 2.0 + h / 30.0 * (t * 2.1).sin(),
        );
        let (rx, ry) = (w / 7.0, h / 3.2);
        let mouth_open = 0.5 + 0.5 * (t * 9.0).sin();
        let inside = |x: f64, y: f64| {
            let (dx, dy) = ((x - cx) / rx, (y - cy) / ry);
            dx * dx + dy * dy <= 1.0
        };
        let eye = |x: f64, y: f64| {
            let r = rx / 6.0;
            [cx - rx / 2.5, cx + rx / 2.5]
                .iter()
                .any(|ex| (x - ex).powi(2) + (y - (cy - ry / 4.0)).powi(2) <= r * r)
        };
        let mouth = |x: f64, y: f64| {
            (x - cx).abs() <= rx / 2.5 && (y - (cy + ry / 2.5)).abs() <= 2.0 + ry / 8.0 * mouth_open
        };
        let (wi, hi) = (self.width, self.height);
        for y in 0..hi {
            for x in 0..wi {
                let (fx, fy) = (x as f64, y as f64);
                let luma = if inside(fx, fy) {
                    if eye(fx, fy) || mouth(fx, fy) {
                        40
                    } else {
                        170
                    }
                } else {
                    // A wall, lit from one side
                    70 + (x * 50 / wi) as u8
                };
                self.pixels[y * wi + x] = luma;
            }
        }
        let (cw, ch) = (wi.div_ceil(2), hi.div_ceil(2));
        for y in 0..ch {
            for x in 0..cw {
                let at = wi * hi + (y * cw + x) * 2;
                let (u, v) = if inside((2 * x) as f64, (2 * y) as f64) {
                    (110, 152)
                } else {
                    (132, 122)
                };
                self.pixels[at] = u;
                self.pixels[at + 1] = v;
            }
        }
        &self.pixels
    }
}
