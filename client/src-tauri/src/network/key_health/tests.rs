use super::*;

/// ivy, 2026-12-22: twenty minutes of `Received encrypted video but no media key` in the
/// log, and a call view that looked healthy. Media that does not open is told once it has
/// lasted longer than a join or a switch of epochs, and the room's keys are asked again
/// while it does.
#[test]
fn media_that_does_not_open_is_told_after_three_seconds_and_the_keys_asked_every_five() {
    let mut u = Unreadable::default();
    let t0 = Instant::now();
    assert_eq!(u.failed(4, t0), Moved::default(), "a switch of epochs");
    assert_eq!(u.failed(4, t0 + Duration::from_secs(2)), Moved::default());
    assert!(!u.is_told(4));
    let at = t0 + UNREADABLE_AFTER;
    assert_eq!(
        u.failed(4, at),
        Moved {
            told: true,
            ask: true
        }
    );
    assert_eq!(u.told(), vec![4]);
    assert_eq!(
        u.failed(4, at + Duration::from_secs(1)),
        Moved::default(),
        "told once, asked at its pace"
    );
    assert_eq!(
        u.failed(4, at + ASK_EVERY),
        Moved {
            told: false,
            ask: true
        }
    );
}

#[test]
fn media_that_opens_again_ends_it_and_says_so_only_if_it_was_told() {
    let mut u = Unreadable::default();
    let t0 = Instant::now();
    u.failed(4, t0);
    assert!(!u.opened(4), "never told: nothing to take back");
    u.failed(4, t0);
    u.failed(4, t0 + UNREADABLE_AFTER);
    assert!(u.opened(4));
    assert!(u.told().is_empty() && !u.is_told(4));
    assert_eq!(
        u.failed(4, t0 + UNREADABLE_AFTER + Duration::from_secs(1)),
        Moved::default(),
        "its three seconds start over"
    );
}

/// Each sender has its own clock, the ask one for the room: a second sender's media that
/// does not open asks nothing more.
#[test]
fn each_sender_is_told_by_its_own_clock_and_the_room_is_asked_once() {
    let mut u = Unreadable::default();
    let t0 = Instant::now();
    u.failed(4, t0);
    u.failed(5, t0 + Duration::from_secs(1));
    assert_eq!(
        u.failed(4, t0 + UNREADABLE_AFTER),
        Moved {
            told: true,
            ask: true
        }
    );
    assert_eq!(
        u.failed(5, t0 + UNREADABLE_AFTER + Duration::from_secs(1)),
        Moved {
            told: true,
            ask: false
        }
    );
    assert_eq!(u.told(), vec![4, 5]);
}

/// Someone who left, went silent or turned their camera off sends nothing that could open:
/// they are let go once their media stopped.
#[test]
fn a_sender_gone_quiet_is_let_go_and_another_room_forgets_everyone() {
    let mut u = Unreadable::default();
    let t0 = Instant::now();
    u.failed(4, t0);
    let at = t0 + UNREADABLE_AFTER;
    u.failed(4, at);
    assert!(!u.sweep(at + Duration::from_secs(1)), "still coming");
    assert!(u.sweep(at + QUIET_AFTER));
    assert!(u.told().is_empty());
    u.failed(5, at);
    u.failed(5, at + UNREADABLE_AFTER);
    assert!(u.forget());
    assert!(!u.forget(), "nobody left to take back");
    assert_eq!(
        u.failed(5, at + UNREADABLE_AFTER + UNREADABLE_AFTER),
        Moved::default(),
        "a new room starts every clock over, the ask's too"
    );
}

/// The connection's owner carries the rule out: who is told goes to the page (and the camera
/// tiles) as the whole list each time it moves, the room's keys are asked when the rule says
/// so, and a packet that opens while nothing is wrong costs neither.
#[test]
fn the_owner_tells_the_whole_list_and_asks_the_keys_when_the_rule_says() {
    use std::sync::atomic::AtomicU32;
    let told: Arc<Mutex<Vec<Vec<u32>>>> = Arc::default();
    let asked = Arc::new(AtomicU32::new(0));
    let (t, a) = (told.clone(), asked.clone());
    let health = KeyHealth::new(
        Arc::from("test"),
        Box::new(move |users| t.lock().unwrap().push(users.to_vec())),
        Box::new(move || {
            a.fetch_add(1, Ordering::Relaxed);
        }),
    );
    let now = Instant::now();
    health.opened(4);
    health.failed_at(4, "voice: no key", now - UNREADABLE_AFTER);
    assert!(told.lock().unwrap().is_empty() && asked.load(Ordering::Relaxed) == 0);
    assert!(!health.is_told(4));
    health.failed_at(4, "voice: no key", now);
    assert_eq!(*told.lock().unwrap(), vec![vec![4]]);
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    assert!(health.is_told(4));
    health.opened(4);
    assert_eq!(*told.lock().unwrap(), vec![vec![4], vec![]]);
    assert!(!health.is_told(4));
    health.forget();
    assert_eq!(
        told.lock().unwrap().len(),
        2,
        "nobody was told: nothing to take back"
    );
}
