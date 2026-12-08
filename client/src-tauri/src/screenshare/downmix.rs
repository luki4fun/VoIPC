//! How a captured multichannel sound becomes the share's stereo or mono sound: the speaker each
//! channel plays on, and how much it counts on each side (row 5.3, op F9).
//!
//! An equal average of every channel put a 5.1 output's dialogue (the centre channel) 12.5 dB
//! down (7.1: 15 dB), counted the LFE as much as the dialogue, and left a stereo film ~9.5 dB
//! quieter than on a stereo output. The weights are the standard stereo downmix (each front
//! side to its own side, centre and side surrounds at -3 dB, the LFE left out); the mono sound
//! (towards a relay older than protocol 28) is that stereo downmix heard as mono.

use std::f32::consts::FRAC_1_SQRT_2;

/// Which side a front or surround speaker is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Left,
    Right,
    /// A rear centre: on both sides (PipeWire names one; a Windows mix format does not)
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Middle,
}

/// Where a captured channel plays, as far as the share's sound cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Speaker {
    Mono,
    /// Front left or right (and their inner pairs)
    Front(Side),
    Centre,
    Lfe,
    /// Side, rear or any other surround
    Surround(Side),
    /// A position we do not know: the whole layout falls back to an equal average
    Other,
}

/// How much each channel of `layout` counts on the left and on the right of the share's
/// stereo sound: each front side on its own side, the centre and a side surround at -3 dB
/// (a rear centre at -3 dB on both), the LFE nowhere, a mono channel on both at full level.
/// A layout with a position we do not know: the equal average on both sides.
pub(crate) fn side_weights(layout: &[Speaker]) -> Vec<[f32; 2]> {
    if layout.is_empty() || layout.contains(&Speaker::Other) {
        let n = layout.len().max(1);
        return vec![[1.0 / n as f32; 2]; n];
    }
    const H: f32 = FRAC_1_SQRT_2;
    layout
        .iter()
        .map(|s| match s {
            Speaker::Mono => [1.0, 1.0],
            Speaker::Front(Side::Left) => [1.0, 0.0],
            Speaker::Front(Side::Right) => [0.0, 1.0],
            Speaker::Front(Side::Middle) | Speaker::Centre => [H, H],
            Speaker::Lfe => [0.0, 0.0],
            Speaker::Surround(Side::Left) => [H, 0.0],
            Speaker::Surround(Side::Right) => [0.0, H],
            Speaker::Surround(Side::Middle) => [0.5 * H, 0.5 * H],
            Speaker::Other => unreachable!("handled above"),
        })
        .collect()
}

/// The share's mono sound (towards a relay older than protocol 28) from stereo weights: each
/// channel counts the mean of its two sides, the stereo downmix heard as mono.
pub(crate) fn mono_of(sides: &[[f32; 2]]) -> Vec<f32> {
    sides.iter().map(|[l, r]| (l + r) * 0.5).collect()
}

/// How much each channel of `layout` counts in the share's mono sound.
#[cfg(test)]
pub(crate) fn mono_weights(layout: &[Speaker]) -> Vec<f32> {
    mono_of(&side_weights(layout))
}

/// The speaker a PipeWire channel position (`spa_audio_channel`) plays on.
#[cfg(target_os = "linux")]
pub(crate) fn speaker_of_spa(position: u32) -> Speaker {
    use pipewire::spa::sys as spa;
    match position {
        spa::SPA_AUDIO_CHANNEL_MONO => Speaker::Mono,
        spa::SPA_AUDIO_CHANNEL_FL | spa::SPA_AUDIO_CHANNEL_FLC => Speaker::Front(Side::Left),
        spa::SPA_AUDIO_CHANNEL_FR | spa::SPA_AUDIO_CHANNEL_FRC => Speaker::Front(Side::Right),
        spa::SPA_AUDIO_CHANNEL_FC => Speaker::Centre,
        spa::SPA_AUDIO_CHANNEL_LFE | spa::SPA_AUDIO_CHANNEL_LFE2 => Speaker::Lfe,
        spa::SPA_AUDIO_CHANNEL_SL | spa::SPA_AUDIO_CHANNEL_RL => Speaker::Surround(Side::Left),
        spa::SPA_AUDIO_CHANNEL_SR | spa::SPA_AUDIO_CHANNEL_RR => Speaker::Surround(Side::Right),
        spa::SPA_AUDIO_CHANNEL_RC => Speaker::Surround(Side::Middle),
        _ => Speaker::Other,
    }
}

/// The speakers of a Windows mix format with `channels` channels. Windows orders a format's
/// channels by speaker bit (FL FR FC LFE BL BR FLC FRC BC SL SR), so the usual counts have one
/// layout each; another count is `Other` (an equal average, as before).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn windows_layout(channels: u32) -> Vec<Speaker> {
    use Side::{Left, Right};
    use Speaker::*;
    let (fl, fr, sl, sr) = (Front(Left), Front(Right), Surround(Left), Surround(Right));
    match channels {
        1 => vec![Mono],
        2 => vec![fl, fr],
        // FL FR FC
        3 => vec![fl, fr, Centre],
        // Quad: FL FR BL BR
        4 => vec![fl, fr, sl, sr],
        // 5.0: FL FR FC BL BR
        5 => vec![fl, fr, Centre, sl, sr],
        // 5.1 (back or side): FL FR FC LFE BL BR; 7.1: then SL SR
        6 => vec![fl, fr, Centre, Lfe, sl, sr],
        8 => vec![fl, fr, Centre, Lfe, sl, sr, sl, sr],
        n => vec![Other; n as usize],
    }
}

#[cfg(test)]
mod tests;
