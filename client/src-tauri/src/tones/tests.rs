use super::*;

#[test]
fn a_cue_lasts_to_the_end_of_its_last_note_and_starts_and_ends_in_silence() {
    let samples = render(&[(880.0, 0), (1175.0, 80)]).unwrap();
    assert_eq!(samples.len(), ((80 + 120) * RATE / 1000) as usize);
    assert!(samples[0].abs() < 0.001 && samples[samples.len() - 1].abs() < 0.001);
    let loudest = samples.iter().fold(0.0f32, |a, s| a.max(s.abs()));
    assert!(
        (0.1..=0.36).contains(&loudest),
        "heard, and never clipped: {loudest}"
    );
}

#[test]
fn a_note_has_its_pitch() {
    let samples = render(&[(1000.0, 0)]).unwrap();
    let ups = samples
        .windows(2)
        .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
        .count();
    assert!((118..=121).contains(&ups), "1000 Hz for 120 ms: {ups}");
}

#[test]
fn what_is_no_cue_is_refused() {
    for bad in [
        vec![],
        vec![(880.0, 0); 9],
        vec![(880.0, 60_000)],
        vec![(f32::NAN, 0)],
        vec![(5.0, 0)],
    ] {
        assert!(render(&bad).is_err(), "{bad:?}");
    }
}
