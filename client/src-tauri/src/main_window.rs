//! Whether the main window is on screen, neither minimized nor hidden to the tray, told to its
//! page as `window-shown` each time that changes: WebView2 keeps a minimized or tray-hidden
//! window's page "visible", so the page's own `visibilityState` cannot say it
//! (`stores/page-shown.ts` joins the two; the camera tiles watch nothing while it is false).
//! `raise` brings it there.

use std::sync::atomic::{AtomicU8, Ordering};

/// What the page was last told: nothing yet, shown, or not.
static TOLD: AtomicU8 = AtomicU8::new(UNTOLD);

const UNTOLD: u8 = 0;
const SHOWN: u8 = 1;
const NOT_SHOWN: u8 = 2;

/// Whether a window is on screen: shown and not minimized.
fn on_screen(visible: bool, minimized: bool) -> bool {
    visible && !minimized
}

/// Whether `shown` is news after what `told` holds; `told` then holds it.
fn news(told: &AtomicU8, shown: bool) -> bool {
    let now = if shown { SHOWN } else { NOT_SHOWN };
    told.swap(now, Ordering::Relaxed) != now
}

/// The main window may have changed (resized, moved, focused, or hidden or shown by the tray):
/// its page hears `window-shown` when being on screen changed. Called on the main thread.
pub(crate) fn changed(app: &tauri::AppHandle) {
    use tauri::{Emitter, Manager};
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let shown = on_screen(
        window.is_visible().unwrap_or(true),
        window.is_minimized().unwrap_or(false),
    );
    if news(&TOLD, shown) {
        tracing::debug!(shown, "main window on screen");
        let _ = window.emit_to(
            "main",
            "window-shown",
            serde_json::json!({ "shown": shown }),
        );
    }
}

/// Brings the main window to the front, from the tray or minimized.
pub(crate) fn raise(app: &tauri::AppHandle) {
    use tauri::Manager;
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    changed(app);
}

/// A notification was clicked: the page knows which conversation it was about, and opens it.
#[tauri::command]
pub(crate) fn raise_main_window(app: tauri::AppHandle) {
    raise(&app);
}

#[cfg(test)]
mod tests;
