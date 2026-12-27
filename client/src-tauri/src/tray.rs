//! What closing the main window does, by whether the desktop shows our tray icon.

use std::sync::atomic::{AtomicBool, Ordering};

/// Whether the system tray was created. It is not where libappindicator is missing on Linux:
/// then there is no icon either.
static BUILT: AtomicBool = AtomicBool::new(false);

/// The tray icon was made.
pub(crate) fn built() {
    BUILT.store(true, Ordering::Relaxed);
}

/// What a click on the window's X does.
#[derive(Debug, PartialEq)]
pub(crate) enum OnClose {
    /// Hidden; the tray icon brings it back.
    ToTray,
    /// No icon to come back by, and a call goes on: the taskbar keeps the window.
    Minimize,
    Quit,
}

fn decide(icon_shown: bool, in_call: bool) -> OnClose {
    match (icon_shown, in_call) {
        (true, _) => OnClose::ToTray,
        (false, true) => OnClose::Minimize,
        (false, false) => OnClose::Quit,
    }
}

/// Asked at the moment of closing, so a tray extension switched on since the start counts.
pub(crate) async fn on_close(in_call: bool) -> OnClose {
    decide(BUILT.load(Ordering::Relaxed) && icon_shown().await, in_call)
}

/// Whether the desktop draws tray icons at all. GNOME without its extension does not, and the
/// icon is made without an error there.
#[cfg(target_os = "linux")]
async fn icon_shown() -> bool {
    let env = |name| std::env::var(name).unwrap_or_default();
    if !needs_watcher(&env("WAYLAND_DISPLAY"), &env("XDG_CURRENT_DESKTOP")) {
        return true;
    }
    let owned = async {
        let bus = ashpd::zbus::Connection::session().await?;
        ashpd::zbus::fdo::DBusProxy::new(&bus)
            .await?
            .name_has_owner("org.kde.StatusNotifierWatcher".try_into()?)
            .await
            .map_err(ashpd::zbus::Error::from)
    };
    match tokio::time::timeout(std::time::Duration::from_secs(1), owned).await {
        Ok(Ok(owned)) => owned,
        // Nobody to ask: as before, the icon counts as shown
        Ok(Err(e)) => {
            tracing::warn!("asking for the desktop's tray: {e}");
            true
        }
        Err(_) => true,
    }
}

#[cfg(not(target_os = "linux"))]
async fn icon_shown() -> bool {
    true
}

/// Whether a tray icon shows only through a StatusNotifier watcher. Under X11 the library falls
/// back to the old kind of icon, which i3, tint2 and the like draw; Wayland and GNOME do not.
#[cfg(target_os = "linux")]
fn needs_watcher(wayland_display: &str, desktop: &str) -> bool {
    !wayland_display.is_empty() || desktop.split(':').any(|d| d.eq_ignore_ascii_case("GNOME"))
}

#[cfg(test)]
mod tests;
