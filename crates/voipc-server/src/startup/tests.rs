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
