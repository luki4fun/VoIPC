use super::*;

const GOOD: &str = "https://github.com/luki4fun/VoIPC/issues/new?template=problem-report.yml\
                    &title=Share%20freezes&version=1.17.0&system=Windows%2011%20Pro";

#[test]
fn the_report_and_check_forms_open() {
    assert!(issue_to_open(GOOD).is_ok());
    assert!(issue_url_ok(
        "https://github.com/luki4fun/VoIPC/issues/new?template=performance-check.yml"
    ));
    assert!(issue_url_ok(
        "https://github.com/luki4fun/VoIPC/issues/new?template=performance-check.yml&summary=PASS"
    ));
}

#[test]
fn anything_else_is_refused() {
    for url in [
        // Another site, another repository, another page of ours
        "https://example.org/",
        "https://github.com/someone/VoIPC/issues/new?template=problem-report.yml",
        "https://github.com/luki4fun/VoIPC/issues?template=problem-report.yml",
        "http://github.com/luki4fun/VoIPC/issues/new?template=problem-report.yml",
        // A form that is not ours, or ours with more after its name
        "https://github.com/luki4fun/VoIPC/issues/new?template=other.yml",
        "https://github.com/luki4fun/VoIPC/issues/new?template=problem-report.yml.evil",
        "https://github.com/luki4fun/VoIPC/issues/new?template=",
        // Characters the page's encoder never leaves: a second address, a fragment, a space
        "https://github.com/luki4fun/VoIPC/issues/new?template=problem-report.yml&x=https://e.org",
        "https://github.com/luki4fun/VoIPC/issues/new?template=problem-report.yml#x",
        "https://github.com/luki4fun/VoIPC/issues/new?template=problem-report.yml&title=a b",
        "file:///etc/passwd",
        "",
    ] {
        assert!(issue_to_open(url).is_err(), "{url}");
    }
}

#[test]
fn a_url_over_2_kib_is_refused() {
    let at_most = format!(
        "{GOOD}&title={}",
        "a".repeat(ISSUE_URL_MAX - GOOD.len() - 7)
    );
    assert_eq!(at_most.len(), ISSUE_URL_MAX);
    assert!(issue_url_ok(&at_most));
    assert!(!issue_url_ok(&format!("{at_most}a")));
}
