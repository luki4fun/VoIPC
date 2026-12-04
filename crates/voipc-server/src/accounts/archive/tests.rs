//! The archive's own rules: what a wish reaches, and which channels have an archive. `wish` is
//! the fixture the parts' tests share.

use super::*;

pub(super) fn wish(channel: i64, low: i64, high: i64, erase: bool) -> Wish {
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
fn only_a_channel_from_an_import_has_an_archive() {
    assert_eq!(dc_channel("c:dc-601"), Some(601));
    for key in [
        "", "c:abc", "c:dc-", "c:dc-x", "c:dc-0", "c:dc--5", "d:dc-5",
    ] {
        assert_eq!(dc_channel(key), None, "{key}");
    }
}
