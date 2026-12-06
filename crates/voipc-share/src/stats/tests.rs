use super::*;

#[test]
fn nothing_went_out_until_a_frame_did_and_a_new_share_clears_it() {
    let out = GoingOut::default();
    assert_eq!(out.get(), None);
    // Level 0 at a tiny size still reads as a frame that went out
    out.set(0, (2, 2), 1);
    assert_eq!(
        out.get(),
        Some(Out {
            level: 0,
            width: 2,
            height: 2,
            fps: 1
        })
    );
    out.set(3, (1920, 1200), 15);
    assert_eq!(
        out.get(),
        Some(Out {
            level: 3,
            width: 1920,
            height: 1200,
            fps: 15
        })
    );
    out.clear();
    assert_eq!(out.get(), None);
}

#[test]
fn a_figure_past_its_field_is_held_at_the_most_it_shows() {
    let out = GoingOut::default();
    out.set(1, (70_000, 5000), 300);
    assert_eq!(
        out.get(),
        Some(Out {
            level: 1,
            width: u16::MAX,
            height: 5000,
            fps: u8::MAX
        })
    );
}
