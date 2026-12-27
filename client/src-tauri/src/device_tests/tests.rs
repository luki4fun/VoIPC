use super::*;

/// NAT-2 (rc.8): another device picked stops the test and starts it again at once. The old
/// thread looks at its flag up to 50 ms later, found the new test's "running" there and went on
/// beside it: two microphones on one meter.
#[test]
fn a_stopped_test_stays_stopped_when_the_next_one_starts() {
    let tests = TestRun::default();
    let first = tests.start().expect("nothing runs yet");
    assert!(first.on() && tests.on());
    assert!(tests.start().is_none(), "one at a time");
    tests.stop();
    assert!(!tests.on());
    let second = tests.start().expect("the first was stopped");
    assert!(!first.on(), "the stopped test woke up again");
    assert!(second.on());
    // The old thread's own end, late, is not the new test's
    first.end();
    assert!(second.on() && tests.on());
    second.end();
    assert!(!tests.on());
    // Nothing runs: a stop is no start
    tests.stop();
    assert!(!tests.on());
}
