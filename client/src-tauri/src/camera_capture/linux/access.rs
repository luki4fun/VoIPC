//! Where the Linux camera's nodes come from, and the refusals before any opens: outside a
//! sandbox the session's own PipeWire (VoIPC's camera button is the consent, and GNOME's camera
//! privacy switch is honoured here, since only its portal would check it), inside one (Flatpak,
//! Snap) the xdg camera portal, and in a lane's test build (cargo feature `test-camera`) a named
//! node of the session, so a stand-in source needs no portal; a release build has no such path.

use std::os::fd::OwnedFd;

use tracing::{info, warn};

/// Where the camera nodes are.
pub(super) enum Remote {
    /// The session's own PipeWire: every camera node it has.
    Session,
    /// The portal's PipeWire remote: only the cameras the person allowed.
    Portal(OwnedFd),
    /// The session's PipeWire, one node by name (`VOIPC_TEST_CAMERA_NODE`, test builds).
    #[cfg_attr(not(feature = "test-camera"), allow(dead_code))]
    Named(String),
}

/// The words for a camera the system's privacy settings keep off.
pub(super) const LOCKED: &str =
    "Camera access is off in your system's privacy settings (Settings › Privacy › Camera).";

/// The words for a portal that refused: the person said no, the desktop remembered an earlier
/// no, or it would not show its question.
pub(super) const REFUSED: &str = "The camera was refused. If you were not asked, allow it in \
     your system's privacy settings (Settings › Privacy › Camera).";

/// Where this app reaches its cameras, once the system lets it.
pub(super) async fn remote() -> Result<Remote, String> {
    if let Some(node) = test_node() {
        warn!(
            node,
            "camera: the test build's node, not the session's cameras"
        );
        return Ok(Remote::Named(node));
    }
    if in_sandbox() {
        info!("camera: in a sandbox, through the camera portal");
        return portal().await.map(Remote::Portal);
    }
    info!("camera: through the session's PipeWire");
    let locked = tauri::async_runtime::spawn_blocking(locked_down)
        .await
        .unwrap_or(false);
    if locked {
        return Err(LOCKED.into());
    }
    Ok(Remote::Session)
}

/// Whether this app runs in a sandbox ([`sandboxed`], asked of this process).
pub(super) fn in_sandbox() -> bool {
    let snap = std::env::var_os("SNAP").map(std::path::PathBuf::from);
    let exe = std::env::current_exe().ok();
    sandboxed(
        std::path::Path::new("/.flatpak-info").exists(),
        in_snap(snap.as_deref(), exe.as_deref()),
    )
}

/// Whether this app is a snap's own program: `$SNAP` names a snap and our executable is inside
/// it. A program a snap only started (an AppImage opened from a snap browser's downloads, from
/// a terminal inside a snap editor) inherits `$SNAP` and is no snap: it reads the session's
/// PipeWire as any installed app does, where the portal's answer for it was "no camera".
/// `$SNAP` with no executable path to check is taken as a snap.
pub(super) fn in_snap(snap: Option<&std::path::Path>, exe: Option<&std::path::Path>) -> bool {
    match (snap, exe) {
        (Some(snap), Some(exe)) => exe.starts_with(snap),
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Whether this app runs in a sandbox that hides the session's cameras: Flatpak (its
/// `/.flatpak-info`) or Snap (`$SNAP`).
pub(super) fn sandboxed(flatpak_info: bool, snap: bool) -> bool {
    flatpak_info || snap
}

/// Whether GNOME's camera privacy switch is off for every app: on a GNOME desktop
/// (`XDG_CURRENT_DESKTOP` names it, as Ubuntu's `ubuntu:GNOME` does) with
/// `org.gnome.desktop.privacy disable-camera` true. Its camera portal refuses then, and so do we.
pub(super) fn camera_locked(desktop: &str, setting: Option<&str>) -> bool {
    let gnome = desktop
        .split(':')
        .any(|d| d.trim().eq_ignore_ascii_case("GNOME"));
    gnome && setting.is_some_and(|s| s.trim() == "true")
}

/// [`camera_locked`] for this session: its desktop, and the setting as `gsettings` reads it
/// (no `gsettings`, no schema: not locked).
pub(super) fn locked_down() -> bool {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !camera_locked(&desktop, Some("true")) {
        return false;
    }
    let setting = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.privacy", "disable-camera"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok());
    let locked = camera_locked(&desktop, setting.as_deref());
    if locked {
        warn!("camera: GNOME's camera privacy switch is off");
    }
    locked
}

/// The test build's node, when it is asked for one.
fn test_node() -> Option<String> {
    #[cfg(feature = "test-camera")]
    {
        std::env::var("VOIPC_TEST_CAMERA_NODE")
            .ok()
            .filter(|n| !n.is_empty())
    }
    #[cfg(not(feature = "test-camera"))]
    {
        None
    }
}

/// The portal's grant: it asks the person (once; the desktop remembers the answer) and hands
/// over the PipeWire remote with the cameras allowed. Every refusal is logged as the portal
/// gave it, and worded by its kind.
async fn portal() -> Result<OwnedFd, String> {
    use ashpd::desktop::camera::Camera;
    let camera = Camera::new().await.map_err(|e| {
        warn!("camera portal: {e:?}");
        format!("This desktop offers no camera portal ({e}).")
    })?;
    let present = camera.is_present().await.map_err(|e| {
        warn!("camera portal: is_present: {e:?}");
        format!("The camera portal did not answer ({e}).")
    })?;
    if !present {
        return Err(super::nodes::NONE_FOUND.into());
    }
    camera
        .request_access(Default::default())
        .await
        .and_then(|r| r.response())
        .map_err(|e| {
            warn!("camera portal: access: {e:?}");
            portal_words(&e)
        })?;
    camera
        .open_pipe_wire_remote(Default::default())
        .await
        .map_err(|e| {
            warn!("camera portal: remote: {e:?}");
            format!("The camera could not be opened ({e}).")
        })
}

/// The words for a portal that did not grant the camera, by how it refused: GNOME's privacy
/// switch answers `NotAllowed`; a remembered "no", or a dialog the desktop would not show,
/// answers Cancelled; anything else is the portal's own failure, said as it is.
pub(super) fn portal_words(e: &ashpd::Error) -> String {
    match e {
        ashpd::Error::Portal(ashpd::PortalError::NotAllowed(_)) => LOCKED.into(),
        ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => REFUSED.into(),
        other => format!("The camera portal failed ({other})."),
    }
}

#[cfg(test)]
mod tests;
