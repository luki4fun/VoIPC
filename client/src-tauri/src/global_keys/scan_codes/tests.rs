use super::super::{is_valid_key_code, ALT_GR};
use super::*;
use std::collections::HashMap;

/// A press from the keyboard: Windows gave it a scan code, so its own table is never asked.
fn pressed(vk: u32, scan: u32, extended: bool) -> Option<&'static str> {
    let flags = if extended { EXTENDED } else { 0 };
    key(vk, scan, flags, |_| panic!("not asked")).map(|(code, down)| {
        assert!(down);
        code
    })
}

/// Every key a binding can name is at one place of the keyboard, the two Shift marks aside.
#[test]
fn every_key_a_binding_can_name_has_its_place() {
    let mut names: Vec<String> = ('A'..='Z').map(|c| format!("Key{c}")).collect();
    names.extend((0..=9).map(|n| format!("Digit{n}")));
    names.extend((1..=12).map(|n| format!("F{n}")));
    names.extend(
        "Space Tab Escape CapsLock ShiftLeft ShiftRight ControlLeft ControlRight AltLeft AltRight \
         Backquote Minus Equal BracketLeft BracketRight Backslash Semicolon Quote Comma Period Slash"
            .split(' ')
            .map(String::from),
    );
    let mut places: HashMap<&str, usize> = HashMap::new();
    for scan in 1..=0xFF {
        for extended in [false, true] {
            if let Some(code) = pressed(0, scan, extended) {
                *places.entry(code).or_default() += 1;
            }
        }
    }
    for name in &names {
        assert!(is_valid_key_code(name), "{name}");
        let want = if name == "ShiftRight" { 2 } else { 1 };
        assert_eq!(places.remove(name.as_str()), Some(want), "{name}");
    }
    assert!(places.is_empty(), "no binding names these: {places:?}");
}

/// NAT-1 (rc.8): the German layout. The hook went by the virtual key, so the key left of 1 did
/// nothing, and ö, which the page never stored, opened the microphone.
#[test]
fn the_layout_does_not_move_a_key() {
    // (what is printed there, its virtual key on a German layout, its place, what the page calls it)
    for (printed, vk, scan, code) in [
        ("^", 220, 0x29, "Backquote"),
        ("ö", 192, 0x27, "Semicolon"),
        ("ä", 222, 0x28, "Quote"),
        ("ü", 186, 0x1A, "BracketLeft"),
        ("#", 191, 0x2B, "Backslash"),
        ("Z", u32::from(b'Z'), 0x15, "KeyY"),
        ("Y", u32::from(b'Y'), 0x2C, "KeyZ"),
        ("M", u32::from(b'M'), 0x32, "KeyM"),
        ("ß", 219, 0x0C, "Minus"),
    ] {
        assert_eq!(pressed(vk, scan, false), Some(code), "{printed}");
    }
}

#[test]
fn the_right_shift_is_marked_extended() {
    assert_eq!(pressed(0xA1, 0x36, true), Some("ShiftRight"));
    assert_eq!(pressed(0xA1, 0x36, false), Some("ShiftRight"));
    assert_eq!(pressed(0xA0, 0x2A, false), Some("ShiftLeft"));
}

/// AltGr brings a left Ctrl nobody pressed: with the left Ctrl as talk key, each @ typed on a
/// German keyboard would open the microphone.
#[test]
fn the_ctrl_that_comes_with_altgr_is_not_the_left_ctrl() {
    assert_eq!(pressed(0xA2, 0x21D, false), Some(ALT_GR));
    assert!(!is_valid_key_code(ALT_GR), "no binding can be it");
    assert_eq!(pressed(0xA5, 0x38, true), Some("AltRight"));
    assert_eq!(pressed(0xA2, 0x1D, false), Some("ControlLeft"));
    assert_eq!(pressed(0xA3, 0x1D, true), Some("ControlRight"));
}

/// The Shifts Windows makes up around the arrow keys while NumLock is on.
#[test]
fn a_made_up_shift_is_no_key() {
    assert_eq!(pressed(0xA0, 0x22A, false), None);
    assert_eq!(pressed(0xA1, 0x236, false), None);
    assert_eq!(pressed(0xA1, 0x236, true), None);
}

#[test]
fn a_character_typed_by_a_program_is_no_key() {
    // U+0039, whose number is the place of Space
    assert_eq!(pressed(VK_PACKET, 0x39, false), None);
}

/// They share their number with a letter: "previous track" is the extended Q.
#[test]
fn an_extended_key_is_not_the_letter_with_its_number() {
    for (what, scan) in [
        ("previous track", 0x10),
        ("mute", 0x20),
        ("volume up", 0x30),
        ("the keypad's slash", 0x35),
        ("the up arrow", 0x48),
        ("the Windows key", 0x5B),
    ] {
        assert_eq!(pressed(0, scan, true), None, "{what}");
    }
}

/// Mouse software and remote desktops send a key without its place: Windows' own table says it.
#[test]
fn a_key_without_a_place_is_found_by_its_meaning() {
    let table = |vk: u32| match vk {
        0x77 => 0x42,   // F8
        0xA3 => 0xE01D, // the right Ctrl
        0xAF => 0xE030, // volume up: extended, not the B with its number
        0x13 => 0xE11D, // Pause: not a Ctrl
        _ => 0,
    };
    let sent = |vk| key(vk, 0, 0, table);
    assert_eq!(sent(0x77), Some(("F8", true)));
    assert_eq!(sent(0xA3), Some(("ControlRight", true)));
    assert_eq!(sent(0xAF), None);
    assert_eq!(sent(0x13), None);
    assert_eq!(sent(0xFF), None);
}

#[test]
fn a_release_is_told_from_a_press_whatever_else_is_marked() {
    // LLKHF_INJECTED 0x10 and LLKHF_ALTDOWN 0x20 change nothing
    for more in [0, 0x10, 0x20, 0x30] {
        assert_eq!(key(0x77, 0x42, more, |_| 0), Some(("F8", true)));
        assert_eq!(key(0x77, 0x42, more | UP, |_| 0), Some(("F8", false)));
        assert_eq!(
            key(0xA3, 0x1D, more | UP | EXTENDED, |_| 0),
            Some(("ControlRight", false))
        );
    }
}
