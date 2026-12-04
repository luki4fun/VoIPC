//! Counts as a person writes them, and when a wider hide still covers a narrow show.

use super::*;
use crate::accounts::archive::tests::wish;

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
