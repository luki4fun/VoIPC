use super::*;

#[test]
fn a_shares_drops_count_by_why_for_the_minute_and_for_the_whole_share() {
    let drops = VideoDrops::default();
    drops.count(7, Why::Behind, 2);
    drops.count(7, Why::GiveUp, 30);
    drops.count(7, Why::Behind, 1);
    drops.count(9, Why::Budget, 4);
    drops.count(9, Why::Window, 0);
    let minute = drops.take_minute(|_| true);
    assert_eq!(minute.len(), 2);
    assert_eq!(minute[&Stream::share(7)].line(), "behind 3, give-up 30");
    assert_eq!(
        minute[&Stream::share(9)].line(),
        "budget 4",
        "a count of none says nothing"
    );
    // The next minute starts empty; the share's own total runs on
    drops.count(7, Why::Overflow, 1);
    let minute = drops.take_minute(|_| true);
    assert_eq!(minute.len(), 1);
    assert_eq!(minute[&Stream::share(7)].line(), "overflow 1");
    assert_eq!(
        drops.ended(7).map(|c| c.line()).as_deref(),
        Some("overflow 1, behind 3, give-up 30")
    );
    assert_eq!(drops.ended(7), None, "told once");
}

#[test]
fn a_share_that_dropped_nothing_says_nothing_and_one_that_ended_is_forgotten() {
    let drops = VideoDrops::default();
    assert_eq!(drops.ended(3), None);
    assert!(drops.take_minute(|_| true).is_empty());
    // A drop counted after its share ended: told in its minute, then forgotten
    drops.count(5, Why::Admission, 2);
    assert_eq!(
        drops.take_minute(|_| false)[&Stream::share(5)].get(Why::Admission),
        2
    );
    assert_eq!(drops.ended(5), None, "nothing kept of it");
}

#[test]
fn the_load_view_names_the_share_and_the_log_its_session() {
    let drops = VideoDrops::default();
    drops.count(4, Why::Window, 6);
    drops.count(4, Why::GiveUp, 40);
    drops.count(2, Why::Budget, 1);
    let minute = drops.take_minute(|_| true);
    let (load, log) = minute_lines(&minute, |sid| format!("user{sid}"));
    assert_eq!(
        load,
        vec![
            "video dropped, user2's share: budget 1".to_string(),
            "video dropped, user4's share: window wait 6, give-up 40".to_string(),
        ]
    );
    assert_eq!(
        log.as_deref(),
        Some("video dropped: share of session 2: budget 1; share of session 4: window wait 6, give-up 40")
    );
    assert_eq!(
        minute_lines(&BTreeMap::new(), |_| String::new()),
        (vec![], None)
    );
}

/// A camera's drops are its own, beside the same sender's share's, and say so in the report.
#[test]
fn a_cameras_drops_are_counted_apart_from_its_senders_share() {
    let drops = VideoDrops::default();
    drops.count(4, Why::Behind, 2);
    drops.count(Stream::camera(4), Why::Yield, 5);
    drops.count(Stream::camera(4), Why::GiveUp, 1);
    let minute = drops.take_minute(|_| true);
    assert_eq!(minute.len(), 2);
    assert_eq!(minute[&Stream::share(4)].line(), "behind 2");
    assert_eq!(minute[&Stream::camera(4)].line(), "give-up 1, yield 5");
    let (load, log) = minute_lines(&minute, |sid| format!("user{sid}"));
    assert_eq!(
        load,
        vec![
            "video dropped, user4's share: behind 2".to_string(),
            "video dropped, user4's camera: give-up 1, yield 5".to_string(),
        ]
    );
    assert_eq!(
        log.as_deref(),
        Some(
            "video dropped: share of session 4: behind 2; camera of session 4: give-up 1, yield 5"
        )
    );
    assert_eq!(
        drops.ended(4).map(|c| c.line()).as_deref(),
        Some("behind 2")
    );
    assert_eq!(
        drops.ended(Stream::camera(4)).map(|c| c.line()).as_deref(),
        Some("give-up 1, yield 5")
    );
}
