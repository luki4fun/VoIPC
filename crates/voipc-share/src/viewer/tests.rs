use super::*;

#[test]
fn a_viewer_decodes_no_more_frames_than_any_share_sends() {
    let t0 = std::time::Instant::now();
    let mut steady = FrameBudget::new(t0);
    for i in 0..600u64 {
        let at = t0 + std::time::Duration::from_micros(i * 1_000_000 / 60);
        assert!(steady.take(at), "frame {i} of a 60 fps share");
    }
    let mut flood = FrameBudget::new(t0);
    let mut passed = 0;
    for i in 0..10_000u64 {
        // 10 000 frames a second, for a second
        if flood.take(t0 + std::time::Duration::from_micros(i * 100)) {
            passed += 1;
        }
    }
    // One burst's worth plus a second's rate, give or take a frame
    assert!(passed <= 2 * MAX_VIEW_FPS as usize + 1, "{passed}");
    assert!(passed >= 2 * MAX_VIEW_FPS as usize - 1, "{passed}");
}

#[test]
fn only_a_keyframe_after_the_last_gap_resumes_rendering() {
    // (gap_before, is_keyframe) per frame, every one decoding fine
    let run = |fs: &[(bool, bool)]| {
        fs.iter()
            .fold(true, |ok, &(gap, key)| chain_intact(ok, gap, key, true))
    };
    // A keyframe queued before a loss does not vouch for what follows it
    assert!(!run(&[(false, true), (true, false), (false, false)]));
    assert!(run(&[(true, false), (false, true), (false, false)]));
    assert!(run(&[(true, true)]));
    assert!(
        !chain_intact(true, false, false, false),
        "a failed decode breaks it"
    );
}

#[test]
fn a_cameras_budget_passes_its_30_fps_and_holds_a_flood_well_below_a_shares() {
    let t0 = std::time::Instant::now();
    let mut steady = FrameBudget::camera(t0);
    for i in 0..900u64 {
        let at = t0 + std::time::Duration::from_micros(i * 1_000_000 / 30);
        assert!(steady.take(at), "frame {i} of a 30 fps camera");
    }
    let mut flood = FrameBudget::camera(t0);
    let passed = (0..10_000u64)
        .filter(|i| flood.take(t0 + std::time::Duration::from_micros(i * 100)))
        .count();
    assert!(passed <= 91, "{passed} in a second: one burst and the rate");
}
