//! The picture size a share sends: the source's own shape within its size tier's pixels, never
//! larger than the source.

#[cfg(test)]
mod tests;

/// A source may hold this much more than its tier's box before it is scaled down: a 16:10
/// screen (1920x1200, 1.11x the 1080p box) goes out 1:1 at the 1080p tier rather than every glyph
/// resampled by 0.95.
pub const SLACK: f64 = 1.12;

/// The longest side sent: what H.264 hardware encoders (NVENC) and phones' decoders take. A very
/// long, thin window fits the pixels of any tier and would be over it.
pub const MAX_SIDE: u32 = 4096;

/// The size a source of `src` (width, height) is sent at under the tier whose box is `tier` (its
/// preset, 1920x1080 for 1080p): the source's own size when its pixels fit the box's (with
/// [`SLACK`]), else the source scaled down to the box's pixels, its shape kept. Never larger than
/// the source, never bent into the box's 16:9 (a 16:10 screen came out stretched, a circle 1.11
/// wide, FA-2 F9). Both sides even (4:2:0), at least 2.
pub fn send_size(src: (u32, u32), tier: (u32, u32)) -> (u32, u32) {
    let (w, h) = (src.0.max(2), src.1.max(2));
    let budget = tier.0 as f64 * tier.1 as f64;
    let pixels = w as f64 * h as f64;
    if pixels <= budget * SLACK && w.max(h) <= MAX_SIDE {
        return (even(w), even(h));
    }
    // A hair over the exact ratio, so a 4K screen at 1080p comes out 1920x1080, not 1918x1080
    let scale = (budget / pixels)
        .sqrt()
        .min(MAX_SIDE as f64 / w.max(h) as f64)
        + 1e-9;
    let side = |s: u32| even((s as f64 * scale).floor() as u32);
    (side(w), side(h))
}

/// What of the source the converter reads for a picture sent at `send`: its even crop when it goes
/// out 1:1 (an odd source loses its last column or row rather than every pixel being resampled by
/// a hair), else all of it, scaled.
pub fn converter_source(src: (u32, u32), send: (u32, u32)) -> (u32, u32) {
    if send == (even(src.0), even(src.1)) && send.0 <= src.0 && send.1 <= src.1 {
        send
    } else {
        src
    }
}

/// `n` rounded down to even, at least 2.
fn even(n: u32) -> u32 {
    (n & !1).max(2)
}
