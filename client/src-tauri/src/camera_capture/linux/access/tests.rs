use super::*;

#[test]
fn only_flatpak_or_snap_is_a_sandbox() {
    assert!(!sandboxed(false, false), "a .deb, an AppImage, a build");
    assert!(sandboxed(true, false));
    assert!(sandboxed(false, true));
}

#[test]
fn gnomes_privacy_switch_keeps_the_camera_off() {
    assert!(camera_locked("GNOME", Some("true\n")));
    assert!(camera_locked("ubuntu:GNOME", Some("true")));
    assert!(!camera_locked("ubuntu:GNOME", Some("false\n")));
    // No schema, no gsettings: not locked
    assert!(!camera_locked("ubuntu:GNOME", None));
    // Only GNOME's portal reads it: elsewhere it is not ours to read
    assert!(!camera_locked("KDE", Some("true")));
    assert!(!camera_locked("", Some("true")));
}

#[test]
fn a_portal_refusal_is_worded_by_how_it_refused() {
    let locked = ashpd::Error::Portal(ashpd::PortalError::NotAllowed("no".into()));
    assert_eq!(portal_words(&locked), LOCKED);
    let refused = ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled);
    assert_eq!(portal_words(&refused), REFUSED);
    let other = ashpd::Error::Response(ashpd::desktop::ResponseError::Other);
    let words = portal_words(&other);
    assert!(words.starts_with("The camera portal failed ("), "{words}");
    // Never the browser's words, which the page would take for its own
    for w in [LOCKED, REFUSED, words.as_str()] {
        assert!(!w.contains("not allowed"), "{w}");
    }
}
