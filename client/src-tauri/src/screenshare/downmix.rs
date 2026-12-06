//! How a captured multichannel sound becomes the share's mono sound: the speaker each channel
//! plays on, and how much it counts (row 5.3, op F9).
//!
//! An equal average of every channel put a 5.1 output's dialogue (the centre channel) 12.5 dB
//! down (7.1: 15 dB), counted the LFE as much as the dialogue, and left a stereo film ~9.5 dB
//! quieter than on a stereo output. The weights are the standard stereo downmix (centre and
//! surrounds at -3 dB into left and right, the LFE left out) heard as mono.

use std::f32::consts::FRAC_1_SQRT_2;

/// Where a captured channel plays, as far as the share's sound cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Speaker {
    Mono,
    /// Front left or right (and their inner pairs)
    Front,
    Centre,
    Lfe,
    /// Side, rear or any other surround
    Surround,
    /// A position we do not know: the whole layout falls back to an equal average
    Other,
}

/// How much each channel of `layout` counts in the share's mono sound.
pub(crate) fn mono_weights(layout: &[Speaker]) -> Vec<f32> {
    if layout.is_empty() || layout.contains(&Speaker::Other) {
        let n = layout.len().max(1);
        return vec![1.0 / n as f32; n];
    }
    layout
        .iter()
        .map(|s| match s {
            Speaker::Mono => 1.0,
            Speaker::Front => 0.5,
            Speaker::Centre => FRAC_1_SQRT_2,
            Speaker::Lfe => 0.0,
            Speaker::Surround => 0.5 * FRAC_1_SQRT_2,
            Speaker::Other => unreachable!("handled above"),
        })
        .collect()
}

/// The speaker a PipeWire channel position (`spa_audio_channel`) plays on.
#[cfg(target_os = "linux")]
pub(crate) fn speaker_of_spa(position: u32) -> Speaker {
    use pipewire::spa::sys as spa;
    match position {
        spa::SPA_AUDIO_CHANNEL_MONO => Speaker::Mono,
        spa::SPA_AUDIO_CHANNEL_FL
        | spa::SPA_AUDIO_CHANNEL_FR
        | spa::SPA_AUDIO_CHANNEL_FLC
        | spa::SPA_AUDIO_CHANNEL_FRC => Speaker::Front,
        spa::SPA_AUDIO_CHANNEL_FC => Speaker::Centre,
        spa::SPA_AUDIO_CHANNEL_LFE | spa::SPA_AUDIO_CHANNEL_LFE2 => Speaker::Lfe,
        spa::SPA_AUDIO_CHANNEL_SL
        | spa::SPA_AUDIO_CHANNEL_SR
        | spa::SPA_AUDIO_CHANNEL_RL
        | spa::SPA_AUDIO_CHANNEL_RR
        | spa::SPA_AUDIO_CHANNEL_RC => Speaker::Surround,
        _ => Speaker::Other,
    }
}

/// The speakers of a Windows mix format with `channels` channels. Windows orders a format's
/// channels by speaker bit (FL FR FC LFE BL BR FLC FRC BC SL SR), so the usual counts have one
/// layout each; another count is `Other` (an equal average, as before).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn windows_layout(channels: u32) -> Vec<Speaker> {
    use Speaker::*;
    match channels {
        1 => vec![Mono],
        2 => vec![Front, Front],
        // FL FR FC
        3 => vec![Front, Front, Centre],
        // Quad: FL FR BL BR
        4 => vec![Front, Front, Surround, Surround],
        // 5.0: FL FR FC BL BR
        5 => vec![Front, Front, Centre, Surround, Surround],
        // 5.1 (back or side), 7.1: FL FR FC LFE, then two or four surrounds
        6 | 8 => {
            let mut layout = vec![Front, Front, Centre, Lfe];
            layout.resize(channels as usize, Surround);
            layout
        }
        n => vec![Other; n as usize],
    }
}

#[cfg(test)]
mod tests;
