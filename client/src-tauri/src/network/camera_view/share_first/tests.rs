use super::*;

#[test]
fn cameras_give_way_a_step_per_report_while_the_share_is_drawn_behind() {
    // The 2-CPU rows: ~90 % of the share drawn with four tiles beside it (Linux pinned),
    // ~65 % (the Windows VM)
    assert_eq!(next_every(1, 117, 105), 2);
    assert_eq!(next_every(2, 117, 76), 3);
    assert_eq!(
        next_every(4, 117, 76),
        MOST_EVERY,
        "never past the last step"
    );
    // Kept up again (96 % and over): back a step, down to every picture
    assert_eq!(next_every(3, 117, 114), 2);
    assert_eq!(next_every(1, 117, 117), 1);
    // In between: held, so it does not swing
    assert_eq!(next_every(3, 117, 110), 3);
    // A still share's few frames say nothing
    assert_eq!(next_every(3, 6, 1), 3);
}

#[test]
fn a_machine_that_keeps_up_never_thins_its_cameras() {
    // The Linux rig unpinned: 56.4 of 58.8 without tiles, 55.5 of 58.75 with four (2 s reports)
    let mut s = ShareFirst::new();
    let t = Instant::now();
    for (i, (arrived, drawn)) in [(118, 113), (117, 111), (118, 112), (117, 111)]
        .into_iter()
        .enumerate()
    {
        s.report(arrived, drawn, t + Duration::from_secs(2 * i as u64));
        assert_eq!(s.every(t + Duration::from_secs(2 * i as u64)), 1);
    }
}

#[test]
fn no_share_report_for_a_while_is_every_picture() {
    let mut s = ShareFirst::new();
    let t = Instant::now();
    assert_eq!(s.every(t), 1, "no share watched");
    s.report(117, 76, t);
    s.report(117, 76, t + Duration::from_secs(2));
    assert_eq!(s.every(t + Duration::from_secs(2)), 3);
    assert_eq!(s.every(t + Duration::from_secs(8)), 1, "the share ended");
    // A share watched again starts from every picture
    s.report(117, 76, t + Duration::from_secs(9));
    assert_eq!(s.every(t + Duration::from_secs(9)), 2);
}

/// A slide left up after a moving share: its sharer's heartbeat still reaches the page, which
/// reports it every 2 s, a frame or two at a time. Those reports held the step and kept it fresh,
/// so the cameras stayed thinned for as long as the share stood still (1.17 review F3).
#[test]
fn a_still_share_gives_the_cameras_every_picture_back() {
    let mut s = ShareFirst::new();
    let t = Instant::now();
    s.report(117, 76, t);
    s.report(117, 76, t + Duration::from_secs(2));
    assert_eq!(s.every(t + Duration::from_secs(2)), 3);
    for secs in [4, 6, 8] {
        s.report(2, 2, t + Duration::from_secs(secs));
    }
    assert_eq!(
        s.every(t + Duration::from_secs(8)),
        1,
        "every picture while the share stands still"
    );
    // It moves again, drawn behind: a step from every picture
    s.report(117, 76, t + Duration::from_secs(10));
    assert_eq!(s.every(t + Duration::from_secs(10)), 2);
}

#[test]
fn a_tile_shows_its_first_picture_then_every_nth() {
    let shown: Vec<u32> = (1..=9).filter(|&n| shows(n, 4)).collect();
    assert_eq!(shown, [1, 5, 9]);
    assert!((1..=9).all(|n| shows(n, 1)));
    assert!(shows(1, 0), "a zero step is every picture");
}
