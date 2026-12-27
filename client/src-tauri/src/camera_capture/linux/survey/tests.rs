use super::*;

#[test]
fn the_line_says_where_the_camera_opens_and_what_is_there() {
    let seen = Seen {
        server: Some("1.6.12".into()),
        session_manager: Some("WirePlumber 0.5.21".into()),
        cameras: vec!["icspring camera (V4L2) (v4l2_input.usb)".into()],
    };
    assert_eq!(
        describe(&Ok(seen), false),
        "through the session's PipeWire 1.6.12 with WirePlumber 0.5.21; \
         camera nodes: icspring camera (V4L2) (v4l2_input.usb)"
    );
    assert_eq!(
        describe(&Ok(Seen::default()), true),
        "through the session's PipeWire (version unknown); camera nodes: none; \
         GNOME's camera privacy switch is off"
    );
    assert_eq!(
        describe(&Err("no answer in time".into()), false),
        "the session's PipeWire did not answer (no answer in time)"
    );
}

#[test]
fn only_the_session_managers_own_client_names_it() {
    assert_eq!(
        session_manager("WirePlumber", Some("0.5.21")).as_deref(),
        Some("WirePlumber 0.5.21")
    );
    assert_eq!(
        session_manager("pipewire-media-session", None).as_deref(),
        Some("pipewire-media-session")
    );
    assert_eq!(
        session_manager("WirePlumber [client]", Some("0.5.21")),
        None
    );
    assert_eq!(session_manager("Firefox", Some("140")), None);
}

/// This machine's line, to read by eye: `cargo test -p voipc-client survey_here -- --ignored
/// --nocapture`.
#[test]
#[ignore = "reads the session's PipeWire"]
fn survey_here() {
    let line = line();
    eprintln!("Linux camera: {line}");
    assert!(
        line.starts_with("through the session's PipeWire 1."),
        "{line}"
    );
}
