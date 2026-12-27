use super::*;

/// A window closed where no icon shows was gone for good, with the call and the microphone on.
#[test]
fn a_window_is_never_hidden_where_no_icon_brings_it_back() {
    assert_eq!(decide(true, true), OnClose::ToTray);
    assert_eq!(decide(true, false), OnClose::ToTray);
    assert_eq!(decide(false, true), OnClose::Minimize);
    assert_eq!(decide(false, false), OnClose::Quit);
}

#[cfg(target_os = "linux")]
#[test]
fn only_wayland_and_gnome_need_a_watcher_for_the_icon() {
    assert!(needs_watcher("wayland-0", "KDE"));
    assert!(needs_watcher("", "ubuntu:GNOME"));
    assert!(!needs_watcher("", "i3"));
    assert!(!needs_watcher("", ""));
}
