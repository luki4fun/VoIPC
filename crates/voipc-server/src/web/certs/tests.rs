use super::*;

/// REL-5: valid from the second it was made, a browser whose clock was behind refused it.
/// Browsers take no longer a life than 14 days.
#[test]
fn a_browser_certificate_is_valid_for_a_clock_that_is_behind() {
    let (key, _) = browser_key(&["localhost".into()]).unwrap();
    let (_, cert) = x509_parser::parse_x509_certificate(&key.cert[0]).unwrap();
    let life = cert.validity();
    let now = crate::bans::now_secs();
    assert!(life.not_before.timestamp() <= now - 23 * 3600);
    assert!(life.not_after.timestamp() >= now + 12 * 24 * 3600);
    let whole = life.not_after.timestamp() - life.not_before.timestamp();
    assert!(whole <= 14 * 24 * 3600, "{whole}");
}

#[test]
fn a_certificate_is_renewed_by_the_wall_clock() {
    let hours = |h: u64| Duration::from_secs(h * 3600);
    let week = hours(7 * 24);
    let made = SystemTime::now();
    assert!(!renew_due(made, made, week));
    assert!(!renew_due(made, made + hours(7 * 24 - 1), week));
    assert!(renew_due(made, made + week, week));
    assert!(renew_due(made, made + hours(300 * 24), week), "it slept");
    // Set back a little it is still valid; set back past its slack it is not yet, and one made
    // by the clock as it is now settles it
    assert!(!renew_due(made, made - hours(20), week));
    assert!(renew_due(made, made - hours(48), week));
}
