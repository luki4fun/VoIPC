//! The camera device in the app (1.17): a device opened, its pictures handed to the camera's
//! thread through a one-picture slot, and the device closed when its [`Capture`] drops, on a
//! thread of its own so a slow device holds nobody ([`close_apart`]). An open answers once the
//! first picture came, and a capture that ends or stalls says why. Each OS opens it its own way:
//! Linux as a camera node of PipeWire (`camera_capture/linux.rs`), Windows through Media
//! Foundation (`camera_capture/windows.rs`), Android through the NDK (`camera_capture/android.rs`,
//! with `lenses` and `upright`). Nothing here decides when a camera opens: `network/camera.rs`
//! does, on a click only.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use voipc_share::camera::{Rung as Want, LEVELS};
use voipc_share::camera_send::CameraFrame;

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "android", test))]
mod lenses;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "android", test))]
mod upright;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(test)]
mod tests;

/// Which way a phone's camera looks, in the browser's words (`facingMode`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Facing {
    /// At the person: the front camera.
    User,
    /// Away from them: the back camera.
    Environment,
}

/// A camera the page may choose in the preview (`CameraDevice` on the page).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct CameraDevice {
    #[serde(rename = "deviceId")]
    pub id: String,
    pub label: String,
    /// A phone's camera only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facing: Option<Facing>,
}

/// The cameras the last open saw: their names come once a camera was allowed (the portal's
/// grant), as a browser's labels do.
#[cfg(not(target_os = "android"))]
static KNOWN: Mutex<Vec<CameraDevice>> = Mutex::new(Vec::new());

/// The cameras known now (none before the first open on Linux; a phone's are always known).
pub(crate) fn known_devices() -> Vec<CameraDevice> {
    #[cfg(target_os = "android")]
    {
        android::devices()
    }
    #[cfg(not(target_os = "android"))]
    {
        KNOWN.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// The camera known that looks `facing`: the one `picked` if it does, or the first. None: this
/// device's cameras do not say.
pub(crate) fn device_facing(facing: Facing, picked: Option<&str>) -> Option<String> {
    looking(&known_devices(), facing, picked)
}

fn looking(list: &[CameraDevice], facing: Facing, picked: Option<&str>) -> Option<String> {
    let mut there = list.iter().filter(|d| d.facing == Some(facing));
    let first = there.clone().next();
    there
        .find(|d| Some(&*d.id) == picked)
        .or(first)
        .map(|d| d.id.clone())
}

/// The page says how far the screen is turned from the phone's natural way, in degrees
/// (`screen.orientation.angle`): the camera's pictures stand upright by it.
#[cfg(target_os = "android")]
#[tauri::command]
pub fn set_screen_turn(degrees: i32) {
    android::set_screen_turn(degrees);
}

#[cfg(not(target_os = "android"))]
pub(crate) fn remember_devices(devices: Vec<CameraDevice>) {
    *KNOWN.lock().unwrap_or_else(PoisonError::into_inner) = devices;
}

/// The newest picture from the device, which a newer one overwrites: the capture thread never
/// waits for the camera's thread. It also keeps when a picture came first and last, so an open
/// can wait for the first one and a camera that stalls is seen, and why the capture ended.
pub(crate) struct PictureSlot {
    picture: Mutex<Option<CameraFrame>>,
    came: Condvar,
    /// Cleared when the device closes: a waiting take returns at once.
    open: AtomicBool,
    /// When the slot was made; `last` counts from here.
    born: Instant,
    /// Milliseconds after `born` the newest picture came, plus one; 0 before the first.
    last: AtomicU64,
    /// Why the capture ended, in the words the person reads; the first reason given stays.
    ended: Mutex<Option<String>>,
}

/// What the first picture was, for the log: its size, layout and range.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FirstPicture {
    pub width: u32,
    pub height: u32,
    pub pixels: voipc_share::camera_send::CameraPixels,
    pub full_range: bool,
}

impl PictureSlot {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(PictureSlot {
            picture: Mutex::new(None),
            came: Condvar::new(),
            open: AtomicBool::new(true),
            born: Instant::now(),
            last: AtomicU64::new(0),
            ended: Mutex::new(None),
        })
    }

    /// A new picture from the device.
    pub(crate) fn put(&self, frame: CameraFrame) {
        let at = u64::try_from(self.born.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
        *self.picture.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame);
        self.last.store(at + 1, Ordering::Relaxed);
        // An open waiting for its first picture and the camera's thread may both wait
        self.came.notify_all();
    }

    /// The newest picture, waiting up to `timeout` for one; None on a timeout or once closed.
    pub(crate) fn take(&self, timeout: Duration) -> Option<CameraFrame> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.picture.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if !self.open.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(frame) = slot.take() {
                return Some(frame);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            slot = self
                .came
                .wait_timeout(slot, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Waits up to `timeout` for the device's first picture, without taking it: what it was, or
    /// None on a timeout or once closed.
    pub(crate) fn wait_first(&self, timeout: Duration) -> Option<FirstPicture> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.picture.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.last.load(Ordering::Relaxed) > 0 {
                return Some(slot.as_ref().map_or(
                    FirstPicture {
                        width: 0,
                        height: 0,
                        pixels: voipc_share::camera_send::CameraPixels::Yuyv,
                        full_range: false,
                    },
                    |f| FirstPicture {
                        width: f.width,
                        height: f.height,
                        pixels: f.pixels,
                        full_range: f.full_range,
                    },
                ));
            }
            if !self.open.load(Ordering::Relaxed) {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            slot = self
                .came
                .wait_timeout(slot, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// How long ago the newest picture came; None before the first.
    pub(crate) fn since_last(&self) -> Option<Duration> {
        match self.last.load(Ordering::Relaxed) {
            0 => None,
            at => Some(
                self.born
                    .elapsed()
                    .saturating_sub(Duration::from_millis(at - 1)),
            ),
        }
    }

    /// The device closed: no picture comes any more.
    pub(crate) fn close(&self) {
        // Under the picture's lock, so a waiter between its check and its wait cannot miss it
        let _held = self.picture.lock().unwrap_or_else(PoisonError::into_inner);
        self.open.store(false, Ordering::Relaxed);
        self.came.notify_all();
    }

    /// The capture ended for `why` (the person's words): kept, then closed. A reason given
    /// before stays: it is the first cause, the later ones follow from it.
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub(crate) fn end(&self, why: String) {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(why);
        self.close();
    }

    /// Why the capture ended, when it said.
    pub(crate) fn why_ended(&self) -> Option<String> {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    /// A picture came once, and none for [`STALL`] since: the device stopped delivering.
    pub(crate) fn stalled(&self) -> bool {
        self.since_last().is_some_and(|gap| gap > STALL)
    }

    /// Why the device stopped delivering, in the person's words, when it is known: the
    /// capture's own reason, or a stall.
    pub(crate) fn why_stopped(&self) -> Option<String> {
        self.why_ended()
            .or_else(|| self.stalled().then(|| STALLED.to_string()))
    }
}

/// How long a camera may take to send its first picture once it opened.
pub(crate) const FIRST_PICTURE: Duration = Duration::from_secs(5);

/// How long an open camera may send no picture before it counts as stopped.
pub(crate) const STALL: Duration = Duration::from_secs(5);

/// The words for a camera that opened and sent nothing.
pub(crate) const NO_PICTURE: &str = "The camera opened but sent no picture.";

/// The words for a camera whose pictures stopped while it was open.
pub(crate) const STALLED: &str = "The camera stopped sending pictures.";

/// An open camera device. Dropping it closes the device: its thread is told to stop and is
/// waited for, so the OS's camera light goes out before the drop returns (privacy rule 3). The
/// camera closes one with [`close_apart`], so that wait never holds a caller.
pub(crate) struct Capture {
    stop: Arc<AtomicBool>,
    /// Called on drop after the stop flag: ends a read that waits on the device (Windows: the
    /// source shut down from here, so a stalled `ReadSample` returns).
    unblock: Option<Box<dyn FnOnce() + Send>>,
    thread: Option<std::thread::JoinHandle<()>>,
    slot: Arc<PictureSlot>,
    facing: Option<Facing>,
    /// The camera it was opened as; None: the system's choice.
    asked: Option<String>,
    /// The quality it was opened at.
    top: usize,
}

impl Capture {
    fn new(
        stop: Arc<AtomicBool>,
        thread: std::thread::JoinHandle<()>,
        slot: Arc<PictureSlot>,
    ) -> Self {
        Capture {
            stop,
            unblock: None,
            thread: Some(thread),
            slot,
            facing: None,
            asked: None,
            top: voipc_share::camera::DEFAULT_TOP,
        }
    }

    /// What it was opened as: the camera asked for, and the quality.
    pub(crate) fn opened_as(mut self, asked: Option<String>, top: usize) -> Self {
        (self.asked, self.top) = (asked, top);
        self
    }

    /// The camera it was opened as; None: the system's choice.
    pub(crate) fn asked(&self) -> Option<&str> {
        self.asked.as_deref()
    }

    /// The quality it was opened at: a rung of the face ladder (`voipc_share::camera::top`).
    pub(crate) fn top(&self) -> usize {
        self.top
    }

    /// Which way its camera looks.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn facing_to(mut self, facing: Option<Facing>) -> Self {
        self.facing = facing;
        self
    }

    /// Which way its camera looks; None where that is not known (a desktop's).
    pub(crate) fn facing(&self) -> Option<Facing> {
        self.facing
    }

    /// What ends a read waiting on the device when the capture drops.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    fn unblocked_by(mut self, unblock: impl FnOnce() + Send + 'static) -> Self {
        self.unblock = Some(Box::new(unblock));
        self
    }

    /// Whether the device still delivers: its thread runs, its slot is open, and once a picture
    /// came, another came within [`STALL`] (it was not unplugged, taken by the OS, or stalled).
    pub(crate) fn alive(&self) -> bool {
        self.slot.is_open()
            && self.thread.as_ref().is_some_and(|t| !t.is_finished())
            && !self.slot.stalled()
    }

    /// Why the device stopped delivering, in the person's words, when it is known: the
    /// capture's own reason, or a stall.
    pub(crate) fn why_ended(&self) -> Option<String> {
        self.slot.why_stopped()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(unblock) = self.unblock.take() {
            unblock();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.slot.close();
    }
}

/// How long a camera's close is waited for before it is left behind, as the microphone's
/// capture task is (`stop_capture`, `teardown`: 2 s).
pub(crate) const CLOSE_WITHIN: Duration = Duration::from_secs(2);

/// Closes `capture` on a thread of its own and calls `then` once it closed (true), or once
/// `within` passed with it still closing (false: left behind, it closes when its device lets
/// it). Returns at once: a device's close (PipeWire's disconnect, a Media Foundation read that
/// waits for a stalled camera) never holds the caller, nor the locks it holds (cam-b review F1).
pub(crate) fn close_apart(
    capture: Capture,
    within: Duration,
    then: impl FnOnce(bool) + Send + 'static,
) {
    let close = move || {
        let (done_tx, done) = std::sync::mpsc::channel::<()>();
        let dropping = std::thread::Builder::new()
            .name("camera-close".into())
            .spawn(move || {
                drop(capture);
                let _ = done_tx.send(());
            });
        // A thread that did not start dropped the capture with its closure, here
        let closed = dropping.is_err() || done.recv_timeout(within).is_ok();
        if !closed {
            tracing::warn!(
                "the camera device did not close within {} ms, leaving it behind",
                within.as_millis()
            );
        }
        then(closed);
    };
    if let Err(e) = std::thread::Builder::new()
        .name("camera-closing".into())
        .spawn(close)
    {
        // The closure, and the capture in it, dropped with the error: closed here
        tracing::warn!("camera close: no thread ({e}), closed in place");
    }
}

/// Opens the camera `device` (None: the system's choice) for `slot`, asking it for the size and
/// rate of the quality `top` (`voipc_share::camera::top`; the browser's `getUserMedia` ideal), and answers once its first
/// picture came ([`FIRST_PICTURE`]): a camera that opens but sends nothing is an error with
/// words, never a picture that stays black. Err with the words the person reads, also on a
/// machine that lacks what the camera needs ([`ready`]).
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "android"))]
pub(crate) async fn open(
    device: Option<String>,
    top: usize,
    slot: Arc<PictureSlot>,
) -> Result<Capture, String> {
    ready()?;
    let want = LEVELS[top];
    let asked = device.clone();
    #[cfg(target_os = "linux")]
    let capture = linux::open(device, want, slot).await;
    #[cfg(target_os = "windows")]
    let capture = windows::open(device, want, slot).await;
    #[cfg(target_os = "android")]
    let capture = android::open(device, want, slot).await;
    let capture = capture.inspect_err(|e| tracing::warn!("camera: did not open: {e}"))?;
    first_picture(capture.opened_as(asked, top), FIRST_PICTURE).await
}

/// `capture` once its first picture came within `within`; else it closes apart and the error
/// says why (the capture's own reason, or [`NO_PICTURE`]).
#[cfg(any(
    target_os = "linux",
    target_os = "windows",
    target_os = "android",
    test
))]
pub(crate) async fn first_picture(capture: Capture, within: Duration) -> Result<Capture, String> {
    let started = Instant::now();
    let slot = capture.slot.clone();
    let first = tauri::async_runtime::spawn_blocking(move || slot.wait_first(within))
        .await
        .ok()
        .flatten();
    match first {
        Some(p) => {
            tracing::info!(
                width = p.width,
                height = p.height,
                pixels = ?p.pixels,
                full_range = p.full_range,
                after_ms = started.elapsed().as_millis() as u64,
                "camera: first picture"
            );
            Ok(capture)
        }
        None => {
            let why = capture
                .slot
                .why_ended()
                .unwrap_or_else(|| NO_PICTURE.to_string());
            tracing::warn!("camera: {why}");
            close_apart(capture, CLOSE_WITHIN, |_| {});
            Err(why)
        }
    }
}

/// No capture on this OS.
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "android")))]
pub(crate) async fn open(
    device: Option<String>,
    top: usize,
    slot: Arc<PictureSlot>,
) -> Result<Capture, String> {
    let _ = (device, LEVELS[top], slot);
    Err("This device cannot send a camera.".into())
}

/// Whether this machine can open a camera: Ok, or the words the preview shows. Linux: always;
/// Windows: when Media Foundation is there ([`MEDIA_FOUNDATION`], asked of the OS once and
/// kept); Android: when the phone has a camera; any other OS: never. `camera_support` sends no
/// camera button where it is not.
pub(crate) fn ready() -> Result<(), &'static str> {
    #[cfg(target_os = "linux")]
    {
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        windows::ready()
    }
    #[cfg(target_os = "android")]
    {
        match android::devices().is_empty() {
            true => Err("This phone has no camera VoIPC can use."),
            false => Ok(()),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "android")))]
    {
        Err("This device cannot send a camera.")
    }
}

/// What this Linux shows of its cameras, in one line for a problem report, without opening one
/// (`camera_capture/linux/survey.rs`). Blocking, up to a second.
#[cfg(target_os = "linux")]
pub(crate) fn survey() -> String {
    linux::survey()
}

/// The Media Foundation libraries the Windows camera calls into. Windows N editions ship
/// without them unless the Media Feature Pack is installed, so the exe delay-loads them
/// (`build.rs`, the same three) and the camera asks for them first ([`libraries_ready`]): the
/// app starts there and only its camera button is missing.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const MEDIA_FOUNDATION: [&str; 3] = ["mfplat.dll", "mfreadwrite.dll", "mf.dll"];

/// The words for a Windows without Media Foundation.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const NO_MEDIA_FOUNDATION: &str =
    "This Windows has no Media Foundation, which the camera needs (on a Windows N edition, install its Media Feature Pack).";

/// Whether every library in `needs` loads, by `loads` (the OS's load of one by name), in order
/// and stopping at the first missing one: Ok, or `missing`, the words for it.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn libraries_ready(
    needs: &[&str],
    mut loads: impl FnMut(&str) -> bool,
    missing: &'static str,
) -> Result<(), &'static str> {
    if needs.iter().all(|dll| loads(dll)) {
        Ok(())
    } else {
        Err(missing)
    }
}

/// Which of the cameras found (their ids, in the OS's order) to open: the one `wanted`, or the
/// first for the system's choice. A chosen camera that is gone is an error, never another one
/// opened in its place without a word (cam-b review F7): the preview then falls back to the
/// system's choice in view, as the browser's does on its `exact` device id. Linux chooses among
/// its nodes by what they send (`camera_capture/linux/nodes.rs`), under the same rule.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) fn choose<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    wanted: Option<&str>,
) -> Result<usize, String> {
    let mut ids = ids.into_iter();
    match wanted {
        Some(want) => ids
            .position(|id| id == want)
            .ok_or_else(|| GONE.to_string()),
        None => ids
            .next()
            .map(|_| 0)
            .ok_or_else(|| "No camera was found.".to_string()),
    }
}

/// The words for a chosen camera that is not there.
pub(crate) const GONE: &str = "That camera is not there any more.";

/// One of a device's own picture modes: its size and frame rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

/// The mode to ask a device for, from the modes it lists (Media Foundation's, or a PipeWire
/// node's `EnumFormat`): at least 25 frames a second where there is one, then the smallest that
/// holds the picture `want`ed (a larger one is scaled down, never one scaled up), else the
/// largest smaller one. None for an empty list.
pub(crate) fn pick_mode(modes: &[Mode], want: Want) -> Option<usize> {
    let fluid = |m: &Mode| m.fps >= 25.0;
    let holds = |m: &Mode| m.width >= want.width && m.height >= want.height;
    let area = |m: &Mode| u64::from(m.width) * u64::from(m.height);
    let pool: Vec<usize> = if modes.iter().any(fluid) {
        (0..modes.len()).filter(|&i| fluid(&modes[i])).collect()
    } else {
        (0..modes.len()).collect()
    };
    let big = pool
        .iter()
        .copied()
        .filter(|&i| holds(&modes[i]))
        .min_by_key(|&i| (area(&modes[i]), (1000.0 / modes[i].fps.max(1.0)) as u64));
    big.or_else(|| pool.iter().copied().max_by_key(|&i| area(&modes[i])))
}

/// A stand-in device for tests: a grey 640x360 YUY2 picture every 10 ms until it is closed. The
/// flag says when its thread ended (the device closed).
#[cfg(test)]
pub(crate) fn stand_in(slot: Arc<PictureSlot>) -> (Capture, Arc<AtomicBool>) {
    stand_in_stalling(slot, Duration::ZERO)
}

/// The stand-in, with a device that takes `stall` to close once told to (a stalled driver).
#[cfg(test)]
pub(crate) fn stand_in_stalling(
    slot: Arc<PictureSlot>,
    stall: Duration,
) -> (Capture, Arc<AtomicBool>) {
    use voipc_share::camera_send::CameraPixels;
    let stop = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));
    let thread = std::thread::spawn({
        let (slot, stop, closed) = (slot.clone(), stop.clone(), closed.clone());
        move || {
            while !stop.load(Ordering::Relaxed) {
                slot.put(CameraFrame {
                    data: vec![0x80; CameraPixels::Yuyv.len(640, 360)],
                    width: 640,
                    height: 360,
                    pixels: CameraPixels::Yuyv,
                    full_range: false,
                    at: Instant::now(),
                });
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(stall);
            closed.store(true, Ordering::Relaxed);
        }
    });
    (Capture::new(stop, thread, slot), closed)
}

/// Packs `rows` rows of `row` bytes each, `stride` apart in `src` from `offset`, tight onto
/// `out`. False when `src` is too short for them.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub(crate) fn pack_rows(
    out: &mut Vec<u8>,
    src: &[u8],
    offset: usize,
    stride: usize,
    row: usize,
    rows: usize,
) -> bool {
    if rows == 0 {
        return true;
    }
    let stride = stride.max(row);
    let end = offset + stride * (rows - 1) + row;
    if end > src.len() {
        return false;
    }
    for r in 0..rows {
        let at = offset + r * stride;
        out.extend_from_slice(&src[at..at + row]);
    }
    true
}
