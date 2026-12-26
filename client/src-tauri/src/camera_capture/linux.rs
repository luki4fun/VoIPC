//! The camera on Linux: a camera node of PipeWire opened as a stream on a thread of its own, its
//! pictures into the slot. Where the nodes come from is `access`, which node and mode `nodes`,
//! the pods `pods`, a buffer into a picture `buffer`, or `jpeg` where it holds one. Every failure after the open ends the
//! capture with its words (the stream's state, a node that goes), so nothing fails in silence.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pipewire::spa;
use pipewire::spa::utils::result::AsyncSeq;
use pipewire::stream::StreamState;
use tracing::{info, warn};
use voipc_share::camera_send::CameraFrame;

use super::{remember_devices, CameraDevice, Capture, PictureSlot, Want};

mod access;
mod buffer;
mod jpeg;
mod nodes;
mod pods;
mod survey;

#[cfg(test)]
mod tests;

use access::Remote;
use nodes::Camera;
pub(super) use survey::line as survey;

/// How long the camera nodes may take to show: the portal's remote shows its nodes only once
/// the session manager granted them, which may come after the first round trip.
const LIST_WAIT: Duration = Duration::from_secs(3);

/// The words for a camera node that went while open.
const WENT_AWAY: &str =
    "The camera went away (it was unplugged, or its permission was taken back).";

pub(super) async fn open(
    device: Option<String>,
    want: Want,
    slot: Arc<PictureSlot>,
) -> Result<Capture, String> {
    let remote = access::remote().await?;
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("camera-capture".into())
        .spawn({
            let (slot, stop) = (slot.clone(), stop.clone());
            move || {
                let mut ready = Some(ready_tx);
                if let Err(e) = run(remote, device, want, &slot, &stop, &mut ready) {
                    warn!("camera capture: {e}");
                    match ready.take() {
                        Some(tx) => {
                            let _ = tx.send(Err(e));
                        }
                        // After the open: the camera's thread and the open's wait read why
                        None => slot.end(e),
                    }
                }
                // However it ended, no picture comes any more
                slot.close();
            }
        })
        .map_err(|e| format!("The camera could not start: {e}"))?;
    let capture = Capture::new(stop, thread, slot);
    match ready_rx.await {
        Ok(Ok(devices)) => {
            remember_devices(devices);
            Ok(capture)
        }
        // The drop closes what opened and waits for the thread
        Ok(Err(e)) => Err(e),
        Err(_) => Err("The camera stopped as it opened.".into()),
    }
}

/// The capture thread: the camera nodes listed with what they send, one chosen and connected at
/// its mode, its pictures into `slot` until `stop`, an error, or the node goes. `ready` is
/// answered once the stream is connected, or with the error that kept it from it.
fn run(
    remote: Remote,
    wanted: Option<String>,
    want: Want,
    slot: &Arc<PictureSlot>,
    stop: &AtomicBool,
    ready: &mut Option<tokio::sync::oneshot::Sender<Result<Vec<CameraDevice>, String>>>,
) -> Result<(), String> {
    pipewire::init();
    let mainloop =
        pipewire::main_loop::MainLoopRc::new(None).map_err(|e| format!("PipeWire: {e}"))?;
    let context =
        pipewire::context::ContextRc::new(&mainloop, None).map_err(|e| format!("PipeWire: {e}"))?;
    // The portal's remote shows a camera once the session manager granted it, which may come
    // after our first look; the session's shows every node at once
    let granted_late = matches!(remote, Remote::Portal(_));
    let (core, only) = match remote {
        Remote::Portal(fd) => (context.connect_fd_rc(fd, None), None),
        Remote::Session => (context.connect_rc(None), None),
        Remote::Named(name) => (context.connect_rc(None), Some(name)),
    };
    let core = core.map_err(|e| format!("The camera's PipeWire did not connect ({e})."))?;
    let pick = only.or(wanted);

    // The camera nodes the remote shows, each bound to read what it lists, and the ones that go
    let cameras: Rc<RefCell<Vec<Camera>>> = Rc::default();
    let bound: Rc<RefCell<Vec<(pipewire::node::Node, pipewire::node::NodeListener)>>> =
        Rc::default();
    let gone: Rc<RefCell<Vec<u32>>> = Rc::default();
    // Cleared once the list is read: a camera plugged in later is not bound for nothing
    let listing = Rc::new(Cell::new(true));
    // Video nodes and devices that are no camera of ours, for the log when none is found
    let others: Rc<RefCell<Vec<String>>> = Rc::default();
    let registry = core
        .get_registry_rc()
        .map_err(|e| format!("PipeWire registry: {e}"))?;
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let (cameras, bound, registry) = (cameras.clone(), bound.clone(), registry.clone());
            let (named, listing, others) = (pick.clone(), listing.clone(), others.clone());
            move |global| {
                if !listing.get() {
                    return;
                }
                let Some(props) = &global.props else { return };
                let name = props.get("node.name").unwrap_or_default().to_string();
                let class = props.get("media.class").unwrap_or_default();
                let role = props.get("media.role").unwrap_or_default();
                // A test build's named stand-in counts whatever its role
                let stand_in =
                    only_named(&named, &name) && global.type_ == pipewire::types::ObjectType::Node;
                if !nodes::is_camera(&global.type_, class, role, &name) && !stand_in {
                    // Said when none is found: what else this PipeWire shows as video
                    if class.starts_with("Video/") {
                        others
                            .borrow_mut()
                            .push(format!("{class} {name} role={role:?}"));
                    }
                    return;
                }
                let index = {
                    let mut cameras = cameras.borrow_mut();
                    cameras.push(Camera {
                        id: global.id,
                        label: nodes::label(
                            props.get("node.description"),
                            props.get("node.nick"),
                            &name,
                        ),
                        name,
                        serial: props.get("object.serial").map(str::to_string),
                        priority: props
                            .get("priority.session")
                            .and_then(|p| p.parse().ok())
                            .unwrap_or(0),
                        ..Camera::default()
                    });
                    cameras.len() - 1
                };
                match registry.bind::<pipewire::node::Node, _>(global) {
                    Ok(node) => {
                        let listener = node
                            .add_listener_local()
                            .param({
                                let cameras = cameras.clone();
                                move |_seq, id, _index, _next, param| {
                                    if id != spa::param::ParamType::EnumFormat {
                                        return;
                                    }
                                    let Some(param) = param else { return };
                                    if let Some(camera) = cameras.borrow_mut().get_mut(index) {
                                        camera.add(pods::listed(param));
                                    }
                                }
                            })
                            .register();
                        node.enum_params(0, Some(spa::param::ParamType::EnumFormat), 0, u32::MAX);
                        bound.borrow_mut().push((node, listener));
                    }
                    Err(e) => {
                        // Its list cannot be read: a range is asked of it instead
                        warn!(node = global.id, "camera: could not read its formats ({e})");
                        if let Some(camera) = cameras.borrow_mut().get_mut(index) {
                            camera.unparsed = true;
                        }
                    }
                }
            }
        })
        .global_remove({
            let gone = gone.clone();
            move |id| gone.borrow_mut().push(id)
        })
        .register();

    // Wait for a camera (or the one asked for), then one more round trip: every node's list (and
    // on the portal's remote the rest of the same grant) comes before its answer. On the
    // session's remote the first answer has every node: none there is none at all
    let pending: Rc<Cell<Option<AsyncSeq>>> = Rc::default();
    let synced: Rc<Cell<Option<AsyncSeq>>> = Rc::default();
    let _core_listener = core
        .add_listener_local()
        .done({
            let (pending, synced) = (pending.clone(), synced.clone());
            move |id, seq| {
                if id == pipewire::core::PW_ID_CORE && pending.get() == Some(seq) {
                    synced.set(Some(seq));
                }
            }
        })
        .register();
    pending.set(Some(core.sync(0).map_err(|e| format!("PipeWire: {e}"))?));
    let found = |cameras: &[Camera]| match pick.as_deref() {
        Some(name) => cameras.iter().any(|c| c.name == name),
        None => !cameras.is_empty(),
    };
    let loop_ = mainloop.loop_();
    let started = Instant::now();
    let (mut answered, mut last_trip) = (false, false);
    while started.elapsed() < LIST_WAIT && !stop.load(Ordering::Relaxed) {
        loop_.iterate(pipewire::loop_::Timeout::Finite(Duration::from_millis(20)));
        if synced.get().is_none() || synced.get() != pending.get() {
            continue;
        }
        answered = true;
        if last_trip {
            break;
        }
        if found(&cameras.borrow()) {
            last_trip = true;
            pending.set(Some(core.sync(0).map_err(|e| format!("PipeWire: {e}"))?));
        } else if !granted_late {
            break;
        }
    }
    listing.set(false);
    let cameras = cameras.borrow().clone();
    info!(
        cameras = cameras.len(),
        answered,
        ms = started.elapsed().as_millis() as u64,
        "camera: nodes listed"
    );
    if cameras.is_empty() {
        // "No camera was found" with a camera the system and a browser use (Ubuntu 24.04,
        // 2026-12-22) left nothing to go on: what this PipeWire does show as video is said
        warn!(
            portal = granted_late,
            video = ?others.borrow(),
            "camera: this PipeWire shows no camera node (a browser reads cameras from the kernel, VoIPC from PipeWire)"
        );
    }
    for c in &cameras {
        info!(
            node = c.id,
            name = %c.name,
            modes = c.modes.len(),
            unparsed = c.unparsed,
            priority = c.priority,
            "camera: node"
        );
    }
    if !answered {
        return Err("PipeWire did not list the cameras in time.".into());
    }
    let devices = nodes::devices(&cameras);
    let choice = nodes::choose(&cameras, pick.as_deref(), want)?;
    let camera = &cameras[choice.index];
    let node = camera.id;
    // Its lists are read: the proxies go
    bound.borrow_mut().clear();

    let target = camera.serial.clone().unwrap_or_else(|| camera.name.clone());
    let props = pipewire::properties::properties! {
        *pipewire::keys::MEDIA_TYPE => "Video",
        *pipewire::keys::MEDIA_CATEGORY => "Capture",
        *pipewire::keys::MEDIA_ROLE => "Camera",
        // This camera or none: never another one opened in its place
        "target.object" => target.as_str(),
        "node.dont-fallback" => "true",
        "node.dont-reconnect" => "true",
    };
    let stream = pipewire::stream::StreamRc::new(core.clone(), "voipc-camera", props)
        .map_err(|e| format!("PipeWire stream: {e}"))?;
    let format: Rc<Cell<pods::Format>> = Rc::default();
    let failed: Rc<RefCell<Option<String>>> = Rc::default();
    let streaming = Rc::new(Cell::new(false));
    let drops: Rc<Cell<buffer::Drops>> = Rc::default();
    let first_buffer = Rc::new(Cell::new(true));
    let buffers = pods::buffers()?;
    let _listener = stream
        .add_local_listener_with_user_data(slot.clone())
        .state_changed({
            let (failed, streaming) = (failed.clone(), streaming.clone());
            move |_, _, old, new| {
                info!(?old, ?new, "camera stream");
                match new {
                    StreamState::Streaming => streaming.set(true),
                    StreamState::Error(why) => {
                        failed.borrow_mut().get_or_insert(why);
                    }
                    // Unlinked under us (its node destroyed): no picture comes again
                    StreamState::Unconnected if old != StreamState::Connecting => {
                        failed.borrow_mut().get_or_insert(WENT_AWAY.into());
                    }
                    _ => {}
                }
            }
        })
        .param_changed({
            let format = format.clone();
            move |stream, _, id, param| {
                let Some(param) = param else { return };
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                match pods::negotiated(param) {
                    Some(f) => {
                        info!(
                            width = f.width,
                            height = f.height,
                            pictures = ?f.pictures,
                            full_range = f.full_range,
                            "camera format"
                        );
                        format.set(f);
                    }
                    None => warn!("camera: a format we do not read was negotiated"),
                }
                // Memory our process can map: without it the link fails (`pods::buffers`)
                let Some(pod) = spa::pod::Pod::from_bytes(&buffers) else {
                    return;
                };
                if let Err(e) = stream.update_params(&mut [pod]) {
                    warn!("camera: the buffers param was refused ({e})");
                }
            }
        })
        .process({
            let (format, drops, first_buffer) =
                (format.clone(), drops.clone(), first_buffer.clone());
            let mut jpeg = jpeg::Jpeg::new()?;
            move |stream, slot| {
                let Some(mut buf) = stream.dequeue_buffer() else {
                    return;
                };
                let f = format.get();
                let Some(pictures) = f.pictures else { return };
                let datas = buf.datas_mut();
                if first_buffer.replace(false) {
                    if let Some(d) = datas.first() {
                        info!(
                            data_type = ?d.type_(),
                            blocks = datas.len(),
                            "camera: first buffer"
                        );
                    }
                }
                let blocks: Vec<buffer::Block> = datas
                    .iter_mut()
                    .map(|d| {
                        let chunk = d.chunk();
                        let (offset, stride, size) = (
                            chunk.offset() as usize,
                            chunk.stride().max(0) as usize,
                            chunk.size() as usize,
                        );
                        let corrupted = chunk.flags().contains(spa::buffer::ChunkFlags::CORRUPTED);
                        buffer::Block {
                            data: d.data().map(|d| &*d),
                            offset,
                            stride,
                            size,
                            corrupted,
                        }
                    })
                    .collect();
                let picture = match pictures {
                    pods::Pictures::Raw(pixels) => {
                        buffer::pack(&blocks, pixels, f.width, f.height).map(|data| (data, pixels))
                    }
                    pods::Pictures::Jpeg => {
                        buffer::whole(&blocks).and_then(|data| jpeg.decode(data, f.width, f.height))
                    }
                };
                match picture {
                    Ok((data, pixels)) => slot.put(CameraFrame {
                        data,
                        width: f.width,
                        height: f.height,
                        pixels,
                        full_range: f.full_range,
                        at: Instant::now(),
                    }),
                    Err(why) => {
                        let mut d = drops.get();
                        if d.count(why) {
                            warn!(?why, "camera: a buffer was dropped (said once per reason)");
                        }
                        drops.set(d);
                    }
                }
            }
        })
        .register()
        .map_err(|e| format!("PipeWire stream listener: {e}"))?;
    let format_pod = match choice.mode {
        Some(mode) => {
            info!(
                node,
                width = mode.width,
                height = mode.height,
                fps = mode.fps(),
                layout = ?mode.layout,
                "camera: mode chosen"
            );
            pods::exact_format(mode)?
        }
        None => {
            info!(node, "camera: its modes could not be read, asking a range");
            pods::range_format(want)?
        }
    };
    let pod = spa::pod::Pod::from_bytes(&format_pod).ok_or("PipeWire format")?;
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pipewire::stream::StreamFlags::AUTOCONNECT | pipewire::stream::StreamFlags::MAP_BUFFERS,
            &mut [pod],
        )
        .map_err(|e| format!("The camera did not connect ({e})."))?;
    info!(node, "camera open");
    if let Some(tx) = ready.take() {
        let _ = tx.send(Ok(devices));
    }
    let mut ended = Ok(());
    while !stop.load(Ordering::Relaxed) {
        loop_.iterate(pipewire::loop_::Timeout::Finite(Duration::from_millis(20)));
        if gone.borrow().contains(&node) {
            ended = Err(WENT_AWAY.to_string());
            break;
        }
        if let Some(why) = failed.borrow_mut().take() {
            ended = Err(if why == WENT_AWAY {
                why
            } else if streaming.get() {
                format!("The camera stopped: {why}")
            } else {
                format!("The camera could not start: {why}")
            });
            break;
        }
    }
    let _ = stream.disconnect();
    let d = drops.get();
    if d.any() {
        warn!(
            unmapped = d.unmapped,
            corrupted = d.corrupted,
            short = d.short,
            "camera: buffers dropped while open"
        );
    }
    info!(node, "camera closed");
    ended
}

/// Whether `name` is the one node a test build asked for.
fn only_named(named: &Option<String>, name: &str) -> bool {
    cfg!(feature = "test-camera") && named.as_deref() == Some(name)
}
