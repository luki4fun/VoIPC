//! The camera test in Settings (1.18): a camera opened outside any call, its picture shown in
//! the main window only (`camera-test-picture`, a JPEG as our own tile's, `camera_preview.rs`),
//! never encoded or sent. One test at a time. It is refused while the call's camera holds a
//! device, the call's camera closes it before it opens (`open_camera_preview`), and it closes when
//! Settings stops it, when its device dies (`camera-test-error`, in the capture's words) or when
//! the window goes to the tray. The browser's twin is `web/backend/camera-test.ts`.

#[cfg(not(target_os = "android"))]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(target_os = "android"))]
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(not(target_os = "android"))]
use std::time::Duration;

use tauri::State;

use crate::app_state::AppState;
#[cfg(not(target_os = "android"))]
use crate::camera_capture::{self, Capture, PictureSlot, CLOSE_WITHIN};
#[cfg(not(target_os = "android"))]
use crate::camera_preview::OwnPreview;

/// The words for a test asked for while the call's camera holds a device.
pub(crate) const IN_CALL: &str = "Your camera is on in the call: its picture is your own tile.";

/// The words for a device that stopped without saying why.
#[cfg(not(target_os = "android"))]
const DIED: &str = "The camera stopped (it was unplugged or taken by another app).";

/// How long the picture thread waits for a picture before it looks again whether to stop.
#[cfg(not(target_os = "android"))]
const WAIT: Duration = Duration::from_millis(250);

/// What the test tells the main window: its picture (`camera-test-picture`, None once it ends),
/// or why its device stopped (`camera-test-error`).
#[cfg(not(target_os = "android"))]
pub(crate) enum Told {
    Picture(Option<String>),
    Stopped(String),
}

#[cfg(not(target_os = "android"))]
pub(crate) type Tell = Arc<dyn Fn(Told) + Send + Sync>;

/// The one camera test (Tauri state).
#[derive(Default)]
pub(crate) struct CameraTest {
    /// Bumped by every open and close: an open they overtook drops its device.
    #[cfg(not(target_os = "android"))]
    gen: AtomicU64,
    #[cfg(not(target_os = "android"))]
    running: Mutex<Option<Running>>,
}

/// A test that runs: its device, and the thread that turns its pictures into the window's.
#[cfg(not(target_os = "android"))]
struct Running {
    capture: Capture,
    slot: Arc<PictureSlot>,
    /// Set before its slot closes on purpose: the picture thread then says nothing.
    stopping: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
    tell: Tell,
}

#[cfg(not(target_os = "android"))]
impl CameraTest {
    /// Opens `device` (None: the system's choice) for the test, in place of one that runs, and
    /// answers once its first picture came. Err in the person's words.
    pub(crate) async fn open(&self, device: Option<String>, tell: Tell) -> Result<(), String> {
        let gen = self.begin().await;
        let slot = PictureSlot::new();
        let capture = camera_capture::open(device, slot.clone()).await?;
        self.start(gen, capture, slot, tell)
    }

    /// A new open's turn: the test that runs ends first.
    async fn begin(&self) -> u64 {
        let gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(old) = self.take() {
            finish(old).await;
        }
        gen
    }

    /// The device opened in turn `gen` runs as the test; one whose turn was overtaken (a close,
    /// another open) closes instead.
    fn start(
        &self,
        gen: u64,
        capture: Capture,
        slot: Arc<PictureSlot>,
        tell: Tell,
    ) -> Result<(), String> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if self.gen.load(Ordering::SeqCst) != gen {
            drop(running);
            camera_capture::close_apart(capture, CLOSE_WITHIN, |_| {});
            return Err("The camera test was stopped meanwhile.".into());
        }
        let stopping = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("camera-test".into())
            .spawn({
                let (slot, stopping, tell) = (slot.clone(), stopping.clone(), tell.clone());
                move || pictures(&slot, &stopping, &tell)
            });
        let thread = match thread {
            Ok(t) => t,
            Err(e) => {
                drop(running);
                camera_capture::close_apart(capture, CLOSE_WITHIN, |_| {});
                return Err(format!("The camera test could not start: {e}"));
            }
        };
        tracing::info!("camera test open");
        *running = Some(Running {
            capture,
            slot,
            stopping,
            thread,
            tell,
        });
        Ok(())
    }

    /// The test ends: its device closes (waited for up to [`CLOSE_WITHIN`], so a camera opened
    /// right after finds it free) and the window's picture goes.
    pub(crate) async fn close(&self) {
        self.gen.fetch_add(1, Ordering::SeqCst);
        if let Some(running) = self.take() {
            finish(running).await;
        }
    }

    /// Whether a test runs.
    #[cfg(test)]
    fn running(&self) -> bool {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn take(&self) -> Option<Running> {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

#[cfg(target_os = "android")]
impl CameraTest {
    pub(crate) async fn close(&self) {}
}

/// Ends `running`: its picture thread first, then its device, on a thread of its own.
#[cfg(not(target_os = "android"))]
async fn finish(running: Running) {
    let Running {
        capture,
        slot,
        stopping,
        thread,
        tell,
    } = running;
    stopping.store(true, Ordering::SeqCst);
    slot.close();
    let (closed_tx, closed) = tokio::sync::oneshot::channel();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = thread.join();
        camera_capture::close_apart(capture, CLOSE_WITHIN, move |_| {
            let _ = closed_tx.send(());
        });
    });
    let _ = tokio::time::timeout(CLOSE_WITHIN + WAIT, closed).await;
    tell(Told::Picture(None));
    tracing::info!("camera test closed");
}

/// The test's pictures to the window until it stops; a device that stops by itself is said.
#[cfg(not(target_os = "android"))]
fn pictures(slot: &PictureSlot, stopping: &AtomicBool, tell: &Tell) {
    let mut preview = OwnPreview::default();
    loop {
        if let Some(frame) = slot.take(WAIT) {
            if let Some(url) = preview.show(&frame) {
                tell(Told::Picture(Some(url)));
            }
            continue;
        }
        if stopping.load(Ordering::SeqCst) {
            return;
        }
        if !slot.is_open() || slot.stalled() {
            let why = slot.why_stopped().unwrap_or_else(|| DIED.to_string());
            tracing::warn!("camera test: {why}");
            tell(Told::Stopped(why));
            return;
        }
    }
}

/// What the test tells, to the main window.
#[cfg(not(target_os = "android"))]
fn to_window(app: &tauri::AppHandle) -> Tell {
    use tauri::Emitter;
    let app = app.clone();
    Arc::new(move |told| {
        let _ = match told {
            Told::Picture(url) => app.emit_to(
                "main",
                "camera-test-picture",
                serde_json::json!({ "url": url }),
            ),
            Told::Stopped(reason) => app.emit_to(
                "main",
                "camera-test-error",
                serde_json::json!({ "reason": reason }),
            ),
        };
    })
}

/// Opens the camera test on `device_id` (none or empty: the system's choice).
#[tauri::command]
pub async fn open_camera_test(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    test: State<'_, CameraTest>,
    device_id: Option<String>,
) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    {
        let device = crate::network::camera::device_id(device_id)?;
        if crate::network::camera::call_holds_device(&state).await {
            return Err(IN_CALL.into());
        }
        test.open(device, to_window(&app)).await
    }
    #[cfg(target_os = "android")]
    {
        let _ = (app, state, test, device_id);
        Err("This device cannot test a camera.".into())
    }
}

/// Ends the camera test: its device closes.
#[tauri::command]
pub async fn close_camera_test(test: State<'_, CameraTest>) -> Result<(), ()> {
    test.close().await;
    Ok(())
}

/// The main window went to the tray: the test's device closes, as the call's camera does
/// (privacy rule 3).
#[cfg(not(target_os = "android"))]
pub(crate) fn window_hidden(app: &tauri::AppHandle) {
    use tauri::Manager;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        app.state::<CameraTest>().close().await;
    });
}

#[cfg(all(test, not(target_os = "android")))]
mod tests;
