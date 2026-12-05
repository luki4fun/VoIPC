//! What filing makes of a body, a name and a thread's title.

use super::*;

#[test]
fn a_body_keeps_its_newlines_and_loses_nul() {
    assert_eq!(
        clean_body("a\u{0}b\nc\td\u{1}e\r\u{1F389}"),
        "ab\nc\tde\u{1F389}"
    );
    // The control: what names go through would have eaten the lines
    assert_eq!(clip("a\nb", 10), "ab");
}

#[test]
fn a_name_shows_all_it_says() {
    assert_eq!(clean_name("  a\u{200B}\u{202E}b\u{0} ", 64), "ab");
    // W1-36: one of only what draws nothing is none, and a thread still has a name
    assert_eq!(clean_name("\u{2800} \u{fe0f}", 64), "");
    assert_eq!(thread_title("\u{2800}"), THREAD_TAKEN_BACK);
    assert_eq!(thread_title("Plans"), "Plans");
    let wide = "\u{1F389}".repeat(70);
    assert_eq!(clean_name(&wide, 64).chars().count(), 64);
}
