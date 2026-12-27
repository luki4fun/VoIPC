//! Which key an event of the Windows keyboard hook is: the name the page gives it
//! (`KeyboardEvent.code`), by its place on the keyboard and never by what the layout prints on it.

#[cfg(test)]
mod tests;

/// The bits of `KBDLLHOOKSTRUCT::flags` read here: LLKHF_EXTENDED, LLKHF_UP
const EXTENDED: u32 = 0x01;
const UP: u32 = 0x80;

/// A character typed by a program (`KEYEVENTF_UNICODE`): its "scan code" is the character
const VK_PACKET: u32 = 0xE7;

/// The key of one hook event and whether it went down. None for a key no binding can name and for
/// what no key sent. `scan_of` is Windows' own way from a virtual key to its place
/// (`MAPVK_VK_TO_VSC_EX`: 0xE0 above the scan code of an extended key).
pub(super) fn key(
    vk: u32,
    scan: u32,
    flags: u32,
    scan_of: impl Fn(u32) -> u32,
) -> Option<(&'static str, bool)> {
    if vk == VK_PACKET {
        return None;
    }
    let name = match scan {
        // A mouse button set to a key, a remote desktop, some virtual machines: no place, only
        // the key's meaning
        0 => match scan_of(vk) {
            place @ 0x01..=0xFF => code(place, false),
            place @ 0xE000..=0xE0FF => code(place & 0xFF, true),
            _ => None,
        },
        _ => code(scan, flags & EXTENDED != 0),
    };
    Some((name?, flags & UP == 0))
}

/// The name of a place on the keyboard: every key a binding can name (`is_valid_key_code`), and
/// `ALT_GR`. Not 0x22A and 0x236, the Shifts Windows makes up around the arrow keys.
fn code(scan: u32, extended: bool) -> Option<&'static str> {
    Some(match (scan, extended) {
        // Marked extended here, though the keyboard sends it plain
        (0x36, _) => "ShiftRight",
        (0x21D, _) => super::ALT_GR,
        (0x1D, true) => "ControlRight",
        (0x38, true) => "AltRight",
        // The other extended keys share their number with a letter or a digit: the media keys,
        // the arrows, the keypad's Enter and slash
        (_, true) => return None,
        (0x01, _) => "Escape",
        (0x02, _) => "Digit1",
        (0x03, _) => "Digit2",
        (0x04, _) => "Digit3",
        (0x05, _) => "Digit4",
        (0x06, _) => "Digit5",
        (0x07, _) => "Digit6",
        (0x08, _) => "Digit7",
        (0x09, _) => "Digit8",
        (0x0A, _) => "Digit9",
        (0x0B, _) => "Digit0",
        (0x0C, _) => "Minus",
        (0x0D, _) => "Equal",
        (0x0F, _) => "Tab",
        (0x10, _) => "KeyQ",
        (0x11, _) => "KeyW",
        (0x12, _) => "KeyE",
        (0x13, _) => "KeyR",
        (0x14, _) => "KeyT",
        (0x15, _) => "KeyY",
        (0x16, _) => "KeyU",
        (0x17, _) => "KeyI",
        (0x18, _) => "KeyO",
        (0x19, _) => "KeyP",
        (0x1A, _) => "BracketLeft",
        (0x1B, _) => "BracketRight",
        (0x1D, _) => "ControlLeft",
        (0x1E, _) => "KeyA",
        (0x1F, _) => "KeyS",
        (0x20, _) => "KeyD",
        (0x21, _) => "KeyF",
        (0x22, _) => "KeyG",
        (0x23, _) => "KeyH",
        (0x24, _) => "KeyJ",
        (0x25, _) => "KeyK",
        (0x26, _) => "KeyL",
        (0x27, _) => "Semicolon",
        (0x28, _) => "Quote",
        (0x29, _) => "Backquote",
        (0x2A, _) => "ShiftLeft",
        (0x2B, _) => "Backslash",
        (0x2C, _) => "KeyZ",
        (0x2D, _) => "KeyX",
        (0x2E, _) => "KeyC",
        (0x2F, _) => "KeyV",
        (0x30, _) => "KeyB",
        (0x31, _) => "KeyN",
        (0x32, _) => "KeyM",
        (0x33, _) => "Comma",
        (0x34, _) => "Period",
        (0x35, _) => "Slash",
        (0x38, _) => "AltLeft",
        (0x39, _) => "Space",
        (0x3A, _) => "CapsLock",
        (0x3B, _) => "F1",
        (0x3C, _) => "F2",
        (0x3D, _) => "F3",
        (0x3E, _) => "F4",
        (0x3F, _) => "F5",
        (0x40, _) => "F6",
        (0x41, _) => "F7",
        (0x42, _) => "F8",
        (0x43, _) => "F9",
        (0x44, _) => "F10",
        (0x57, _) => "F11",
        (0x58, _) => "F12",
        _ => return None,
    })
}
