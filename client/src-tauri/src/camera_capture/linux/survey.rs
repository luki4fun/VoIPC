//! What this Linux shows of its cameras, in one line for a problem report: where the camera
//! opens (the session's PipeWire, or the portal in a sandbox), the versions of PipeWire and its
//! session manager, the camera nodes by name, and GNOME's camera switch. It reads the registry
//! only: no node is bound, no device opened. What each camera sends is in the capture's own log
//! lines, which the report carries.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire::client::{Client, ClientListener};
use pipewire::spa::utils::result::AsyncSeq;
use pipewire::types::ObjectType;

use super::{access, nodes};

/// How long the session's PipeWire may take to answer.
const WAIT: Duration = Duration::from_secs(1);

/// What the registry showed.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Seen {
    /// The PipeWire daemon's version.
    pub server: Option<String>,
    /// The session manager, as "WirePlumber 0.5.21".
    pub session_manager: Option<String>,
    /// Each camera node, as "its label (its node name)".
    pub cameras: Vec<String>,
}

/// The line, from this machine. Blocking (up to [`WAIT`], and `gsettings` on GNOME).
pub(crate) fn line() -> String {
    if access::in_sandbox() {
        return "through the camera portal (in a sandbox)".into();
    }
    describe(&look(), access::locked_down())
}

/// The line, from what was seen.
pub(super) fn describe(seen: &Result<Seen, String>, locked: bool) -> String {
    let mut line = match seen {
        Err(why) => format!("the session's PipeWire did not answer ({why})"),
        Ok(seen) => {
            let mut at = format!(
                "through the session's PipeWire {}",
                seen.server.as_deref().unwrap_or("(version unknown)")
            );
            if let Some(manager) = &seen.session_manager {
                at += &format!(" with {manager}");
            }
            let cameras = if seen.cameras.is_empty() {
                "none".to_string()
            } else {
                seen.cameras.join("; ")
            };
            format!("{at}; camera nodes: {cameras}")
        }
    };
    if locked {
        line += "; GNOME's camera privacy switch is off";
    }
    line
}

/// The session manager a PipeWire client is, by its `application.name`: WirePlumber's own
/// client (its other clients add " [client]"), or the older pipewire-media-session.
pub(super) fn session_manager(name: &str, version: Option<&str>) -> Option<String> {
    let known = ["WirePlumber", "pipewire-media-session"];
    let name = known.into_iter().find(|k| *k == name)?;
    Some(match version {
        Some(v) => format!("{name} {v}"),
        None => name.to_string(),
    })
}

/// One look at the session's registry within [`WAIT`]: its globals, then the session manager's
/// own info for its version (the registry shows a client by a few properties only).
fn look() -> Result<Seen, String> {
    pipewire::init();
    let mainloop = pipewire::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pipewire::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;
    let seen: Rc<RefCell<Seen>> = Rc::default();
    let manager: Rc<RefCell<Option<(Client, ClientListener)>>> = Rc::default();
    let registry = core.get_registry_rc().map_err(|e| e.to_string())?;
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let (seen, manager, registry) = (seen.clone(), manager.clone(), registry.clone());
            move |global| {
                let Some(props) = &global.props else { return };
                if global.type_ == ObjectType::Client && manager.borrow().is_none() {
                    let name = props.get("application.name").unwrap_or_default();
                    if let Some(found) = session_manager(name, None) {
                        seen.borrow_mut().session_manager = Some(found);
                        if let Ok(client) = registry.bind::<Client, _>(global) {
                            let listener = client
                                .add_listener_local()
                                .info({
                                    let (seen, name) = (seen.clone(), name.to_string());
                                    move |info| {
                                        let props = info.props();
                                        let version =
                                            props.and_then(|p| p.get("application.version"));
                                        seen.borrow_mut().session_manager =
                                            session_manager(&name, version);
                                    }
                                })
                                .register();
                            *manager.borrow_mut() = Some((client, listener));
                        }
                    }
                }
                let class = props.get("media.class").unwrap_or_default();
                let role = props.get("media.role").unwrap_or_default();
                let name = props.get("node.name").unwrap_or_default();
                if nodes::is_camera(&global.type_, class, role, name) {
                    let label =
                        nodes::label(props.get("node.description"), props.get("node.nick"), name);
                    seen.borrow_mut().cameras.push(format!("{label} ({name})"));
                }
            }
        })
        .register();
    let synced: Rc<Cell<Option<AsyncSeq>>> = Rc::default();
    let _core_listener = core
        .add_listener_local()
        .info({
            let seen = seen.clone();
            move |info| seen.borrow_mut().server = Some(info.version().to_string())
        })
        .done({
            let synced = synced.clone();
            move |id, seq| {
                if id == pipewire::core::PW_ID_CORE {
                    synced.set(Some(seq));
                }
            }
        })
        .register();
    let started = Instant::now();
    let answered = |seq: AsyncSeq| {
        while synced.get() != Some(seq) && started.elapsed() < WAIT {
            mainloop
                .loop_()
                .iterate(pipewire::loop_::Timeout::Finite(Duration::from_millis(20)));
        }
        synced.get() == Some(seq)
    };
    if !answered(core.sync(0).map_err(|e| e.to_string())?) {
        return Err("no answer in time".into());
    }
    if manager.borrow().is_some() {
        // Its info, with its version, comes before this answer; without it, its name alone
        answered(core.sync(0).map_err(|e| e.to_string())?);
    }
    Ok(seen.take())
}

#[cfg(test)]
mod tests;
