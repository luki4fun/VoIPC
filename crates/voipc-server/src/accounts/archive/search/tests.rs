//! The search's folding, and where a search stopped.

use super::*;

#[test]
fn search_folds_as_the_devices_does() {
    assert_eq!(fold("Caf\u{E9} STRASSE"), "cafe strasse");
    assert_eq!(fold("cafe\u{301}"), "cafe");
    assert_eq!(fold("\u{C5}NGSTR\u{D6}M"), "angstrom");
    assert_eq!(fold("Plain_100%"), "plain_100%");
}

#[test]
fn a_search_says_where_it_stopped_and_takes_nothing_else() {
    for at in [SearchAt::Flow(7), SearchAt::Threads(9, 7)] {
        assert_eq!(SearchAt::parse(&at.text()), Some(at));
    }
    assert_eq!(SearchAt::parse(""), Some(SearchAt::Flow(i64::MAX)));
    for bad in ["x", "1", "0:", ":5", "0:x", "-1:5", "0:-5", "0:0", "1:0"] {
        assert_eq!(SearchAt::parse(bad), None, "{bad}");
    }
}
