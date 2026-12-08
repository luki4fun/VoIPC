//! The camera on Linux: the xdg camera portal asks the person, hands over a PipeWire remote with
//! the cameras it allows, and one camera node's pictures are read from it. A lane's test build
//! (cargo feature `test-camera`) reaches a named node of the session's own PipeWire instead, so
//! a stand-in source can be used without the portal; a release build has no such path.

use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pipewire::spa;
use tracing::{info, warn};
use voipc_share::camera_send::{CameraFrame, CameraPixels};

use super::{choose, pack_rows, remember_devices, CameraDevice, Capture, PictureSlot};
use super::{WANT_FPS, WANT_HEIGHT, WANT_WIDTH};

/// Where the camera nodes are.
enum Remote {
    /// The portal's PipeWire remote: only the cameras the person allowed.
    Portal(OwnedFd),
    /// The session's own PipeWire, one node by name (`VOIPC_TEST_CAMERA_NODE`, test builds).
    #[cfg_attr(not(feature = "test-camera"), allow(dead_code))]
    Session(String),
}

/// How long the node list may take to come.
const LIST_WAIT: Duration = Duration::from_secs(3);

pub(super) async fn open(
    device: Option<String>,
    slot: Arc<PictureSlot>,
) -> Result<Capture, String> {
    let remote = match test_node() {
        Some(node) => {
            warn!(node, "camera: the test build's node, not the portal");
            Remote::Session(node)
        }
        None => Remote::Portal(portal().await?),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("camera-capture".into())
        .spawn({
            let (slot, stop) = (slot.clone(), stop.clone());
            move || {
                let mut ready = Some(ready_tx);
                if let Err(e) = run(remote, device, &slot, &stop, &mut ready) {
                    warn!("camera capture: {e}");
                    if let Some(tx) = ready.take() {
                        let _ = tx.send(Err(e));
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
/// over the PipeWire remote with the cameras allowed.
async fn portal() -> Result<OwnedFd, String> {
    use ashpd::desktop::camera::Camera;
    let camera = Camera::new()
        .await
        .map_err(|e| format!("This desktop offers no camera portal ({e})."))?;
    if !camera
        .is_present()
        .await
        .map_err(|e| format!("The camera portal did not answer ({e})."))?
    {
        return Err("No camera was found.".into());
    }
    camera
        .request_access(Default::default())
        .await
        .and_then(|r| r.response())
        .map_err(|_| "The camera was not allowed.".to_string())?;
    camera
        .open_pipe_wire_remote(Default::default())
        .await
        .map_err(|e| format!("The camera could not be opened ({e})."))
}

/// A camera node: its id on this remote, its name (the page's device id) and what it is called.
struct Node {
    id: u32,
    name: String,
    label: String,
}

/// What the stream negotiated.
#[derive(Clone, Copy, Default)]
struct Format {
    width: u32,
    height: u32,
    pixels: Option<CameraPixels>,
    full_range: bool,
}

/// The capture thread: the camera nodes listed, one connected, its pictures into `slot` until
/// `stop` (or the node goes). `ready` is answered once the stream is connected, or with the
/// error that kept it from it.
fn run(
    remote: Remote,
    wanted: Option<String>,
    slot: &Arc<PictureSlot>,
    stop: &AtomicBool,
    ready: &mut Option<tokio::sync::oneshot::Sender<Result<Vec<CameraDevice>, String>>>,
) -> Result<(), String> {
    pipewire::init();
    let mainloop =
        pipewire::main_loop::MainLoopRc::new(None).map_err(|e| format!("PipeWire: {e}"))?;
    let context =
        pipewire::context::ContextRc::new(&mainloop, None).map_err(|e| format!("PipeWire: {e}"))?;
    let (core, only) = match remote {
        Remote::Portal(fd) => (context.connect_fd_rc(fd, None), None),
        Remote::Session(name) => (context.connect_rc(None), Some(name)),
    };
    let core = core.map_err(|e| format!("The camera's PipeWire did not connect ({e})."))?;

    // The camera nodes the remote shows, and when one goes (unplugged)
    let nodes: Rc<RefCell<Vec<Node>>> = Rc::default();
    let gone: Rc<RefCell<Vec<u32>>> = Rc::default();
    let registry = core
        .get_registry_rc()
        .map_err(|e| format!("PipeWire registry: {e}"))?;
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let nodes = nodes.clone();
            move |global| {
                let Some(props) = &global.props else { return };
                let class = props.get("media.class").unwrap_or_default();
                let role = props.get("media.role").unwrap_or_default();
                if class != "Video/Source" && role != "Camera" {
                    return;
                }
                let name = props.get("node.name").unwrap_or_default().to_string();
                let label = props
                    .get("node.description")
                    .or_else(|| props.get("node.nick"))
                    .unwrap_or(&name)
                    .to_string();
                nodes.borrow_mut().push(Node {
                    id: global.id,
                    name,
                    label,
                });
            }
        })
        .global_remove({
            let gone = gone.clone();
            move |id| gone.borrow_mut().push(id)
        })
        .register();
    let listed = Rc::new(Cell::new(false));
    let pending = core.sync(0).map_err(|e| format!("PipeWire: {e}"))?;
    let _core_listener = core
        .add_listener_local()
        .done({
            let listed = listed.clone();
            move |id, seq| {
                if id == pipewire::core::PW_ID_CORE && seq == pending {
                    listed.set(true);
                }
            }
        })
        .register();
    let loop_ = mainloop.loop_();
    let started = Instant::now();
    while !listed.get() && started.elapsed() < LIST_WAIT && !stop.load(Ordering::Relaxed) {
        loop_.iterate(pipewire::loop_::Timeout::Finite(Duration::from_millis(20)));
    }
    let devices: Vec<CameraDevice> = nodes
        .borrow()
        .iter()
        .map(|n| CameraDevice {
            id: n.name.clone(),
            label: n.label.clone(),
        })
        .collect();
    let node = {
        let nodes = nodes.borrow();
        let pick = only.as_deref().or(wanted.as_deref());
        nodes[choose(nodes.iter().map(|n| n.name.as_str()), pick)?].id
    };

    let props = pipewire::properties::properties! {
        *pipewire::keys::MEDIA_TYPE => "Video",
        *pipewire::keys::MEDIA_CATEGORY => "Capture",
        *pipewire::keys::MEDIA_ROLE => "Camera",
    };
    let stream = pipewire::stream::StreamRc::new(core.clone(), "voipc-camera", props)
        .map_err(|e| format!("PipeWire stream: {e}"))?;
    let format: Rc<Cell<Format>> = Rc::default();
    let _listener = stream
        .add_local_listener_with_user_data(slot.clone())
        .param_changed({
            let format = format.clone();
            move |_, _, id, param| {
                let Some(param) = param else { return };
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                if let Some(f) = parse_format(param) {
                    info!(
                        width = f.width,
                        height = f.height,
                        pixels = ?f.pixels,
                        full_range = f.full_range,
                        "camera format"
                    );
                    format.set(f);
                }
            }
        })
        .process({
            let format = format.clone();
            move |stream, slot| {
                let Some(mut buf) = stream.dequeue_buffer() else {
                    return;
                };
                let f = format.get();
                let Some(pixels) = f.pixels else { return };
                if let Some(frame) = picture(buf.datas_mut(), f, pixels) {
                    slot.put(frame);
                }
            }
        })
        .register()
        .map_err(|e| format!("PipeWire stream listener: {e}"))?;
    let pod = format_pod()?;
    let pod = spa::pod::Pod::from_bytes(&pod).ok_or("PipeWire format")?;
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pipewire::stream::StreamFlags::AUTOCONNECT | pipewire::stream::StreamFlags::MAP_BUFFERS,
            &mut [pod],
        )
        .map_err(|e| format!("The camera did not connect ({e})."))?;
    info!(node, "camera open");
    if let Some(tx) = ready.take() {
        let _ = tx.send(Ok(devices));
    }
    while !stop.load(Ordering::Relaxed) {
        loop_.iterate(pipewire::loop_::Timeout::Finite(Duration::from_millis(20)));
        if gone.borrow().contains(&node) {
            warn!(node, "the camera went away");
            break;
        }
    }
    let _ = stream.disconnect();
    info!(node, "camera closed");
    Ok(())
}

/// One buffer as a tight picture; None when it is not whole.
fn picture(
    datas: &mut [pipewire::spa::buffer::Data],
    f: Format,
    pixels: CameraPixels,
) -> Option<CameraFrame> {
    let (w, h) = (f.width as usize, f.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // Each plane: its row bytes and rows
    let planes: &[(usize, usize)] = &match pixels {
        CameraPixels::Yuyv => [(4 * cw, h), (0, 0), (0, 0)],
        CameraPixels::Bgrx | CameraPixels::Rgbx => [(4 * w, h), (0, 0), (0, 0)],
        CameraPixels::Nv12 => [(w, h), (2 * cw, ch), (0, 0)],
        CameraPixels::I420 => [(w, h), (cw, ch), (cw, ch)],
    };
    let count = planes.iter().filter(|p| p.0 > 0).count();
    let mut out = Vec::with_capacity(pixels.len(f.width, f.height));
    if datas.len() >= count {
        // One data block per plane
        for (data, &(row, rows)) in datas.iter_mut().zip(&planes[..count]) {
            let chunk = data.chunk();
            let (offset, stride) = (chunk.offset() as usize, chunk.stride().max(0) as usize);
            let raw = data.data()?;
            if !pack_rows(&mut out, raw, offset, stride, row, rows) {
                return None;
            }
        }
    } else {
        // The planes one after another in the first block, chroma at its share of the stride
        let data = datas.first_mut()?;
        let chunk = data.chunk();
        let (mut offset, stride) = (chunk.offset() as usize, chunk.stride().max(0) as usize);
        let stride = if stride == 0 { planes[0].0 } else { stride };
        let raw = data.data()?;
        for (n, &(row, rows)) in planes[..count].iter().enumerate() {
            let s = if n > 0 && pixels == CameraPixels::I420 {
                stride / 2
            } else {
                stride
            };
            if !pack_rows(&mut out, raw, offset, s, row, rows) {
                return None;
            }
            offset += s * rows;
        }
    }
    Some(CameraFrame {
        data: out,
        width: f.width,
        height: f.height,
        pixels,
        full_range: f.full_range,
        at: Instant::now(),
    })
}

/// The formats asked for: a camera's raw YUV (and 32-bit RGB, which some virtual cameras give),
/// at the top rung's size and rate by preference. A camera giving only MJPEG is not taken (not
/// decoded here yet).
fn format_pod() -> Result<Vec<u8>, String> {
    use spa::param::video::VideoFormat;
    use spa::pod::serialize::PodSerializer;
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::YUY2,
            VideoFormat::YUY2,
            VideoFormat::NV12,
            VideoFormat::I420,
            VideoFormat::BGRx,
            VideoFormat::RGBx
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: WANT_WIDTH,
                height: WANT_HEIGHT
            },
            spa::utils::Rectangle {
                width: 2,
                height: 2
            },
            spa::utils::Rectangle {
                width: 1920,
                height: 1080
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction {
                num: WANT_FPS,
                denom: 1
            },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction { num: 60, denom: 1 }
        ),
    );
    Ok(PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| format!("PipeWire format: {e:?}"))?
    .0
    .into_inner())
}

fn parse_format(param: &spa::pod::Pod) -> Option<Format> {
    use spa::param::format::{MediaSubtype, MediaType};
    use spa::param::video::{VideoFormat, VideoInfoRaw};
    let (media_type, media_subtype) = spa::param::format_utils::parse_format(param).ok()?;
    if media_type != MediaType::Video || media_subtype != MediaSubtype::Raw {
        return None;
    }
    let mut info = VideoInfoRaw::new();
    info.parse(param).ok()?;
    let size = info.size();
    let pixels = match info.format() {
        VideoFormat::YUY2 => CameraPixels::Yuyv,
        VideoFormat::NV12 => CameraPixels::Nv12,
        VideoFormat::I420 => CameraPixels::I420,
        VideoFormat::BGRx => CameraPixels::Bgrx,
        VideoFormat::RGBx => CameraPixels::Rgbx,
        _ => return None,
    };
    Some(Format {
        width: size.width,
        height: size.height,
        pixels: Some(pixels),
        full_range: info.color_range() == spa::sys::SPA_VIDEO_COLOR_RANGE_0_255,
    })
}
