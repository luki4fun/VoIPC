//! The keyboard hook of Windows: hands every key that goes down or up in any program to one
//! listener, by its place on the keyboard (`scan_codes`).
//!
//! Keys only. rdev, which the app used until 1.18.0-rc.7, hooked the mouse too, so every mouse
//! move of the system went through the app, and asked Windows for the text of each key, which
//! broke accents typed in other programs.

use std::cell::OnceCell;
use std::sync::mpsc;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC_EX};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, SetWindowsHookExW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL,
};

/// A key's name and whether it went down.
type Key = (&'static str, bool);

thread_local! {
    /// Where the hook's thread puts what it hears: Windows calls `heard` on that thread
    static KEYS: OnceCell<mpsc::Sender<Key>> = const { OnceCell::new() };
}

/// Hands every key to `on_key`, on the caller's thread and in order, for as long as the app runs.
/// Returns only when there is no hook.
///
/// The hook has a thread of its own that does nothing else: Windows waits for it at every key
/// typed anywhere, and stops calling a hook that answers late, without a word.
pub(super) fn listen(mut on_key: impl FnMut(&'static str, bool)) -> Result<(), String> {
    let (tx, keys) = mpsc::channel();
    let (hooked, result) = mpsc::channel();
    std::thread::Builder::new()
        .name("keyboard-hook".into())
        .spawn(move || run(tx, hooked))
        .map_err(|e| format!("no thread for the keyboard hook: {e}"))?;
    result
        .recv()
        .map_err(|_| "the keyboard hook's thread ended".to_string())??;
    tracing::info!("Global PTT: listening through a keyboard hook");
    for (code, down) in keys {
        on_key(code, down);
    }
    Err("the keyboard hook ended".into())
}

/// The hook's thread: sets it, then waits in the message loop Windows calls it from.
fn run(keys: mpsc::Sender<Key>, hooked: mpsc::Sender<Result<(), String>>) {
    KEYS.with(|k| {
        let _ = k.set(keys);
    });
    // SAFETY: the pseudo handle of this thread needs no closing; the call reads nothing of ours.
    // Ahead of a game that takes the whole processor, so the answer is never late.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    // SAFETY: `heard` has the signature of a HOOKPROC and lives as long as the program. A
    // low-level hook runs in this process, so it needs no module.
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(heard), None, 0) };
    let set = hook
        .map(|_| ())
        .map_err(|e| format!("SetWindowsHookExW: {e}"));
    let failed = set.is_err();
    let _ = hooked.send(set);
    if failed {
        return;
    }
    let mut message = MSG::default();
    // SAFETY: `message` is ours and outlives the call. Nobody posts to this thread: the call
    // stays inside, where Windows runs the hook, until the thread is asked to quit (0) or the
    // call fails (-1).
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {}
}

/// Windows calls this at every key, before the program in front gets it. The key goes on
/// untouched, and the work is the listener's.
unsafe extern "system" fn heard(code: i32, message: WPARAM, event: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: at HC_ACTION a WH_KEYBOARD_LL hook gets a KBDLLHOOKSTRUCT, valid for this call
        let event = unsafe { &*(event.0 as *const KBDLLHOOKSTRUCT) };
        let key = super::scan_codes::key(event.vkCode, event.scanCode, event.flags.0, |vk| {
            // SAFETY: a table lookup, no pointers
            unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) }
        });
        if let Some(key) = key {
            KEYS.with(|k| k.get().map(|keys| keys.send(key)));
        }
    }
    // SAFETY: the arguments as they came. The first one is ignored by Windows
    unsafe { CallNextHookEx(None, code, message, event) }
}
