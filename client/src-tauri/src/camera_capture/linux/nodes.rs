//! Which PipeWire node to open as the camera, and in which mode: the camera nodes a remote shows
//! (`Video/Source` with the `Camera` role, never a screen cast or another app's stream), what
//! each one lists, and the choice: the one asked for, else the most preferred
//! (`priority.session`) of those sending a layout we read, at the mode `pick_mode` takes, as
//! Windows asks its cameras.

use pipewire::types::ObjectType;

use super::super::{pick_mode, CameraDevice, Mode, Want, GONE};
use super::pods::{Layout, Listed, NodeMode, READ};

/// The words when no camera node is there.
pub(super) const NONE_FOUND: &str = "No camera was found.";
/// The words for a camera that sends no layout we read (an IR camera's GREY, say).
pub(super) const NO_LAYOUT: &str = "This camera sends no picture format VoIPC can read.";

/// Whether a registry global is a camera: a node of class `Video/Source` with the `Camera` role
/// (the v4l2 and libcamera sources set both; a screen cast and any app's stream do not), as the
/// camera portal counts them. A `Video/Source` that shows no role at all counts by its name,
/// when it is one the session manager gives a camera device's node ([`device_node`]): a
/// PipeWire that keeps the role off the registry would else show no camera at all.
pub(super) fn is_camera(type_: &ObjectType, class: &str, role: &str, name: &str) -> bool {
    *type_ == ObjectType::Node
        && class == "Video/Source"
        && (role == "Camera" || (role.is_empty() && device_node(name)))
}

/// Whether `name` is a camera device's node as WirePlumber names them: its v4l2 monitor's
/// (`v4l2_input.…`) or its libcamera monitor's (`libcamera_input.…`). A screen cast is named
/// for its compositor, an app's stream for the app.
pub(super) fn device_node(name: &str) -> bool {
    name.starts_with("v4l2_input.") || name.starts_with("libcamera_input.")
}

/// What a camera node is called: its description (`node.description`), else its nick, else its
/// name.
pub(super) fn label(description: Option<&str>, nick: Option<&str>, name: &str) -> String {
    description.or(nick).unwrap_or(name).to_string()
}

/// A camera node and what it lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Camera {
    /// Its id on this remote.
    pub id: u32,
    /// `node.name`: the page's device id.
    pub name: String,
    /// What it is called (`node.description`, else `node.nick`, else its name).
    pub label: String,
    /// `object.serial`, which a stream's `target.object` names it by.
    pub serial: Option<String>,
    /// `priority.session`: the session manager's preference among cameras.
    pub priority: i64,
    /// The modes it lists in layouts we read.
    pub modes: Vec<NodeMode>,
    /// It lists raw video we could not read as one mode (a range): it may suit us.
    pub unparsed: bool,
}

impl Camera {
    /// One `EnumFormat` entry it listed.
    pub(super) fn add(&mut self, listed: Listed) {
        match listed {
            Listed::Modes(modes) => self.modes.extend(modes),
            Listed::Unparsed => self.unparsed = true,
            Listed::Other => {}
        }
    }

    /// Whether it may send a layout we read.
    pub(super) fn readable(&self) -> bool {
        !self.modes.is_empty() || self.unparsed
    }
}

/// The cameras the person may choose: those that send a layout we read.
pub(super) fn devices(cameras: &[Camera]) -> Vec<CameraDevice> {
    cameras
        .iter()
        .filter(|c| c.readable())
        .map(|c| CameraDevice {
            id: c.name.clone(),
            label: c.label.clone(),
            facing: None,
        })
        .collect()
}

/// What to open: the camera (its index in the list) and its mode; None when its list could not
/// be read as modes, so a range is asked and PipeWire picks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Choice {
    pub index: usize,
    pub mode: Option<NodeMode>,
}

/// The camera to open: the one `wanted` (its name; one that is gone is an error, never another
/// opened in its place, as `camera_capture::choose` says), else the most preferred of those we
/// read, the first listed winning a tie; and its mode for the picture `want`ed.
pub(super) fn choose(
    cameras: &[Camera],
    wanted: Option<&str>,
    want: Want,
) -> Result<Choice, String> {
    let index = match wanted {
        Some(name) => {
            let i = cameras
                .iter()
                .position(|c| c.name == name)
                .ok_or_else(|| GONE.to_string())?;
            if !cameras[i].readable() {
                return Err(NO_LAYOUT.into());
            }
            i
        }
        None => {
            let best = cameras
                .iter()
                .enumerate()
                .filter(|(_, c)| c.readable())
                // max_by_key keeps the last of equals: reversed, the first listed wins
                .rev()
                .max_by_key(|(_, c)| c.priority)
                .map(|(i, _)| i);
            match (best, cameras.first()) {
                (Some(i), _) => i,
                (None, Some(_)) => return Err(NO_LAYOUT.into()),
                (None, None) => return Err(NONE_FOUND.into()),
            }
        }
    };
    Ok(Choice {
        index,
        mode: best_mode(&cameras[index].modes, want),
    })
}

/// The mode to ask for among `modes`: one entry per size and rate, in the layout we prefer
/// ([`READ`], then JPEG, which has to be decoded), then `pick_mode`'s choice.
pub(super) fn best_mode(modes: &[NodeMode], want: Want) -> Option<NodeMode> {
    let rank = |m: &NodeMode| {
        READ.iter()
            .position(|f| m.layout == Layout::Raw(*f))
            .unwrap_or(READ.len())
    };
    let mut each: Vec<NodeMode> = Vec::new();
    for m in modes {
        match each.iter_mut().find(|e| {
            e.width == m.width
                && e.height == m.height
                && e.rate.num == m.rate.num
                && e.rate.denom == m.rate.denom
        }) {
            Some(e) if rank(m) < rank(e) => *e = *m,
            Some(_) => {}
            None => each.push(*m),
        }
    }
    let listed: Vec<Mode> = each
        .iter()
        .map(|m| Mode {
            width: m.width,
            height: m.height,
            fps: m.fps(),
        })
        .collect();
    pick_mode(&listed, want).map(|i| each[i])
}

#[cfg(test)]
mod tests;
