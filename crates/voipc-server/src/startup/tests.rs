//! The start's own checks.

use super::*;

/// R1-16: unequal ports are worth a warning with files on, or with the
/// TCP fallback on and files off.
#[test]
fn unequal_ports_are_warned_about_for_the_fallback_too() {
    let config = |tcp_port: u16, tcp_fallback: bool| ServerConfig {
        tcp_port,
        udp_port: 9987,
        tcp_fallback,
        ..ServerConfig::default()
    };
    let apart = config(9443, true);
    assert!(port_warning(&apart, false).is_some_and(|w| w.contains("TCP fallback")));
    assert!(port_warning(&apart, true).is_some_and(|w| w.contains("files and")));
    assert!(port_warning(&config(9443, false), false).is_none());
    assert!(port_warning(&config(9987, true), true).is_none());
}

/// OP7: channels.json beside the binary is read by itself and server.toml is not.
#[test]
fn a_server_toml_that_was_not_named_is_said_to_be_unread() {
    use clap::Parser;
    let args = |given: &[&str]| Args::parse_from([&["voipc-server"], given].concat());
    let dir = std::env::temp_dir().join(format!("voipc-unread-{:08x}", rand::random::<u32>()));
    fs::create_dir(&dir).unwrap();
    assert!(unread_config(&args(&[]), &dir).is_none(), "nothing there");
    fs::write(dir.join("server.toml"), "").unwrap();
    assert!(unread_config(&args(&[]), &dir).is_some_and(|w| w.contains("--config server.toml")));
    assert!(unread_config(&args(&["--config", "server.toml"]), &dir).is_none());
    // Its output may go to a script
    assert!(unread_config(&args(&["cert", "fingerprint"]), &dir).is_none());
    fs::remove_dir_all(&dir).unwrap();
}
