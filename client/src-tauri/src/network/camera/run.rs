//! Our camera's thread (1.17): each picture from the open device goes to our own preview
//! (`preview.rs`) and, while the camera is on and watched, to the sender that makes it frames for
//! the relay (`voipc_share::camera_send`). It lives as long as the device is open ([`Device`]).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tracing::{info, warn};
use voipc_protocol::types::VideoCodec;
use voipc_share::camera::{DEFAULT_TOP, PAUSED};
use voipc_share::camera_send::{CameraCounts, CameraSender, CameraSignals};

use super::lane::CameraLane;
use crate::camera_capture::{Capture, Facing, PictureSlot};
use crate::camera_preview::OwnPreview;

/// How long the thread waits for a picture before it looks at its flags again.
const WAIT: Duration = Duration::from_millis(250);

/// What the camera's thread and the connection share: set by the commands and the control
/// reader, read by the thread.
#[derive(Default)]
pub(crate) struct Shared {
    /// Turned on: the room was told and may watch.
    pub(crate) on: AtomicBool,
    /// People watching (`CameraViewerCount`): with none nothing is encoded.
    pub(crate) viewers: AtomicU32,
    pub(crate) signals: Arc<CameraSignals>,
    pub(crate) counts: Arc<CameraCounts>,
    /// The device's picture size, width << 16 | height; 0 before its first picture.
    pub(crate) source: AtomicU32,
    /// "Paused: weak link": the face ladder is past its last rung.
    pub(crate) paused: AtomicBool,
}

/// What the thread needs of its connection (rule 7).
pub(crate) struct Ctx {
    pub(crate) session_id: u32,
    pub(crate) media_key: Arc<Mutex<voipc_crypto::MediaKeyRing>>,
    pub(crate) channel_id: Arc<AtomicU32>,
    pub(crate) lane: CameraLane,
    pub(crate) shared: Arc<Shared>,
    /// Our preview's picture to the page (a JPEG data URL).
    pub(crate) preview: Box<dyn Fn(String) + Send>,
    /// The camera's state changed (paused or not): the page is told.
    pub(crate) changed: Box<dyn Fn() + Send>,
    /// The encoder failed for good: the camera goes off, with these words.
    pub(crate) failed: Box<dyn Fn(String) + Send>,
}

/// An open camera device and its thread. Dropping it ends the thread, then closes the device
/// (privacy rule 3: the device is closed when this returns); the camera closes one with
/// [`Device::finish`] instead, so the device's close holds no caller.
pub(crate) struct Device {
    capture: Option<Capture>,
    thread: Option<std::thread::JoinHandle<()>>,
    slot: Arc<PictureSlot>,
}

impl Device {
    /// Whether the device still delivers.
    pub(crate) fn alive(&self) -> bool {
        self.capture.as_ref().is_some_and(Capture::alive)
    }

    /// Why the device stopped delivering, in the person's words, when its capture said.
    pub(crate) fn why_ended(&self) -> Option<String> {
        self.capture.as_ref().and_then(Capture::why_ended)
    }

    /// The quality it was opened at.
    pub(crate) fn top(&self) -> usize {
        self.capture.as_ref().map_or(DEFAULT_TOP, Capture::top)
    }

    /// What it was opened as, to open it again: the camera asked for (None: the system's choice),
    /// and the quality.
    pub(crate) fn opened_as(&self) -> (Option<String>, usize) {
        let asked = self.capture.as_ref().and_then(Capture::asked);
        (asked.map(str::to_owned), self.top())
    }

    /// Which way its camera looks, where that is known.
    pub(crate) fn facing(&self) -> Option<Facing> {
        self.capture.as_ref().and_then(Capture::facing)
    }

    /// Ends the camera's thread, which takes no new picture once its slot closed: at most the
    /// frame it is encoding still goes, so nothing of ours is sealed after this returns (a new
    /// room's key included). The device itself comes back still open, for its close.
    pub(crate) fn finish(mut self) -> Option<Capture> {
        self.end_thread();
        self.capture.take()
    }

    fn end_thread(&mut self) {
        self.slot.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.end_thread();
        drop(self.capture.take());
    }
}

/// Starts the camera's thread on an open device.
pub(crate) fn start(capture: Capture, slot: Arc<PictureSlot>, cx: Ctx) -> Result<Device, String> {
    let thread = std::thread::Builder::new()
        .name("camera-send".into())
        .spawn({
            let (slot, top) = (slot.clone(), capture.top());
            move || run(&slot, top, cx)
        })
        .map_err(|e| format!("The camera could not start: {e}"))?;
    Ok(Device {
        capture: Some(capture),
        thread: Some(thread),
        slot,
    })
}

fn run(slot: &PictureSlot, top: usize, cx: Ctx) {
    let Ctx {
        session_id,
        media_key,
        channel_id,
        lane,
        shared,
        preview,
        changed,
        failed,
    } = cx;
    let mut sender: CameraSender<CameraLane> = CameraSender::new(
        lane,
        VideoCodec::H264,
        top,
        session_id,
        media_key,
        channel_id,
        shared.signals.clone(),
        shared.counts.clone(),
        crate::screenshare::epoch_ms(),
    );
    let mut own = OwnPreview::new(top);
    let mut watching = false;
    while slot.is_open() {
        let Some(frame) = slot.take(WAIT) else {
            continue;
        };
        shared
            .source
            .store(frame.width << 16 | frame.height, Ordering::Relaxed);
        if let Some(url) = own.show(&frame) {
            preview(url);
        }
        let want = shared.on.load(Ordering::Relaxed) && shared.viewers.load(Ordering::Relaxed) > 0;
        if want != watching {
            if want {
                info!("camera: watched, encoding");
                sender.watch_started();
            } else {
                info!("camera: nobody watches, encoding stopped");
                sender.watch_ended();
            }
            watching = want;
        }
        if !want {
            continue;
        }
        if sender.process(&frame, crate::screenshare::epoch_ms()) {
            let paused = sender.level() >= PAUSED;
            if shared.paused.swap(paused, Ordering::Relaxed) != paused {
                changed();
            }
        }
        if sender.failed() {
            warn!("camera: the encoder failed, turning it off");
            failed("The camera was turned off: the video encoder failed".into());
            return;
        }
    }
}
