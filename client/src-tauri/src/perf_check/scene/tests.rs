use super::*;

#[test]
fn the_screen_is_the_same_picture_for_the_same_number_and_moves_between_them() {
    let mut a = Screen::new(320, 180);
    let mut b = Screen::new(320, 180);
    assert_eq!(a.stride(), 320 * 4);
    let first = a.frame(5).to_vec();
    assert_eq!(first.len(), 320 * 180 * 4);
    // Another buffer, another order: the same picture
    b.frame(9);
    assert_eq!(b.frame(5), &first[..]);
    assert_ne!(a.frame(6), &first[..], "the next picture moved");
    // Text, the box and the noise are all there: more than paper and ink
    let colours: std::collections::HashSet<[u8; 4]> =
        first.as_chunks::<4>().0.iter().copied().collect();
    assert!(colours.contains(&PAPER) && colours.contains(&INK) && colours.contains(&BOX));
    assert!(colours.len() > 50, "noise");
}

#[test]
fn the_face_is_nv12_the_same_for_the_same_number_and_moves() {
    let mut f = Face::new(64, 36);
    let one = f.frame(3).to_vec();
    assert_eq!(one.len(), 64 * 36 + 32 * 18 * 2);
    assert_eq!(Face::new(64, 36).frame(3), &one[..]);
    assert_ne!(f.frame(20), &one[..]);
}
