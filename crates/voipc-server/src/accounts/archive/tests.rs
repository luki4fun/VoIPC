use super::filing::{clean_body, clean_name, thread_title};
use super::search::{fold, SearchAt};
use super::wishes::{counted, imported_posts, under_a_wider_hide};
use super::*;

fn wish(channel: i64, low: i64, high: i64, erase: bool) -> Wish {
    Wish {
        channel,
        low,
        high,
        erase,
    }
}

#[test]
fn a_wish_reaches_its_author_its_channel_and_its_span() {
    let mut w = Wishes::new();
    w.insert(7, vec![wish(100, 10, 20, true)]);
    assert_eq!(verdict(&w, Some(7), 100, 10), Verdict::Erased);
    assert_eq!(verdict(&w, Some(7), 100, 20), Verdict::Erased);
    // The controls, one each: another span, channel, author, or no author at all
    assert_eq!(verdict(&w, Some(7), 100, 21), Verdict::Shown);
    assert_eq!(verdict(&w, Some(7), 100, 9), Verdict::Shown);
    assert_eq!(verdict(&w, Some(7), 101, 15), Verdict::Shown);
    assert_eq!(verdict(&w, Some(8), 100, 15), Verdict::Shown);
    assert_eq!(verdict(&w, None, 100, 15), Verdict::Shown);
}

#[test]
fn channel_0_is_every_channel_and_author_0_is_whoever_wrote_it() {
    let mut w = Wishes::new();
    w.insert(7, vec![wish(0, 0, i64::MAX, true)]);
    assert_eq!(verdict(&w, Some(7), 555, i64::MAX), Verdict::Erased);
    w.clear();
    w.insert(0, vec![wish(100, 15, 15, true)]);
    assert_eq!(verdict(&w, None, 100, 15), Verdict::Erased, "anonymised");
    assert_eq!(verdict(&w, Some(9), 100, 15), Verdict::Erased);
    assert_eq!(verdict(&w, None, 100, 16), Verdict::Shown);
}

#[test]
fn a_hide_never_softens_an_erase() {
    let mut w = Wishes::new();
    w.insert(7, vec![wish(100, 0, 50, false)]);
    assert_eq!(verdict(&w, Some(7), 100, 15), Verdict::Hidden);
    for list in [
        vec![wish(100, 0, 50, false), wish(0, 15, 15, true)],
        vec![wish(0, 15, 15, true), wish(100, 0, 50, false)],
    ] {
        w.insert(7, list);
        assert_eq!(verdict(&w, Some(7), 100, 15), Verdict::Erased);
    }
}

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

#[test]
fn only_a_channel_from_an_import_has_an_archive() {
    assert_eq!(dc_channel("c:dc-601"), Some(601));
    for key in [
        "", "c:abc", "c:dc-", "c:dc-x", "c:dc-0", "c:dc--5", "d:dc-5",
    ] {
        assert_eq!(dc_channel(key), None, "{key}");
    }
}

#[test]
fn a_count_reads_as_a_person_writes_it() {
    assert_eq!(counted(0), "0");
    assert_eq!(counted(999), "999");
    assert_eq!(counted(1_204), "1,204");
    assert_eq!(counted(1_000_000), "1,000,000");
    assert_eq!(imported_posts(1), "one imported post");
    assert_eq!(imported_posts(1_204), "1,204 imported posts");
}

/// What `Show` on a row or a channel cannot reach must not read as shown.
#[test]
fn a_narrow_show_says_when_a_wider_hide_still_covers_it() {
    let mut w = Wishes::new();
    let row = wish(100, 15, 15, false);
    let channel = wish(100, 0, i64::MAX, false);
    let all = wish(0, 0, i64::MAX, false);
    w.insert(7, vec![row.clone()]);
    assert!(!under_a_wider_hide(&w, &[7], &row), "only itself");
    w.insert(7, vec![row.clone(), channel.clone()]);
    assert!(under_a_wider_hide(&w, &[7], &row));
    assert!(!under_a_wider_hide(&w, &[7], &channel), "takes the row too");
    w.insert(7, vec![channel.clone(), all.clone()]);
    assert!(under_a_wider_hide(&w, &[7], &channel));
    assert!(!under_a_wider_hide(&w, &[7], &all));
    // The controls: another channel's, an erase, someone else's
    w.insert(7, vec![wish(101, 0, i64::MAX, false)]);
    assert!(!under_a_wider_hide(&w, &[7], &row));
    w.insert(7, vec![wish(100, 0, i64::MAX, true)]);
    assert!(!under_a_wider_hide(&w, &[7], &row));
    w.insert(8, vec![channel]);
    w.remove(&7);
    assert!(!under_a_wider_hide(&w, &[7], &row));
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
