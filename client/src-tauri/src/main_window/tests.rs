use super::*;

#[test]
fn a_minimized_or_hidden_window_is_not_on_screen() {
    assert!(on_screen(true, false));
    assert!(
        !on_screen(true, true),
        "minimized: still visible to Windows, on no screen"
    );
    assert!(!on_screen(false, false), "in the tray");
    assert!(!on_screen(false, true));
}

#[test]
fn the_page_is_told_each_change_once() {
    let told = AtomicU8::new(UNTOLD);
    assert!(news(&told, true), "the first word is told");
    assert!(!news(&told, true), "nothing new");
    assert!(news(&told, false), "minimized");
    assert!(!news(&told, false), "a second resize while minimized");
    assert!(news(&told, true), "restored");
}
