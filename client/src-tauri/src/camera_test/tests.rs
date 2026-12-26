use std::sync::atomic::AtomicBool;
use std::time::Instant;

use super::*;
use crate::camera_capture::stand_in;

/// What the test told the window, in order.
#[derive(Clone, Debug, PartialEq)]
enum Seen {
    Picture,
    NoPicture,
    Stopped(String),
}

fn told() -> (Tell, Arc<Mutex<Vec<Seen>>>) {
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let tell: Tell = Arc::new({
        let seen = seen.clone();
        move |t| {
            seen.lock().unwrap().push(match t {
                Told::Picture(Some(url)) => {
                    assert!(url.starts_with("data:image/jpeg;base64,"));
                    Seen::Picture
                }
                Told::Picture(None) => Seen::NoPicture,
                Told::Stopped(why) => Seen::Stopped(why),
            })
        }
    });
    (tell, seen)
}

fn came_within(within: Duration, cond: impl Fn() -> bool) -> bool {
    let until = Instant::now() + within;
    while Instant::now() < until {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cond()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_shows_pictures_until_it_ends_and_its_device_closes() {
    let test = CameraTest::default();
    let (tell, seen) = told();
    let gen = test.begin().await;
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in(slot.clone());
    test.start(gen, capture, slot, tell).unwrap();
    assert!(test.running());
    assert!(came_within(Duration::from_secs(2), || seen
        .lock()
        .unwrap()
        .contains(&Seen::Picture)));
    test.close().await;
    assert!(!test.running());
    assert!(
        closed.load(Ordering::SeqCst),
        "the device closed before close returned"
    );
    assert_eq!(seen.lock().unwrap().last(), Some(&Seen::NoPicture));
    assert!(!seen
        .lock()
        .unwrap()
        .iter()
        .any(|s| matches!(s, Seen::Stopped(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_overtaken_by_a_close_drops_its_device() {
    let test = CameraTest::default();
    let (tell, _) = told();
    let gen = test.begin().await;
    test.close().await;
    let slot = PictureSlot::new();
    let (capture, closed) = stand_in(slot.clone());
    let err = test.start(gen, capture, slot, tell).unwrap_err();
    assert_eq!(err, "The camera test was stopped meanwhile.");
    assert!(!test.running());
    assert!(came_within(Duration::from_secs(2), || closed.load(Ordering::SeqCst)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_open_ends_the_first_test() {
    let test = CameraTest::default();
    let (tell, _) = told();
    let gen = test.begin().await;
    let slot = PictureSlot::new();
    let (first, first_closed) = stand_in(slot.clone());
    test.start(gen, first, slot, tell.clone()).unwrap();
    let gen = test.begin().await;
    assert!(first_closed.load(Ordering::SeqCst));
    let slot = PictureSlot::new();
    let (second, _) = stand_in(slot.clone());
    test.start(gen, second, slot, tell).unwrap();
    assert!(test.running());
    test.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_stops_by_itself_is_said_in_its_words() {
    let test = CameraTest::default();
    let (tell, seen) = told();
    let gen = test.begin().await;
    let slot = PictureSlot::new();
    let (capture, _) = stand_in(slot.clone());
    test.start(gen, capture, slot.clone(), tell).unwrap();
    slot.end("The camera went away.".into());
    assert!(came_within(Duration::from_secs(2), || seen
        .lock()
        .unwrap()
        .contains(&Seen::Stopped("The camera went away.".into()))));
    // Still held until the page closes it, as the call's camera is
    assert!(test.running());
    test.close().await;
    assert!(!test.running());
}

#[test]
fn stopping_is_quiet() {
    // The thread ends without a word once told to stop
    let slot = PictureSlot::new();
    let stopping = AtomicBool::new(true);
    let (tell, seen) = told();
    slot.close();
    pictures(&slot, 2, &stopping, &tell);
    assert!(seen.lock().unwrap().is_empty());
}
