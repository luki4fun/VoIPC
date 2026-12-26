//! Global keyboard listener for PTT — works even when the window is unfocused — and the page's
//! commands that set its keys (push-to-talk, mute, deafen, hold mode).
//!
//! - **Linux**: Tries `evdev` first (reads `/dev/input/event*` directly — works on X11 + Wayland,
//!   requires user in `input` group). Falls back to `rdev` (X11 XRecord — no special permissions).
//! - **Windows**: a keyboard hook of our own (`windows_hook`), by the key's place on the keyboard
//!   (`scan_codes`). It hears nothing while one of our windows is in front (tao's raw input
//!   silences it): there the page hears the keys itself (VoiceKeys.svelte).
//! - **Android**: No-op. PTT is handled via on-screen button and volume key interception.

// Android has no global keyboard hooks — PTT uses touch UI + volume keys instead.
#[cfg(target_os = "android")]
pub fn spawn_listener(
    _handle: tauri::AppHandle,
    _ptt_binding: std::sync::Arc<std::sync::RwLock<crate::app_state::PttBinding>>,
    _ptt_hold_mode: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _mute_binding: std::sync::Arc<std::sync::RwLock<Option<crate::app_state::PttBinding>>>,
    _deafen_binding: std::sync::Arc<std::sync::RwLock<Option<crate::app_state::PttBinding>>>,
) {
    tracing::info!("Global PTT: not available on Android (using touch UI + volume keys)");
}

#[cfg(any(target_os = "windows", test))]
mod scan_codes;
#[cfg(target_os = "windows")]
mod windows_hook;

#[cfg(not(target_os = "android"))]
use std::collections::HashSet;
#[cfg(not(target_os = "android"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
#[cfg(not(target_os = "android"))]
use std::sync::Arc;
#[cfg(not(target_os = "android"))]
use std::time::{Duration, Instant};

#[cfg(not(target_os = "android"))]
use tauri::{Emitter, Manager};
// The key-binding commands below exist on Android too (the listener does not)
use tauri::State;

use crate::app_state::AppState;
#[cfg(not(target_os = "android"))]
use crate::app_state::{PttBinding, VoiceMode};

/// Why global keys fail on Linux, as the player is told it.
#[cfg(not(target_os = "android"))]
const LINUX_KEYS_REASON: &str = "VoIPC cannot read the keyboard while it is in the background. \
     On Wayland that needs read access to the input devices: \
     `sudo usermod -aG input $USER`, then log out and back in.";

/// Why the keys do not work outside the window, once that is known: the listener finds out
/// seconds before the page can hear an event, so the page asks (`global_keys_problem`).
static KEYS_PROBLEM: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Kept for a page that asks later, and said to one that listens already.
#[cfg(not(target_os = "android"))]
fn keys_unavailable(handle: &tauri::AppHandle, reason: &str) {
    let reason = KEYS_PROBLEM.get_or_init(|| reason.to_owned());
    let _ = handle.emit(
        "global-keys-unavailable",
        serde_json::json!({ "reason": reason }),
    );
}

/// Why the talk key and the mute and deafen keys do nothing while the window is in the
/// background; None while they work.
#[tauri::command]
pub fn global_keys_problem() -> Option<String> {
    KEYS_PROBLEM.get().cloned()
}

#[cfg(not(target_os = "android"))]
/// Spawn a background thread that monitors global keyboard events and triggers
/// PTT start/stop. Keys are NOT consumed — they still propagate to all applications.
pub fn spawn_listener(
    handle: tauri::AppHandle,
    ptt_binding: Arc<std::sync::RwLock<PttBinding>>,
    ptt_hold_mode: Arc<AtomicBool>,
    mute_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
    deafen_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
) {
    std::thread::spawn(move || {
        // On Linux, try evdev first (best — works on Wayland + X11).
        // If evdev can't find devices (user not in `input` group), fall back to rdev (X11).
        #[cfg(target_os = "linux")]
        {
            let keyboards = find_evdev_keyboards();
            if !keyboards.is_empty() {
                tracing::info!(
                    "Global PTT: monitoring {} keyboard(s) via evdev",
                    keyboards.len()
                );
                run_evdev_loop(
                    keyboards,
                    &handle,
                    &ptt_binding,
                    &ptt_hold_mode,
                    &mute_binding,
                    &deafen_binding,
                );
                return;
            }
            tracing::info!(
                "Global PTT: evdev unavailable (tip: 'sudo usermod -aG input $USER' \
                 for Wayland support). Falling back to X11..."
            );
            // Under XWayland the X11 fallback starts without an error, so the
            // toast below never fires — yet it hears keys only while an X11
            // window has focus, which on a Wayland desktop is almost never (H4-13).
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                keys_unavailable(&handle, LINUX_KEYS_REASON);
            }
        }

        run_hook_loop(
            handle,
            ptt_binding,
            ptt_hold_mode,
            mute_binding,
            deafen_binding,
        );
    });
}

/// Edge-triggered toggle hotkey: emit `event` once when the binding becomes
/// fully held; re-arm when any of its keys is released. The frontend listens
/// and runs its normal mute/deafen toggle path (same events as the tray menu).
#[cfg(not(target_os = "android"))]
fn check_toggle_hotkey(
    handle: &tauri::AppHandle,
    matches: bool,
    active: &mut bool,
    event: &'static str,
) {
    if matches && !*active {
        *active = true;
        let _ = handle.emit(event, ());
    } else if !matches {
        *active = false;
    }
}

// ===========================================================================
// The system-wide hook: our own on Windows, rdev elsewhere (X11 on Linux)
// ===========================================================================

/// The Ctrl that Windows sends along with AltGr, which is no key of its own (`scan_codes`). It is
/// the Ctrl of a binding made with AltGr, which the page writes as Ctrl+Alt, and of no other.
#[cfg(not(target_os = "android"))]
const ALT_GR: &str = "AltGrControl";

/// The page's name of a key (`KeyboardEvent.code`), for each a binding can name.
#[cfg(not(any(target_os = "android", target_os = "windows")))]
fn code_of(key: rdev::Key) -> Option<&'static str> {
    use rdev::Key;
    Some(match key {
        Key::Space => "Space",
        Key::KeyA => "KeyA",
        Key::KeyB => "KeyB",
        Key::KeyC => "KeyC",
        Key::KeyD => "KeyD",
        Key::KeyE => "KeyE",
        Key::KeyF => "KeyF",
        Key::KeyG => "KeyG",
        Key::KeyH => "KeyH",
        Key::KeyI => "KeyI",
        Key::KeyJ => "KeyJ",
        Key::KeyK => "KeyK",
        Key::KeyL => "KeyL",
        Key::KeyM => "KeyM",
        Key::KeyN => "KeyN",
        Key::KeyO => "KeyO",
        Key::KeyP => "KeyP",
        Key::KeyQ => "KeyQ",
        Key::KeyR => "KeyR",
        Key::KeyS => "KeyS",
        Key::KeyT => "KeyT",
        Key::KeyU => "KeyU",
        Key::KeyV => "KeyV",
        Key::KeyW => "KeyW",
        Key::KeyX => "KeyX",
        Key::KeyY => "KeyY",
        Key::KeyZ => "KeyZ",
        Key::Num0 => "Digit0",
        Key::Num1 => "Digit1",
        Key::Num2 => "Digit2",
        Key::Num3 => "Digit3",
        Key::Num4 => "Digit4",
        Key::Num5 => "Digit5",
        Key::Num6 => "Digit6",
        Key::Num7 => "Digit7",
        Key::Num8 => "Digit8",
        Key::Num9 => "Digit9",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::ShiftLeft => "ShiftLeft",
        Key::ShiftRight => "ShiftRight",
        Key::ControlLeft => "ControlLeft",
        Key::ControlRight => "ControlRight",
        Key::Alt => "AltLeft",
        Key::AltGr => "AltRight",
        Key::CapsLock => "CapsLock",
        Key::Tab => "Tab",
        Key::BackQuote => "Backquote",
        Key::Minus => "Minus",
        Key::Equal => "Equal",
        Key::LeftBracket => "BracketLeft",
        Key::RightBracket => "BracketRight",
        Key::BackSlash => "Backslash",
        Key::SemiColon => "Semicolon",
        Key::Quote => "Quote",
        Key::Comma => "Comma",
        Key::Dot => "Period",
        Key::Slash => "Slash",
        Key::Escape => "Escape",
        _ => return None,
    })
}

/// Opens and closes the microphone in the order the key moved.
///
/// The listener loops used to spawn a task per press and per release, and
/// nothing ordered the two: on a quick tap the release could take the lock
/// first, find nothing to stop, and the press would then open the mic with no
/// key held. One worker draining one queue keeps them in order.
#[cfg(not(target_os = "android"))]
fn spawn_ptt_worker(handle: tauri::AppHandle) -> tokio::sync::mpsc::UnboundedSender<bool> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
    tauri::async_runtime::spawn(async move {
        while let Some(pressed) = rx.recv().await {
            let state = handle.state::<AppState>();
            let mode = VoiceMode::from_u8(state.voice_mode.load(Ordering::Relaxed));
            match key_edge(pressed, mode, state.voice_id().is_some()) {
                KeyEdge::Skip => {}
                KeyEdge::Open => {
                    match crate::network::capture::do_start_transmit(&state, handle.clone()).await {
                        Ok(()) => {
                            let _ = handle.emit("ptt-global-pressed", ());
                        }
                        Err(e) => tracing::warn!("Global PTT start failed: {e}"),
                    }
                }
                KeyEdge::Close => match crate::network::capture::do_stop_transmit(&state).await {
                    Ok(()) => {
                        let _ = handle.emit("ptt-global-released", ());
                    }
                    Err(e) => tracing::warn!("Global PTT stop failed: {e}"),
                },
            }
        }
    });
    tx
}

/// What the worker does with one edge of the push-to-talk key.
#[cfg(not(target_os = "android"))]
#[derive(Debug, PartialEq, Eq)]
enum KeyEdge {
    Open,
    Close,
    Skip,
}

/// The key is push-to-talk's in push-to-talk mode only, on its release as on
/// its press. In voice activation or always-on the capture is the mode's: a
/// release that closed it there did so at every space typed in any window (the
/// default key), and the UI opened the device again (dive 6 F3).
#[cfg(not(target_os = "android"))]
fn key_edge(pressed: bool, mode: VoiceMode, in_voice: bool) -> KeyEdge {
    if mode != VoiceMode::Ptt {
        return KeyEdge::Skip;
    }
    if !pressed {
        return KeyEdge::Close;
    }
    // Not in a call is not an error to log: the key is an ordinary key
    // everywhere else on the desktop.
    if in_voice {
        KeyEdge::Open
    } else {
        KeyEdge::Skip
    }
}

/// How soon after the hook's own release of the binding a press is still the
/// same hold. Xwayland lets go of every held key as the keyboard leaves one X
/// window and presses them again as it enters the next, and the X11 (XRecord)
/// hook hears both, a millisecond apart (L-4); a person's release and new press
/// take far longer than this.
#[cfg(not(target_os = "android"))]
const HANDOVER: Duration = Duration::from_millis(50);

/// The push-to-talk binding as the OS-wide hook saw it, and the hold the window
/// let go of when it lost focus (`window_lost_focus`), which only a new press
/// opens again (review F2-R1).
#[cfg(not(target_os = "android"))]
#[derive(Debug)]
struct HookGate {
    /// The hook saw the binding go down, and not up yet. Where the hook hears
    /// no key of ours it never is: Wayland without the `input` group (the X11
    /// fallback hears X11 windows only, H4-13), or no hook at all.
    holds: bool,
    /// When the hook last saw it go up
    released: Option<Instant>,
    /// The window let go of a hold then: the hook's presses wait for a release
    /// of their own
    carried: Option<Instant>,
}

#[cfg(not(target_os = "android"))]
impl HookGate {
    const fn new() -> Self {
        Self {
            holds: false,
            released: None,
            carried: None,
        }
    }

    /// One edge as the hook saw it, and whether the worker is to hear it. A
    /// release always is: focus loss fails closed. While a hold the window let
    /// go of is carried, a press is only heard as a new one: after a release
    /// the hook saw more than a hand-over after the carry, and longer ago than
    /// a hand-over. Under X11 the hand-over itself reached the hook as a
    /// release and a press, and the microphone came straight back on (L-4).
    /// The release around the focus change is the hand-over's whenever its
    /// press comes: the keyboard may pass through a surface the hook does not
    /// hear (a switcher, a Wayland window) before an X window takes it. A
    /// person who lets go within a hand-over of the focus change presses twice.
    fn edge(&mut self, pressed: bool, now: Instant) -> bool {
        if !pressed {
            self.holds = false;
            self.released = Some(now);
            return true;
        }
        self.holds = true;
        let Some(carried) = self.carried else {
            return true;
        };
        let new = self
            .released
            .is_some_and(|up| up > carried + HANDOVER && now >= up + HANDOVER);
        if new {
            self.carried = None;
        }
        new
    }

    /// The binding's key went up though the hook never saw it go down: it was pressed in our
    /// window, where the Windows hook hears nothing, and carried out of it. That hold is over,
    /// and the next press is a new one.
    fn let_go_unheard(&mut self, now: Instant) {
        if self.carried.is_some() {
            self.released = Some(now);
        }
    }

    /// The window lost focus: whether it lets go of the user's hold
    /// (`focus_loss_releases`). In push-to-talk a hold is carried from here: the
    /// user's, one the hook still sees, or one the hook saw go up a hand-over
    /// ago (the release before the window heard it lost focus, whose press is
    /// still to come).
    fn focus_lost(&mut self, mode: VoiceMode, user_holds: bool, now: Instant) -> bool {
        let handed_over = self.released.is_some_and(|up| now < up + HANDOVER);
        if mode == VoiceMode::Ptt && (user_holds || self.holds || handed_over) {
            self.carried = Some(now);
        }
        focus_loss_releases(mode, user_holds)
    }
}

#[cfg(not(target_os = "android"))]
static HOOK_GATE: std::sync::Mutex<HookGate> = std::sync::Mutex::new(HookGate::new());

#[cfg(not(target_os = "android"))]
fn hook_gate() -> std::sync::MutexGuard<'static, HookGate> {
    HOOK_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One edge of the binding as the hook saw it, to the worker in that order,
/// unless it is a carried hold coming back (`HookGate::edge`).
#[cfg(not(target_os = "android"))]
fn hook_edge(ptt: &tokio::sync::mpsc::UnboundedSender<bool>, pressed: bool) {
    if hook_gate().edge(pressed, Instant::now()) {
        let _ = ptt.send(pressed);
    } else {
        tracing::info!(
            "PTT press after a focus change not taken: a carried hold needs a new press"
        );
    }
}

/// The main window lost focus (lib.rs). A push-to-talk key held in it sends
/// its key-up to the window that has focus now, and the window's own handler
/// (VoiceKeys.svelte) never hears it: where the hook did not see the press,
/// it does not see the release either, and the microphone stayed open after
/// the user let go (dive 6 F2). So the window's hold ends here, as it does on
/// blur in the browser. Also a hold the hook saw: a hook cannot hear every
/// release (on Windows none goes to it over an elevated window), so focus loss
/// fails closed, and a hold carried across a window change needs a new press
/// (review F2-R1), which the hook's presses wait for (`HookGate`). The hook's
/// own later release then stops nothing.
#[cfg(not(target_os = "android"))]
pub fn window_lost_focus(handle: &tauri::AppHandle) {
    let state = handle.state::<AppState>();
    if focus_lost_lets_go(&state.voice_mode, &state.ptt_user) {
        let_go(handle);
    }
}

/// Ends the user's push-to-talk, as letting go of the key does.
#[cfg(not(target_os = "android"))]
fn let_go(handle: &tauri::AppHandle) {
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<AppState>();
        match crate::network::capture::do_stop_transmit(&state).await {
            // The window's key handler, and the UI's "Talking", go by this
            Ok(()) => {
                let _ = handle.emit("ptt-global-released", ());
            }
            Err(e) => tracing::warn!("PTT release on focus loss failed: {e}"),
        }
    });
}

/// The window lost focus, in the mode `voice_mode` says, with the user's hold
/// as `ptt_user` says: whether it lets go of that hold. The hook's gate hears
/// of it first, so a hold carried from here needs a new press (`HookGate`).
#[cfg(not(target_os = "android"))]
fn focus_lost_lets_go(voice_mode: &std::sync::atomic::AtomicU8, ptt_user: &AtomicBool) -> bool {
    let mode = VoiceMode::from_u8(voice_mode.load(Ordering::Relaxed));
    let user_holds = ptt_user.load(Ordering::Relaxed);
    hook_gate().focus_lost(mode, user_holds, Instant::now())
}

/// Whether the window losing focus lets go of push-to-talk for the user: in
/// push-to-talk mode only (in voice activation the user's hold is the mode's),
/// while the user holds it.
#[cfg(not(target_os = "android"))]
fn focus_loss_releases(mode: VoiceMode, user_holds: bool) -> bool {
    mode == VoiceMode::Ptt && user_holds
}

/// Are the modifiers a binding names down?
#[cfg(not(target_os = "android"))]
fn modifiers_held(held: &HashSet<&'static str>, binding: &PttBinding) -> bool {
    let down = |code: &str| held.contains(code);
    let ctrl = down("ControlLeft") || down("ControlRight") || (binding.alt && down(ALT_GR));
    (!binding.ctrl || ctrl)
        && (!binding.alt || down("AltLeft") || down("AltRight"))
        && (!binding.shift || down("ShiftLeft") || down("ShiftRight"))
}

#[cfg(not(target_os = "android"))]
fn binding_matches(held: &HashSet<&'static str>, binding: &PttBinding) -> bool {
    modifiers_held(held, binding) && held.contains(binding.code.as_str())
}

#[cfg(not(target_os = "android"))]
fn binding_held(held: &HashSet<&'static str>, binding: &PttBinding) -> bool {
    if !binding.ctrl && !binding.alt && !binding.shift {
        return binding_matches(held, binding);
    }
    // Hold mode: the modifiers alone keep it open once the trigger started
    // it, as the window's own keys do (VoiceKeys.svelte `shouldStopPtt`)
    modifiers_held(held, binding)
}

/// The keys the hook heard go down and not up yet, and which bindings they hold.
#[cfg(not(target_os = "android"))]
#[derive(Default)]
struct Heard {
    keys: HashSet<&'static str>,
    ptt: bool,
    mute: bool,
    deafen: bool,
}

#[cfg(not(target_os = "android"))]
impl Heard {
    /// One key went down or up: the talk key's edge, if it is one.
    fn key(
        &mut self,
        code: &'static str,
        down: bool,
        ptt: &PttBinding,
        hold: bool,
    ) -> Option<bool> {
        let held = if down {
            self.keys.insert(code);
            self.ptt || binding_matches(&self.keys, ptt)
        } else {
            self.keys.remove(code);
            let still = if hold { binding_held } else { binding_matches };
            self.ptt && still(&self.keys, ptt)
        };
        (std::mem::replace(&mut self.ptt, held) != held).then_some(held)
    }
}

/// The hook starts from no key held at the next one it hears (`window_got_focus`).
#[cfg(any(target_os = "windows", test))]
static HOOK_FORGETS: AtomicBool = AtomicBool::new(false);

/// One of our windows got the keyboard (lib.rs). The hook hears nothing from here until another
/// program has it, so a key let go in our window never went up for it: the next press outside was
/// no new one, and nobody heard it (rc.8, MISS-1). So it forgets what it holds, and a carried hold
/// too, whose release it would wait for. What the person holds in the window is the page's to know.
#[cfg(any(target_os = "windows", test))]
pub fn window_got_focus() {
    HOOK_FORGETS.store(true, Ordering::Relaxed);
    let mut gate = hook_gate();
    gate.holds = false;
    gate.carried = None;
}

/// The share's pop-out got the keyboard (lib.rs). It has no talk key, so nobody hears one let go
/// over it, and the hook has forgotten that it was down: the microphone would stay open. The hold
/// ends here. Still down in the next program, a key that repeats opens it again.
#[cfg(target_os = "windows")]
pub fn popout_got_focus(handle: &tauri::AppHandle) {
    let state = handle.state::<AppState>();
    if popout_ends_hold(&state.voice_mode, &state.ptt_user) {
        let_go(handle);
    }
}

#[cfg(any(target_os = "windows", test))]
fn popout_ends_hold(voice_mode: &std::sync::atomic::AtomicU8, ptt_user: &AtomicBool) -> bool {
    window_got_focus();
    let mode = VoiceMode::from_u8(voice_mode.load(Ordering::Relaxed));
    focus_loss_releases(mode, ptt_user.load(Ordering::Relaxed))
}

/// What the hook does with each key that goes down or up, by the page's name of it.
#[cfg(not(target_os = "android"))]
fn on_key(
    handle: tauri::AppHandle,
    ptt_binding: Arc<std::sync::RwLock<PttBinding>>,
    ptt_hold_mode: Arc<AtomicBool>,
    mute_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
    deafen_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
) -> impl FnMut(&'static str, bool) {
    let mut heard = Heard::default();
    let ptt = spawn_ptt_worker(handle.clone());
    move |code, down| {
        #[cfg(target_os = "windows")]
        if HOOK_FORGETS.swap(false, Ordering::Relaxed) {
            heard = Heard::default();
        }
        let (edge, trigger) = {
            let b = ptt_binding.read().unwrap_or_else(|p| p.into_inner());
            let hold = ptt_hold_mode.load(Ordering::Relaxed);
            (heard.key(code, down, &b, hold), b.code == code)
        };
        // Mute/deafen toggle hotkeys — checked on every key transition
        let matches = |binding: &std::sync::RwLock<Option<PttBinding>>, keys: &HashSet<_>| {
            let b = binding.read().unwrap_or_else(|p| p.into_inner());
            b.as_ref().is_some_and(|b| binding_matches(keys, b))
        };
        let mute = matches(&mute_binding, &heard.keys);
        check_toggle_hotkey(&handle, mute, &mut heard.mute, "toggle-mute-request");
        let deafen = matches(&deafen_binding, &heard.keys);
        check_toggle_hotkey(&handle, deafen, &mut heard.deafen, "toggle-deafen-request");

        match edge {
            Some(pressed) => hook_edge(&ptt, pressed),
            None if trigger && !down => hook_gate().let_go_unheard(Instant::now()),
            None => {}
        }
    }
}

#[cfg(not(target_os = "android"))]
fn run_hook_loop(
    handle: tauri::AppHandle,
    ptt_binding: Arc<std::sync::RwLock<PttBinding>>,
    ptt_hold_mode: Arc<AtomicBool>,
    mute_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
    deafen_binding: Arc<std::sync::RwLock<Option<PttBinding>>>,
) {
    // The listener takes the handle; this copy is for the failure below.
    let on_failure = handle.clone();
    let mut on_key = on_key(
        handle,
        ptt_binding,
        ptt_hold_mode,
        mute_binding,
        deafen_binding,
    );
    #[cfg(target_os = "windows")]
    let ended = windows_hook::listen(&mut on_key);
    #[cfg(not(target_os = "windows"))]
    let ended = rdev::listen(move |event| {
        let (key, down) = match event.event_type {
            rdev::EventType::KeyPress(key) => (key, true),
            rdev::EventType::KeyRelease(key) => (key, false),
            _ => return, // Mouse events
        };
        if let Some(code) = code_of(key) {
            on_key(code, down);
        }
    });

    if let Err(e) = ended {
        tracing::error!("Global key listener failed: {e:?}");
        tracing::warn!(
            "Global PTT will not work. \
             Window-level PTT still available when app is focused."
        );
        // Said out loud, not only to a log nobody is reading: this is the whole
        // of push-to-talk failing, and its symptom is "nobody could hear me" in
        // the one call where it mattered. On Wayland it is the ordinary case —
        // evdev found no keyboard it may read (the `input` group) and the X11
        // fallback has no display to record.
        keys_unavailable(
            &on_failure,
            if cfg!(target_os = "linux") {
                LINUX_KEYS_REASON
            } else {
                "VoIPC cannot read the keyboard while it is in the background."
            },
        );
    }
}

// ===========================================================================
// Linux only: evdev-based listener (reads /dev/input directly)
// ===========================================================================

#[cfg(target_os = "linux")]
fn js_code_to_evdev_key(code: &str) -> Option<evdev::KeyCode> {
    use evdev::KeyCode as Key;
    match code {
        "Space" => Some(Key::KEY_SPACE),
        "KeyA" => Some(Key::KEY_A),
        "KeyB" => Some(Key::KEY_B),
        "KeyC" => Some(Key::KEY_C),
        "KeyD" => Some(Key::KEY_D),
        "KeyE" => Some(Key::KEY_E),
        "KeyF" => Some(Key::KEY_F),
        "KeyG" => Some(Key::KEY_G),
        "KeyH" => Some(Key::KEY_H),
        "KeyI" => Some(Key::KEY_I),
        "KeyJ" => Some(Key::KEY_J),
        "KeyK" => Some(Key::KEY_K),
        "KeyL" => Some(Key::KEY_L),
        "KeyM" => Some(Key::KEY_M),
        "KeyN" => Some(Key::KEY_N),
        "KeyO" => Some(Key::KEY_O),
        "KeyP" => Some(Key::KEY_P),
        "KeyQ" => Some(Key::KEY_Q),
        "KeyR" => Some(Key::KEY_R),
        "KeyS" => Some(Key::KEY_S),
        "KeyT" => Some(Key::KEY_T),
        "KeyU" => Some(Key::KEY_U),
        "KeyV" => Some(Key::KEY_V),
        "KeyW" => Some(Key::KEY_W),
        "KeyX" => Some(Key::KEY_X),
        "KeyY" => Some(Key::KEY_Y),
        "KeyZ" => Some(Key::KEY_Z),
        "Digit0" => Some(Key::KEY_0),
        "Digit1" => Some(Key::KEY_1),
        "Digit2" => Some(Key::KEY_2),
        "Digit3" => Some(Key::KEY_3),
        "Digit4" => Some(Key::KEY_4),
        "Digit5" => Some(Key::KEY_5),
        "Digit6" => Some(Key::KEY_6),
        "Digit7" => Some(Key::KEY_7),
        "Digit8" => Some(Key::KEY_8),
        "Digit9" => Some(Key::KEY_9),
        "F1" => Some(Key::KEY_F1),
        "F2" => Some(Key::KEY_F2),
        "F3" => Some(Key::KEY_F3),
        "F4" => Some(Key::KEY_F4),
        "F5" => Some(Key::KEY_F5),
        "F6" => Some(Key::KEY_F6),
        "F7" => Some(Key::KEY_F7),
        "F8" => Some(Key::KEY_F8),
        "F9" => Some(Key::KEY_F9),
        "F10" => Some(Key::KEY_F10),
        "F11" => Some(Key::KEY_F11),
        "F12" => Some(Key::KEY_F12),
        "ShiftLeft" => Some(Key::KEY_LEFTSHIFT),
        "ShiftRight" => Some(Key::KEY_RIGHTSHIFT),
        "ControlLeft" => Some(Key::KEY_LEFTCTRL),
        "ControlRight" => Some(Key::KEY_RIGHTCTRL),
        "AltLeft" => Some(Key::KEY_LEFTALT),
        "AltRight" => Some(Key::KEY_RIGHTALT),
        "CapsLock" => Some(Key::KEY_CAPSLOCK),
        "Tab" => Some(Key::KEY_TAB),
        "Backquote" => Some(Key::KEY_GRAVE),
        "Minus" => Some(Key::KEY_MINUS),
        "Equal" => Some(Key::KEY_EQUAL),
        "BracketLeft" => Some(Key::KEY_LEFTBRACE),
        "BracketRight" => Some(Key::KEY_RIGHTBRACE),
        "Backslash" => Some(Key::KEY_BACKSLASH),
        "Semicolon" => Some(Key::KEY_SEMICOLON),
        "Quote" => Some(Key::KEY_APOSTROPHE),
        "Comma" => Some(Key::KEY_COMMA),
        "Period" => Some(Key::KEY_DOT),
        "Slash" => Some(Key::KEY_SLASH),
        "Escape" => Some(Key::KEY_ESC),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn evdev_binding_matches(held: &HashSet<evdev::KeyCode>, binding: &PttBinding) -> bool {
    use evdev::KeyCode as Key;
    if binding.ctrl && !held.contains(&Key::KEY_LEFTCTRL) && !held.contains(&Key::KEY_RIGHTCTRL) {
        return false;
    }
    if binding.alt && !held.contains(&Key::KEY_LEFTALT) && !held.contains(&Key::KEY_RIGHTALT) {
        return false;
    }
    if binding.shift && !held.contains(&Key::KEY_LEFTSHIFT) && !held.contains(&Key::KEY_RIGHTSHIFT)
    {
        return false;
    }
    if let Some(target) = js_code_to_evdev_key(&binding.code) {
        held.contains(&target)
    } else {
        false
    }
}

#[cfg(target_os = "linux")]
fn evdev_binding_held(held: &HashSet<evdev::KeyCode>, binding: &PttBinding) -> bool {
    use evdev::KeyCode as Key;
    if !binding.ctrl && !binding.alt && !binding.shift {
        return evdev_binding_matches(held, binding);
    }
    if binding.ctrl && !held.contains(&Key::KEY_LEFTCTRL) && !held.contains(&Key::KEY_RIGHTCTRL) {
        return false;
    }
    if binding.alt && !held.contains(&Key::KEY_LEFTALT) && !held.contains(&Key::KEY_RIGHTALT) {
        return false;
    }
    if binding.shift && !held.contains(&Key::KEY_LEFTSHIFT) && !held.contains(&Key::KEY_RIGHTSHIFT)
    {
        return false;
    }
    // Hold mode: the modifiers alone keep it open once the trigger started
    // it, as the window's own keys do (VoiceKeys.svelte `shouldStopPtt`)
    true
}

#[cfg(target_os = "linux")]
fn find_evdev_keyboards() -> Vec<evdev::Device> {
    use evdev::KeyCode as Key;
    evdev::enumerate()
        .filter_map(|(path, dev)| {
            if dev
                .supported_keys()
                .is_some_and(|keys| keys.contains(Key::KEY_SPACE))
            {
                tracing::debug!("Global PTT: found keyboard {:?}", path);
                Some(dev)
            } else {
                None
            }
        })
        .collect()
}

/// How often the input folder is looked at for a keyboard that came or went.
#[cfg(target_os = "linux")]
const FOLDER_LOOK: Duration = Duration::from_secs(1);

/// How long after a new device's file its rights are set, at the latest.
#[cfg(target_os = "linux")]
const RIGHTS_AFTER: Duration = Duration::from_secs(1);

/// When a device last came into or went from the input folder.
#[cfg(target_os = "linux")]
fn input_folder_time() -> Option<std::time::SystemTime> {
    std::fs::metadata("/dev/input").ok()?.modified().ok()
}

/// Whether to look for keyboards again, the last look being at `last`: when the input folder
/// changed (seen at `changed`), and once more a moment later, because the rights on a new device
/// are set after its file is there, which does not change the folder. Every 30 s besides.
#[cfg(target_os = "linux")]
fn rescan_due(now: Instant, last: Instant, changed: Option<Instant>) -> bool {
    let not_since = |at: Instant| now >= at && last < at;
    now.duration_since(last) > Duration::from_secs(30)
        || changed.is_some_and(|at| not_since(at) || not_since(at + RIGHTS_AFTER))
}

#[cfg(target_os = "linux")]
fn run_evdev_loop(
    mut devices: Vec<evdev::Device>,
    handle: &tauri::AppHandle,
    ptt_binding: &Arc<std::sync::RwLock<PttBinding>>,
    ptt_hold_mode: &Arc<AtomicBool>,
    mute_binding: &Arc<std::sync::RwLock<Option<PttBinding>>>,
    deafen_binding: &Arc<std::sync::RwLock<Option<PttBinding>>>,
) {
    use evdev::{EventSummary, KeyCode as Key};
    use std::os::unix::io::AsRawFd;

    let mut mute_active = false;
    let mut deafen_active = false;
    let update_toggles = |held: &HashSet<Key>, mute_active: &mut bool, deafen_active: &mut bool| {
        let m = mute_binding.read().unwrap_or_else(|p| p.into_inner());
        let m_match = m.as_ref().is_some_and(|b| evdev_binding_matches(held, b));
        drop(m);
        check_toggle_hotkey(handle, m_match, mute_active, "toggle-mute-request");
        let d = deafen_binding.read().unwrap_or_else(|p| p.into_inner());
        let d_match = d.as_ref().is_some_and(|b| evdev_binding_matches(held, b));
        drop(d);
        check_toggle_hotkey(handle, d_match, deafen_active, "toggle-deafen-request");
    };

    // Is the PTT binding still down, by the rule of the current mode?
    let ptt_still_held = |held: &HashSet<Key>| {
        let b = ptt_binding.read().unwrap_or_else(|p| p.into_inner());
        if ptt_hold_mode.load(Ordering::Relaxed) {
            evdev_binding_held(held, &b)
        } else {
            evdev_binding_matches(held, &b)
        }
    };

    // Set all devices to non-blocking mode via fcntl
    for dev in &devices {
        unsafe {
            libc::fcntl(dev.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        }
    }

    let mut held_keys: HashSet<Key> = HashSet::new();
    let mut ptt_active = false;
    let ptt = spawn_ptt_worker(handle.clone());
    let mut last_enum = Instant::now();
    let mut needs_reenumerate = false;
    // The input folder as last looked at, and when it was last seen to have changed
    let mut folder = (Instant::now(), input_folder_time());
    let mut folder_changed = None;
    // fds that returned ENODEV this iteration (device unplugged)
    let mut dead_fds: Vec<std::os::fd::RawFd> = Vec::new();

    loop {
        // Build poll fds for all devices
        let mut fds: Vec<libc::pollfd> = devices
            .iter()
            .map(|d| libc::pollfd {
                fd: d.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();

        // Wait for events (100ms timeout to avoid busy-spinning)
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 100);
        }

        for dev in devices.iter_mut() {
            let fd = dev.as_raw_fd();
            match dev.fetch_events() {
                Ok(events) => {
                    for event in events {
                        if let EventSummary::Key(_, key, value) = event.destructure() {
                            match value {
                                1 => {
                                    // Key press
                                    held_keys.insert(key);
                                    update_toggles(
                                        &held_keys,
                                        &mut mute_active,
                                        &mut deafen_active,
                                    );
                                    let b = ptt_binding.read().unwrap_or_else(|p| p.into_inner());
                                    let matches = evdev_binding_matches(&held_keys, &b);
                                    drop(b);

                                    if matches && !ptt_active {
                                        ptt_active = true;
                                        hook_edge(&ptt, true);
                                    }
                                }
                                0 => {
                                    // Key release
                                    held_keys.remove(&key);
                                    update_toggles(
                                        &held_keys,
                                        &mut mute_active,
                                        &mut deafen_active,
                                    );
                                    if !ptt_still_held(&held_keys) && ptt_active {
                                        ptt_active = false;
                                        hook_edge(&ptt, false);
                                    }
                                }
                                _ => {} // Repeat (2), ignore
                            }
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    if e.raw_os_error() == Some(libc::ENODEV) {
                        tracing::info!("Keyboard device removed, will re-enumerate");
                        dead_fds.push(fd);
                        needs_reenumerate = true;
                    } else {
                        tracing::warn!("evdev error: {e}");
                    }
                }
            }
        }

        // Drop unplugged devices now. Keeping a dead fd makes poll() return
        // immediately (POLLHUP) forever: 100% CPU and a log line per spin
        // until a replacement keyboard shows up.
        let mut devices_changed = !dead_fds.is_empty();
        if !dead_fds.is_empty() {
            devices.retain(|d| !dead_fds.contains(&d.as_raw_fd()));
            dead_fds.clear();
        }

        let now = Instant::now();
        if now.duration_since(folder.0) >= FOLDER_LOOK {
            let time = input_folder_time();
            if time != folder.1 {
                folder_changed = Some(now);
            }
            folder = (now, time);
        }
        if needs_reenumerate || rescan_due(now, last_enum, folder_changed) {
            let new_devs = find_evdev_keyboards();
            if !new_devs.is_empty() {
                devices = new_devs;
                for dev in &devices {
                    unsafe {
                        libc::fcntl(dev.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
                    }
                }
                tracing::debug!("Re-enumerated {} keyboard devices", devices.len());
                devices_changed = true;
            }
            needs_reenumerate = false;
            last_enum = now;
        }

        // A release can go missing with a device: a second keyboard unplugged
        // while the key is down, or a release queued on an fd the re-scan just
        // replaced. Either leaves the microphone open until the key is pressed
        // again, so ask the kernel what is down now instead (H4-06). No
        // keyboard left reads as nothing held, which lets go too.
        if devices_changed {
            held_keys = devices
                .iter()
                .filter_map(|d| d.get_key_state().ok())
                .flat_map(|keys| keys.iter().collect::<Vec<_>>())
                .collect();
            update_toggles(&held_keys, &mut mute_active, &mut deafen_active);
            if ptt_active && !ptt_still_held(&held_keys) {
                ptt_active = false;
                hook_edge(&ptt, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn binding(code: &str, ctrl: bool, alt: bool, shift: bool) -> PttBinding {
        PttBinding {
            code: code.to_string(),
            ctrl,
            alt,
            shift,
        }
    }

    // ── Hold mode: the modifiers keep it open, only the full combo opens it ──

    #[test]
    fn hold_mode_keeps_ptt_while_the_modifier_is_held() {
        // Binding: Ctrl+Space
        let b = binding("Space", true, false, false);

        // Space released, Ctrl still down: still talking ("Hold modifier to
        // talk" in the settings) — but Ctrl alone never starts it, because
        // the press path asks `matches`, not `held`
        let held: HashSet<&str> = ["ControlLeft"].into();
        assert!(binding_held(&held, &b));
        assert!(!binding_matches(&held, &b));

        // Ctrl released: stop
        let held: HashSet<&str> = ["Space"].into();
        assert!(!binding_held(&held, &b));
    }

    #[test]
    fn held_no_modifiers_delegates_to_matches() {
        // Binding: just Space (no modifiers)
        let b = binding("Space", false, false, false);

        let held: HashSet<&str> = ["Space"].into();
        assert!(binding_held(&held, &b));

        let held: HashSet<&str> = ["ControlLeft"].into();
        assert!(!binding_held(&held, &b));
    }

    #[test]
    fn held_missing_modifier_returns_false() {
        // Binding: Ctrl+Alt+Space
        let b = binding("Space", true, true, false);

        // Only Ctrl + Space (missing Alt) → false
        let held: HashSet<&str> = ["ControlLeft", "Space"].into();
        assert!(!binding_held(&held, &b));
    }

    /// A binding made with AltGr is written as Ctrl+Alt by the page; Windows sends a Ctrl of its
    /// own along. That one is the Ctrl of no other binding: € is AltGr+E on a German keyboard.
    #[test]
    fn the_ctrl_of_altgr_counts_with_alt_only() {
        let held: HashSet<&str> = [ALT_GR, "AltRight", "KeyE"].into();
        assert!(binding_matches(&held, &binding("KeyE", true, true, false)));
        assert!(!binding_matches(
            &held,
            &binding("KeyE", true, false, false)
        ));
        assert!(!binding_matches(
            &held,
            &binding("ControlLeft", false, false, false)
        ));
        assert!(binding_matches(
            &held,
            &binding("AltRight", false, false, false)
        ));
    }

    /// The X11 hook's keys have the page's names.
    #[cfg(not(target_os = "windows"))]
    #[test]
    fn the_x11_hook_names_the_keys_as_the_page_does() {
        for (key, code) in [
            (rdev::Key::BackQuote, "Backquote"),
            (rdev::Key::AltGr, "AltRight"),
            (rdev::Key::Alt, "AltLeft"),
            (rdev::Key::Num0, "Digit0"),
            (rdev::Key::Dot, "Period"),
            (rdev::Key::ControlRight, "ControlRight"),
        ] {
            assert_eq!(code_of(key), Some(code));
            assert!(is_valid_key_code(code));
        }
        assert_eq!(code_of(rdev::Key::UpArrow), None);
    }

    // ── What the hook heard ──

    #[test]
    fn the_talk_key_has_one_edge_down_and_one_up() {
        let talk = binding("Space", true, false, false);
        let mut heard = Heard::default();
        assert_eq!(heard.key("Space", true, &talk, false), None);
        assert_eq!(heard.key("Space", false, &talk, false), None);
        assert_eq!(heard.key("ControlLeft", true, &talk, false), None);
        assert_eq!(heard.key("Space", true, &talk, false), Some(true));
        // The keyboard repeats a held key
        assert_eq!(heard.key("Space", true, &talk, false), None);
        assert_eq!(heard.key("Space", false, &talk, false), Some(false));
        assert_eq!(heard.key("Space", false, &talk, false), None);
        // Hold mode: the modifier alone keeps it
        assert_eq!(heard.key("Space", true, &talk, true), Some(true));
        assert_eq!(heard.key("Space", false, &talk, true), None);
        assert_eq!(heard.key("ControlLeft", false, &talk, true), Some(false));
    }

    /// The talk key pressed in our window and let go in another program (Windows): the hook hears
    /// only the release. The press after it was taken for the same hold, and nobody heard it.
    #[test]
    fn a_window_hold_let_go_outside_leaves_the_next_press_alone() {
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        assert!(gate.focus_lost(VoiceMode::Ptt, true, t0));
        gate.let_go_unheard(at(t0, 700));
        assert!(gate.edge(true, at(t0, 2000)), "a new press was refused");
        // Control: with nothing carried, a release the hook cannot place says nothing
        let mut gate = HookGate::new();
        gate.let_go_unheard(t0);
        assert!(!gate.focus_lost(VoiceMode::Ptt, false, at(t0, 10)));
        assert!(gate.edge(true, at(t0, 20)));
    }

    // ── The worker's edges (dive 6 F3) ──

    /// In voice activation or always-on the capture is the mode's: the push-to-talk key's
    /// release (Space by default, typed in any window) closed it at every space, and the UI
    /// reopened it (dive 6 F3).
    #[test]
    fn a_release_closes_the_microphone_only_in_push_to_talk() {
        assert_eq!(key_edge(false, VoiceMode::Vad, true), KeyEdge::Skip);
        assert_eq!(key_edge(false, VoiceMode::AlwaysOn, true), KeyEdge::Skip);
        // Controls: push-to-talk opens on the press in a call and closes on the release
        assert_eq!(key_edge(true, VoiceMode::Ptt, true), KeyEdge::Open);
        assert_eq!(key_edge(false, VoiceMode::Ptt, true), KeyEdge::Close);
        assert_eq!(key_edge(true, VoiceMode::Vad, true), KeyEdge::Skip);
        assert_eq!(key_edge(true, VoiceMode::Ptt, false), KeyEdge::Skip);
    }

    /// A push-to-talk key held in the window when it loses focus: its release goes to the
    /// other window, and where the hook did not see the press nothing let go (dive 6 F2).
    #[test]
    fn the_window_losing_focus_lets_go_of_a_held_key() {
        // Whether the hook saw the press or not: it may not hear the release (review F2-R1)
        assert!(focus_loss_releases(VoiceMode::Ptt, true));
        // Controls: voice activation holds for the mode, not for a key; nothing held,
        // nothing to let go
        assert!(!focus_loss_releases(VoiceMode::Vad, true));
        assert!(!focus_loss_releases(VoiceMode::AlwaysOn, true));
        assert!(!focus_loss_releases(VoiceMode::Ptt, false));
    }

    // ── A hold carried through a focus change (L-4) ──
    //
    // Under X11 the hook heard the focus hand-over as the key going up and down again a
    // millisecond apart (Xwayland lets go of held keys as the keyboard leaves a window and
    // presses them as it enters the next), and that press opened the microphone the focus
    // loss had just closed: results/linux-g5-app.log, "PTT pressed" 1 ms after the release.

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn a_hold_carried_through_a_focus_change_needs_a_new_press() {
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        // Space down in the app window: the hook hears it
        assert!(gate.edge(true, t0));
        // The window loses focus with the key still held: it lets go
        assert!(gate.focus_lost(VoiceMode::Ptt, true, at(t0, 2700)));
        // The hand-over reaches the hook: the key up, then down, 1 ms apart
        assert!(
            gate.edge(false, at(t0, 2701)),
            "a release always goes through"
        );
        assert!(
            !gate.edge(true, at(t0, 2702)),
            "the carried hold came back on"
        );
        // The person lets go 4.6 s later, and presses again: that one is theirs
        assert!(gate.edge(false, at(t0, 7300)));
        assert!(
            gate.edge(true, at(t0, 7600)),
            "a new press after the carry was refused"
        );
        // And from then on the key works as ever
        assert!(gate.edge(false, at(t0, 8000)));
        assert!(gate.edge(true, at(t0, 8001)));
    }

    #[test]
    fn a_hand_over_heard_before_the_focus_loss_is_carried_too() {
        // The hook's key-up came first and its worker already let go, so the window finds
        // nobody holding; the key-down still to come is the same hold
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.edge(false, at(t0, 3000)));
        assert!(!gate.focus_lost(VoiceMode::Ptt, false, at(t0, 3001)));
        assert!(
            !gate.edge(true, at(t0, 3002)),
            "the carried hold came back on"
        );
        // Both edges before the focus loss: the press opened, the focus loss closes it and
        // the next press has to be a new one
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.edge(false, at(t0, 3000)));
        assert!(gate.edge(true, at(t0, 3001)));
        assert!(gate.focus_lost(VoiceMode::Ptt, true, at(t0, 3002)));
        assert!(gate.edge(false, at(t0, 6000)));
        assert!(gate.edge(true, at(t0, 6400)));
    }

    #[test]
    fn a_window_hold_the_hook_never_saw_comes_back_only_by_a_new_press() {
        // A Wayland window's key the X11 hook does not hear: the press it hears as an X
        // window takes the keyboard is the same hold, not a new one
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.edge(false, at(t0, 500)));
        assert!(gate.focus_lost(VoiceMode::Ptt, true, at(t0, 60_000)));
        assert!(!gate.edge(true, at(t0, 60_001)));
        assert!(gate.edge(false, at(t0, 62_000)));
        assert!(gate.edge(true, at(t0, 62_500)));
    }

    #[test]
    fn a_focus_loss_with_nothing_held_leaves_the_next_press_alone() {
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.edge(false, at(t0, 400)));
        assert!(!gate.focus_lost(VoiceMode::Ptt, false, at(t0, 5000)));
        assert!(gate.edge(true, at(t0, 5001)));
        // Voice activation holds for the mode, not for a key: nothing is carried
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(!gate.focus_lost(VoiceMode::Vad, true, at(t0, 100)));
        assert!(gate.edge(false, at(t0, 101)));
        assert!(gate.edge(true, at(t0, 102)));
    }

    /// The hand-over's press comes long after its release when the keyboard passes through a
    /// surface the hook does not hear (a switcher, a Wayland window) before an X window takes
    /// it: still the carried hold, whichever came first, the release or the focus loss
    /// (review of L-4, v1).
    #[test]
    fn a_hand_over_whose_press_comes_late_is_still_the_carried_hold() {
        let t0 = Instant::now();
        // The focus loss first, the release 1 ms after it, the press 400 ms later
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.focus_lost(VoiceMode::Ptt, true, at(t0, 2700)));
        assert!(gate.edge(false, at(t0, 2701)));
        assert!(
            !gate.edge(true, at(t0, 3100)),
            "the carried hold came back on"
        );
        // The person lets go and presses again: theirs
        assert!(gate.edge(false, at(t0, 5000)));
        assert!(gate.edge(true, at(t0, 5300)));
        // The release first, the focus loss 1 ms after it, the press 400 ms later
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.edge(false, at(t0, 2999)));
        assert!(!gate.focus_lost(VoiceMode::Ptt, false, at(t0, 3000)));
        assert!(
            !gate.edge(true, at(t0, 3400)),
            "the carried hold came back on"
        );
        assert!(gate.edge(false, at(t0, 5000)));
        assert!(gate.edge(true, at(t0, 5300)));
    }

    /// A hook release within a hand-over before the focus loss is the hand-over's, so the
    /// press after it, however late, needs a release of its own first. A tap let go just then
    /// costs one press: the price of v1, and it fails closed.
    #[test]
    fn a_release_just_before_the_focus_loss_is_followed_by_a_press_that_needs_a_new_one() {
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.edge(false, at(t0, 100)));
        // Nobody holds by now (the worker let go at the release): carried all the same
        assert!(!gate.focus_lost(VoiceMode::Ptt, false, at(t0, 130)));
        assert!(
            !gate.edge(true, at(t0, 5000)),
            "a press after the hand-over's release opened the carried hold"
        );
        assert!(gate.edge(false, at(t0, 5200)));
        assert!(gate.edge(true, at(t0, 5500)), "a new press was refused");
        // Control: a release a hand-over and more before the focus loss carries nothing
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.edge(false, at(t0, 100)));
        assert!(!gate.focus_lost(VoiceMode::Ptt, false, at(t0, 151)));
        assert!(gate.edge(true, at(t0, 5000)));
    }

    /// A carried hold goes on through another hand-over between two windows that are not
    /// ours: its release, counted as the person's, is followed at once by its press.
    #[test]
    fn a_second_hand_over_during_a_carry_does_not_open_it() {
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(gate.focus_lost(VoiceMode::Ptt, true, at(t0, 1000)));
        assert!(gate.edge(false, at(t0, 1001)));
        assert!(!gate.edge(true, at(t0, 1002)));
        assert!(gate.edge(false, at(t0, 4000)));
        assert!(
            !gate.edge(true, at(t0, 4001)),
            "a hand-over between two other windows opened the carried hold"
        );
        assert!(gate.edge(false, at(t0, 6000)));
        assert!(gate.edge(true, at(t0, 6300)));
    }

    /// A hold only the hook saw (the worker took no press: not in a call yet) is carried too:
    /// the window has nothing to let go, and the hand-over's press must not open it.
    #[test]
    fn a_hold_only_the_hook_saw_is_carried() {
        let t0 = Instant::now();
        let mut gate = HookGate::new();
        assert!(gate.edge(true, t0));
        assert!(!gate.focus_lost(VoiceMode::Ptt, false, at(t0, 2000)));
        assert!(gate.edge(false, at(t0, 2001)));
        assert!(
            !gate.edge(true, at(t0, 2002)),
            "the hook's own hold came back on"
        );
    }

    /// The wiring: the hook's edges go through the gate (`hook_edge`), and the window's focus
    /// loss tells it (`focus_lost_lets_go`, which `window_lost_focus` asks first). The only
    /// test of the process's own gate.
    #[test]
    fn the_hook_and_the_window_both_go_through_the_gate() {
        use std::sync::atomic::AtomicU8;
        *hook_gate() = HookGate::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
        let mode = AtomicU8::new(VoiceMode::Ptt as u8);
        let user = AtomicBool::new(false);
        hook_edge(&tx, true);
        assert_eq!(rx.try_recv(), Ok(true));
        user.store(true, Ordering::Relaxed);
        assert!(focus_lost_lets_go(&mode, &user), "the window kept the hold");
        hook_edge(&tx, false);
        assert_eq!(rx.try_recv(), Ok(false));
        hook_edge(&tx, true);
        assert!(
            rx.try_recv().is_err(),
            "the hand-over's press reached the worker"
        );
        // MISS-1 (rc.8): held in a game, let go in our window, which the Windows hook does not
        // hear. The window losing the keyboard then carried a hold nobody had any more
        *hook_gate() = HookGate::new();
        user.store(false, Ordering::Relaxed);
        hook_edge(&tx, true);
        assert_eq!(rx.try_recv(), Ok(true));
        window_got_focus();
        assert!(!focus_lost_lets_go(&mode, &user));
        assert!(
            HOOK_FORGETS.swap(false, Ordering::Relaxed),
            "the hook keeps the key as held"
        );
        hook_edge(&tx, true);
        assert_eq!(rx.try_recv(), Ok(true), "the next press was refused");
        // The same with the share's pop-out, where no page hears the key: the hold ends, and
        // nothing is carried that only a release over the pop-out could answer
        *hook_gate() = HookGate::new();
        hook_edge(&tx, true);
        assert_eq!(rx.try_recv(), Ok(true));
        user.store(true, Ordering::Relaxed);
        assert!(popout_ends_hold(&mode, &user), "the microphone stays open");
        assert!(HOOK_FORGETS.swap(false, Ordering::Relaxed));
        user.store(false, Ordering::Relaxed);
        hook_edge(&tx, true);
        assert_eq!(rx.try_recv(), Ok(true), "the next press was refused");
        // Pressed in the window and let go over the pop-out
        *hook_gate() = HookGate::new();
        user.store(true, Ordering::Relaxed);
        assert!(focus_lost_lets_go(&mode, &user));
        popout_ends_hold(&mode, &user);
        assert!(HOOK_FORGETS.swap(false, Ordering::Relaxed));
        user.store(false, Ordering::Relaxed);
        hook_edge(&tx, true);
        assert_eq!(rx.try_recv(), Ok(true), "the next press was refused");
        *hook_gate() = HookGate::new();

        let src = include_str!("global_keys.rs");
        let at = src
            .find("pub fn window_lost_focus(")
            .expect("window_lost_focus");
        let body = &src[at..];
        let body = &body[..body.find("\n}\n").expect("its end")];
        let ask = body
            .find("if focus_lost_lets_go(")
            .expect("the gate is not asked");
        assert!(
            ask < body.find("let_go(handle)").expect("the release"),
            "the window lets go before the gate hears of it"
        );
        assert!(
            !body.contains("focus_loss_releases("),
            "the gate is bypassed"
        );
    }

    /// NAT-6 (rc.8): a keyboard that came back (a KVM switch, a sleeping Bluetooth one) was found
    /// at the next 30 s look only.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_device_is_looked_for_at_once_and_a_moment_later() {
        let t0 = Instant::now();
        assert!(!rescan_due(at(t0, 5000), t0, None));
        // The folder changed at 5 s: now, then once its rights are set, then no more
        let changed = Some(at(t0, 5000));
        assert!(rescan_due(at(t0, 5000), t0, changed));
        assert!(!rescan_due(at(t0, 5100), at(t0, 5000), changed));
        assert!(rescan_due(at(t0, 6000), at(t0, 5000), changed));
        assert!(!rescan_due(at(t0, 6100), at(t0, 6000), changed));
        assert!(!rescan_due(at(t0, 30_000), at(t0, 6000), changed));
        // The net
        assert!(rescan_due(at(t0, 36_001), at(t0, 6000), changed));
    }

    // ── evdev_binding_held (Linux only) ──

    #[cfg(target_os = "linux")]
    #[test]
    fn evdev_hold_mode_keeps_ptt_while_the_modifier_is_held() {
        use evdev::KeyCode as Key;
        let b = binding("Space", true, false, false);

        let held: HashSet<Key> = [Key::KEY_LEFTCTRL].into();
        assert!(evdev_binding_held(&held, &b));
        assert!(!evdev_binding_matches(&held, &b));

        let held: HashSet<Key> = [Key::KEY_SPACE].into();
        assert!(!evdev_binding_held(&held, &b));
    }
}

/// "Help hold keys for text channels" switched: every open connection offers to hold
/// keys, or stops (`GroupKeying::set_volunteer`). The setting itself is saved by
/// `set_config_bool`; the next connection reads it from there.
#[tauri::command]
pub async fn set_help_hold_keys(
    state: State<'_, AppState>,
    app_handle: tauri::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    let links: Vec<crate::gk_net::GkLink> = state
        .connections
        .read()
        .await
        .iter()
        .map(|(server, c)| crate::gk_net::GkLink::of(&app_handle, server, c))
        .collect();
    for link in &links {
        crate::gk_net::set_volunteer(link, enabled).await;
    }
    Ok(())
}

/// Check if a JS KeyboardEvent.code string is a recognized key code.
fn is_valid_key_code(code: &str) -> bool {
    matches!(
        code,
        "Space"
            | "Tab"
            | "Escape"
            | "CapsLock"
            | "KeyA"
            | "KeyB"
            | "KeyC"
            | "KeyD"
            | "KeyE"
            | "KeyF"
            | "KeyG"
            | "KeyH"
            | "KeyI"
            | "KeyJ"
            | "KeyK"
            | "KeyL"
            | "KeyM"
            | "KeyN"
            | "KeyO"
            | "KeyP"
            | "KeyQ"
            | "KeyR"
            | "KeyS"
            | "KeyT"
            | "KeyU"
            | "KeyV"
            | "KeyW"
            | "KeyX"
            | "KeyY"
            | "KeyZ"
            | "Digit0"
            | "Digit1"
            | "Digit2"
            | "Digit3"
            | "Digit4"
            | "Digit5"
            | "Digit6"
            | "Digit7"
            | "Digit8"
            | "Digit9"
            | "F1"
            | "F2"
            | "F3"
            | "F4"
            | "F5"
            | "F6"
            | "F7"
            | "F8"
            | "F9"
            | "F10"
            | "F11"
            | "F12"
            | "ShiftLeft"
            | "ShiftRight"
            | "ControlLeft"
            | "ControlRight"
            | "AltLeft"
            | "AltRight"
            | "Backquote"
            | "Minus"
            | "Equal"
            | "BracketLeft"
            | "BracketRight"
            | "Backslash"
            | "Semicolon"
            | "Quote"
            | "Comma"
            | "Period"
            | "Slash"
    )
}

/// Parse a PTT binding string like "Ctrl+Space" or "ControlLeft" into a PttBinding.
pub(crate) fn parse_ptt_binding(binding_str: &str) -> Option<crate::app_state::PttBinding> {
    let parts: Vec<&str> = binding_str.split('+').collect();
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut key_code = "";

    for part in &parts {
        match *part {
            "Ctrl" => ctrl = true,
            "Alt" => alt = true,
            "Shift" => shift = true,
            code => key_code = code,
        }
    }

    if !is_valid_key_code(key_code) {
        return None;
    }

    Some(crate::app_state::PttBinding {
        ctrl,
        alt,
        shift,
        code: key_code.to_string(),
    })
}

/// Change the PTT key binding. Updates both settings and the shared binding for the global key listener.
#[tauri::command]
pub async fn set_ptt_key(state: State<'_, AppState>, key_code: String) -> Result<(), String> {
    // Parse and validate the binding
    let binding = parse_ptt_binding(&key_code)
        .ok_or_else(|| format!("Unsupported key binding: {key_code}"))?;

    // Update the shared PttBinding for the global key listener
    {
        let mut ptt = state.ptt_binding.write().unwrap();
        *ptt = binding;
    }

    // Persist to config
    {
        let mut config = state.config();
        config.ptt_key = key_code.clone();
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }

    tracing::info!("PTT key changed to: {key_code}");
    Ok(())
}

/// Shared logic for the optional global toggle hotkeys (empty string = unbind).
fn set_toggle_key(
    binding_slot: &std::sync::RwLock<Option<crate::app_state::PttBinding>>,
    key_code: &str,
) -> Result<Option<String>, String> {
    if key_code.is_empty() {
        *binding_slot.write().unwrap() = None;
        return Ok(None);
    }
    let binding = parse_ptt_binding(key_code)
        .ok_or_else(|| format!("Unsupported key binding: {key_code}"))?;
    *binding_slot.write().unwrap() = Some(binding);
    Ok(Some(key_code.to_string()))
}

/// Set (or clear, with an empty string) the global mute-toggle hotkey.
#[tauri::command]
pub fn set_mute_key(state: State<'_, AppState>, key_code: String) -> Result<(), String> {
    let stored = set_toggle_key(&state.mute_binding, &key_code)?;
    let mut config = state.config();
    config.mute_key = stored;
    if let Err(e) = crate::config::save_config(&config) {
        tracing::warn!("Failed to save config: {e}");
    }
    Ok(())
}

/// Set (or clear, with an empty string) the global deafen-toggle hotkey.
#[tauri::command]
pub fn set_deafen_key(state: State<'_, AppState>, key_code: String) -> Result<(), String> {
    let stored = set_toggle_key(&state.deafen_binding, &key_code)?;
    let mut config = state.config();
    config.deafen_key = stored;
    if let Err(e) = crate::config::save_config(&config) {
        tracing::warn!("Failed to save config: {e}");
    }
    Ok(())
}

/// Set PTT hold mode. When true, for combo bindings (e.g. Ctrl+Space), holding the modifier
/// keeps PTT active after releasing the trigger key. When false, releasing the trigger key
/// immediately stops PTT.
#[tauri::command]
pub async fn set_ptt_hold_mode(state: State<'_, AppState>, hold_mode: bool) -> Result<(), String> {
    state.ptt_hold_mode.store(hold_mode, Ordering::Relaxed);
    {
        let mut config = state.config();
        config.ptt_hold_mode = hold_mode;
        if let Err(e) = crate::config::save_config(&config) {
            tracing::warn!("Failed to save config: {e}");
        }
    }
    tracing::info!("PTT hold mode set to: {hold_mode}");
    Ok(())
}
