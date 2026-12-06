use super::*;

/// The mono sample a frame of `channels` makes with these weights.
fn mix(weights: &[f32], frame: &[f32]) -> f32 {
    weights.iter().zip(frame).map(|(w, s)| w * s).sum()
}

fn db(x: f32) -> f32 {
    20.0 * x.abs().log10()
}

/// Row 5.3 (op F9): on a 5.1 output a film's dialogue (centre only) keeps its level, -3 dB
/// as in a stereo downmix, where the equal average put it 15.6 dB down; the LFE counts nothing.
#[test]
fn a_51_outputs_dialogue_keeps_its_level_and_the_lfe_is_left_out() {
    let w = mono_weights(&windows_layout(6));
    let dialogue = [0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    assert!(
        (db(mix(&w, &dialogue)) - -3.0).abs() < 0.1,
        "{}",
        db(mix(&w, &dialogue))
    );
    let equal = [1.0 / 6.0; 6];
    assert!(
        db(mix(&equal, &dialogue)) < -15.0,
        "what the equal average gave"
    );
    assert_eq!(mix(&w, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]), 0.0, "LFE");
    // Music on the front pair: as loud as on a stereo output (the equal average: -9.5 dB)
    let front = [1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    assert!((mix(&w, &front) - 1.0).abs() < 1e-6);
    // 7.1 the same way; stereo and mono as before
    let w8 = mono_weights(&windows_layout(8));
    assert!((db(mix(&w8, &[0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0])) - -3.0).abs() < 0.1);
    assert_eq!(mono_weights(&windows_layout(2)), vec![0.5, 0.5]);
    assert_eq!(mono_weights(&windows_layout(1)), vec![1.0]);
}

/// A layout with a position we do not know is averaged as before.
#[test]
fn an_unknown_layout_is_an_equal_average() {
    assert_eq!(mono_weights(&windows_layout(7)), vec![1.0 / 7.0; 7]);
    assert_eq!(
        mono_weights(&[Speaker::Front, Speaker::Other]),
        vec![0.5, 0.5]
    );
}

/// PipeWire hands over the sink's own order: an ALSA 5.1 sink is FL FR RL RR FC LFE, so the
/// centre's weight follows its position, not its index.
#[cfg(target_os = "linux")]
#[test]
fn pipewire_positions_place_the_centre_where_the_sink_has_it() {
    use pipewire::spa::sys as spa;
    let alsa_51 = [
        spa::SPA_AUDIO_CHANNEL_FL,
        spa::SPA_AUDIO_CHANNEL_FR,
        spa::SPA_AUDIO_CHANNEL_RL,
        spa::SPA_AUDIO_CHANNEL_RR,
        spa::SPA_AUDIO_CHANNEL_FC,
        spa::SPA_AUDIO_CHANNEL_LFE,
    ];
    let layout: Vec<Speaker> = alsa_51.iter().map(|&p| speaker_of_spa(p)).collect();
    let w = mono_weights(&layout);
    assert!((db(mix(&w, &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0])) - -3.0).abs() < 0.1);
    assert_eq!(w[5], 0.0);
    // Positions PipeWire leaves unset are not guessed at
    assert_eq!(
        speaker_of_spa(spa::SPA_AUDIO_CHANNEL_UNKNOWN),
        Speaker::Other
    );
}
