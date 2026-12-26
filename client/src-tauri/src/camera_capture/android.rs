//! The camera on Android: one of the phone's cameras opened through the NDK (`android/ffi.rs`),
//! its pictures read as YUV and turned upright for the way the phone is held (`upright.rs`). Its
//! light goes out when the capture's thread ends. The NDK's callbacks come on threads of its own
//! and only wake that thread, so nothing of ours is touched from two.

use std::ffi::{c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread::Thread;
use std::time::{Duration, Instant};

use tracing::{info, warn};
use voipc_share::camera_send::{CameraFrame, CameraPixels};

use super::lenses::{self, Lens};
use super::upright::{self, Plane};
use super::{
    choose, pick_mode, CameraDevice, Capture, Facing, Mode, PictureSlot, Want, CLOSE_WITHIN,
};

mod ffi;
use ffi::*;

/// How far the screen is turned from the phone's natural way, in degrees.
static SCREEN: AtomicI32 = AtomicI32::new(0);

/// Held while a camera of ours is open: a phone opens one at a time, and calls the next one busy.
static ONE: Mutex<()> = Mutex::new(());

/// Our turn at the phone's camera, once the one before closed. None when it took longer than
/// [`CLOSE_WITHIN`]: it was left behind, and the phone itself says whether another opens.
fn our_turn() -> Option<MutexGuard<'static, ()>> {
    let until = Instant::now() + CLOSE_WITHIN;
    loop {
        match ONE.try_lock() {
            Ok(turn) => return Some(turn),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// The pictures the reader holds at most: the one being read, and the next ones.
const HELD: i32 = 3;

pub(super) fn set_screen_turn(degrees: i32) {
    SCREEN.store(degrees, Ordering::Relaxed);
}

/// The phone's cameras, the front one first. Lists them without opening one, which needs no
/// permission.
pub(super) fn devices() -> Vec<CameraDevice> {
    let Some(manager) = manager() else {
        return Vec::new();
    };
    let lenses = ids(&manager)
        .into_iter()
        .filter_map(|id| {
            let facing = About::read(&manager, &id)?.facing;
            Some(Lens {
                id: id.into_string().ok()?,
                facing,
            })
        })
        .collect();
    lenses::devices(lenses)
}

pub(super) async fn open(
    device: Option<String>,
    want: Want,
    slot: Arc<PictureSlot>,
) -> Result<Capture, String> {
    let list = devices();
    let chosen = &list[choose(list.iter().map(|d| &*d.id), device.as_deref())?];
    let (id, facing) = (chosen.id.clone(), chosen.facing);
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("camera-capture".into())
        .spawn({
            let (slot, stop) = (slot.clone(), stop.clone());
            move || {
                let mut ready = Some(ready_tx);
                if let Err(e) = run(&id, want, &slot, &stop, &mut ready) {
                    warn!("camera capture: {e}");
                    match ready.take() {
                        Some(tx) => {
                            let _ = tx.send(Err(e));
                        }
                        // After the open: the camera's thread and the open's wait read why
                        None => slot.end(e),
                    }
                }
                slot.close();
            }
        })
        .map_err(|e| format!("The camera could not start: {e}"))?;
    let waiting = thread.thread().clone();
    let capture = Capture::new(stop, thread, slot)
        .unblocked_by(move || waiting.unpark())
        .facing_to(facing);
    match ready_rx.await {
        Ok(Ok(())) => Ok(capture),
        // The drop closes what opened and waits for the thread
        Ok(Err(e)) => Err(e),
        Err(_) => Err("The camera stopped as it opened.".into()),
    }
}

/// The capture thread: the camera `id` opened at the size `pick_mode` chooses, its pictures into
/// `slot` until `stop`, or until the phone takes it away.
fn run(
    id: &str,
    want: Want,
    slot: &PictureSlot,
    stop: &AtomicBool,
    ready: &mut Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
) -> Result<(), String> {
    // Given back last, once all below has closed
    let _turn = our_turn();
    let manager = manager().ok_or("This phone has no camera service.")?;
    let id = CString::new(id).map_err(|_| super::GONE)?;
    let about = About::read(&manager, &id).ok_or(super::GONE)?;
    let mode = pick_mode(&about.modes, want)
        .map(|i| about.modes[i])
        .ok_or("This camera offers no picture VoIPC can read.")?;
    let signal = Arc::new(Signal {
        thread: std::thread::current(),
        lost: Mutex::new(None),
    });
    // Kept for good, a few bytes per open: the NDK does not say when its last callback was
    let context = Arc::into_raw(signal.clone()).cast_mut().cast::<c_void>();

    // What opens below closes in the opposite order when this returns: the session, the device,
    // then the reader its pictures went to.
    // SAFETY: each call gets live objects made above it and a place for its own; `made` and
    // `opened` take only a success with an object. The callbacks' structs are copied by the NDK,
    // and their context lives for good.
    unsafe {
        let reader = made("image reader", AImageReader_delete, |out| {
            AImageReader_new(
                mode.width as i32,
                mode.height as i32,
                AIMAGE_FORMAT_YUV_420_888,
                HELD,
                out,
            )
        })?;
        let mut listener = AImageReader_ImageListener {
            context,
            on_image_available: Some(on_image),
        };
        AImageReader_setImageListener(reader.0, &mut listener);
        // The reader's own: gone with it
        let mut window = std::ptr::null_mut();
        if AImageReader_getWindow(reader.0, &mut window) != AMEDIA_OK {
            return Err("The camera did not start (no picture window).".into());
        }

        let mut callbacks = ACameraDevice_StateCallbacks {
            context,
            on_disconnected,
            on_error,
        };
        let device = made("device", close_device, |out| {
            ACameraManager_openCamera(manager.0, id.as_ptr(), &mut callbacks, out)
        })?;
        let request = made("request", ACaptureRequest_free, |out| {
            ACameraDevice_createCaptureRequest(device.0, TEMPLATE_PREVIEW, out)
        })?;
        let target = made("target", ACameraOutputTarget_free, |out| {
            ACameraOutputTarget_create(window, out)
        })?;
        worked("target", ACaptureRequest_addTarget(request.0, target.0))?;
        let outputs = made("outputs", ACaptureSessionOutputContainer_free, |out| {
            ACaptureSessionOutputContainer_create(out)
        })?;
        let output = made("output", ACaptureSessionOutput_free, |out| {
            ACaptureSessionOutput_create(window, out)
        })?;
        worked(
            "output",
            ACaptureSessionOutputContainer_add(outputs.0, output.0),
        )?;
        let told = ACameraCaptureSession_stateCallbacks {
            context,
            on_closed: on_session,
            on_ready: on_session,
            on_active: on_session,
        };
        let session = made("session", ACameraCaptureSession_close, |out| {
            ACameraDevice_createCaptureSession(device.0, outputs.0, &told, out)
        })?;
        let mut requests = [request.0];
        worked(
            "start",
            ACameraCaptureSession_setRepeatingRequest(
                session.0,
                std::ptr::null_mut(),
                1,
                requests.as_mut_ptr(),
                std::ptr::null_mut(),
            ),
        )?;
        info!(
            width = mode.width,
            height = mode.height,
            facing = ?about.facing,
            sensor = about.sensor,
            fps = ?rates(&request),
            "camera open"
        );
        if let Some(tx) = ready.take() {
            let _ = tx.send(Ok(()));
        }
        while !stop.load(Ordering::Relaxed) {
            if let Some(why) = signal.lost() {
                return Err(why);
            }
            match Picture::latest(&reader) {
                Some(picture) => match picture.upright(&about) {
                    Some(frame) => slot.put(frame),
                    None => return Err("The camera sent a picture VoIPC cannot read.".into()),
                },
                // Woken by the next picture, by the camera's end, or by the capture's drop
                None => std::thread::park_timeout(Duration::from_secs(1)),
            }
        }
    }
    Ok(())
}

/// What the NDK's callbacks leave for the capture's thread, and how they wake it.
struct Signal {
    thread: Thread,
    /// Why the camera went away, in the person's words.
    lost: Mutex<Option<String>>,
}

impl Signal {
    fn lost(&self) -> Option<String> {
        self.lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn lose(&self, why: &str) {
        self.lost
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(|| why.to_string());
        self.thread.unpark();
    }
}

/// The capture's [`Signal`] from a callback's context.
///
/// # Safety
/// `context` is the one `run` made, which is never freed.
unsafe fn signal<'a>(context: *mut c_void) -> &'a Signal {
    &*context.cast::<Signal>()
}

unsafe extern "C" fn on_image(context: *mut c_void, _: *mut AImageReader) {
    signal(context).thread.unpark();
}

unsafe extern "C" fn on_disconnected(context: *mut c_void, _: *mut ACameraDevice) {
    signal(context).lose("Another app took the camera, or the phone turned it off.");
}

unsafe extern "C" fn on_error(context: *mut c_void, _: *mut ACameraDevice, error: c_int) {
    warn!(error, "the camera's device failed");
    signal(context).lose(&match error {
        ERROR_CAMERA_IN_USE | ERROR_MAX_CAMERAS_IN_USE => {
            words("device", ACAMERA_ERROR_CAMERA_IN_USE)
        }
        // It ran: its own failure, or the phone's switch for every camera, which says no more
        _ => "The camera stopped: the phone turned it off, or it failed.".into(),
    });
}

unsafe extern "C" fn on_session(_: *mut c_void, _: *mut ACameraCaptureSession) {}

/// The words the person reads for a camera call that failed at `step`.
fn words(step: &str, status: c_int) -> String {
    match status {
        ACAMERA_ERROR_CAMERA_IN_USE | ACAMERA_ERROR_MAX_CAMERA_IN_USE => {
            "Another app is using the camera.".into()
        }
        ACAMERA_ERROR_CAMERA_DISABLED => "The camera is turned off on this phone.".into(),
        ACAMERA_ERROR_PERMISSION_DENIED => "VoIPC may not use the camera on this phone.".into(),
        _ => format!("The camera did not start ({step}, {status})."),
    }
}

/// An object of the NDK's, and what ends it.
struct Owned<T>(*mut T, unsafe extern "C" fn(*mut T));

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        // SAFETY: made by the NDK and live until here, ended once by its own call
        unsafe { (self.1)(self.0) }
    }
}

/// The object `make` puts in its place, ended by `end`; its words when it did not.
fn made<T>(
    step: &str,
    end: unsafe extern "C" fn(*mut T),
    make: impl FnOnce(*mut *mut T) -> c_int,
) -> Result<Owned<T>, String> {
    let mut object = std::ptr::null_mut();
    worked(step, make(&mut object))?;
    if object.is_null() {
        return Err(words(step, 0));
    }
    Ok(Owned(object, end))
}

fn worked(step: &str, status: c_int) -> Result<(), String> {
    match status {
        ACAMERA_OK => Ok(()),
        _ => Err(words(step, status)),
    }
}

/// `ACameraDevice_close` without its answer: nothing is left to do when it fails.
unsafe extern "C" fn close_device(device: *mut ACameraDevice) {
    ACameraDevice_close(device);
}

fn manager() -> Option<Owned<ACameraManager>> {
    // SAFETY: no argument; what it makes is ours to delete
    let manager = unsafe { ACameraManager_create() };
    (!manager.is_null()).then_some(Owned(manager, ACameraManager_delete))
}

/// The ids of the phone's cameras.
fn ids(manager: &Owned<ACameraManager>) -> Vec<CString> {
    // SAFETY: a live manager; the list holds `num_cameras` NUL-terminated ids until it is
    // deleted, and they are copied before that
    unsafe {
        let list = made("list", ACameraManager_deleteCameraIdList, |out| {
            ACameraManager_getCameraIdList(manager.0, out)
        });
        let Ok(list) = list else {
            return Vec::new();
        };
        (0..(*list.0).num_cameras.max(0) as usize)
            .map(|i| CStr::from_ptr(*(*list.0).camera_ids.add(i)).to_owned())
            .collect()
    }
}

/// What the phone says of one camera.
struct About {
    facing: Option<Facing>,
    /// How its sensor sits in the phone, in degrees.
    sensor: i32,
    /// The sizes it sends as YUV.
    modes: Vec<Mode>,
}

impl About {
    /// None for a camera that takes no ordinary pictures (a depth or infrared one).
    fn read(manager: &Owned<ACameraManager>, id: &CStr) -> Option<Self> {
        // SAFETY: a live manager and id; what it hands out is ours to free
        let data = made("camera", ACameraMetadata_free, |out| unsafe {
            ACameraManager_getCameraCharacteristics(manager.0, id.as_ptr(), out)
        })
        .ok()?;
        let bytes = |tag| entry::<u8>(&data, tag, ACAMERA_TYPE_BYTE);
        let ints = |tag| entry::<i32>(&data, tag, ACAMERA_TYPE_INT32);
        if !bytes(ACAMERA_REQUEST_AVAILABLE_CAPABILITIES)
            .contains(&ACAMERA_REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE)
        {
            return None;
        }
        Some(About {
            facing: match bytes(ACAMERA_LENS_FACING).first() {
                Some(&ACAMERA_LENS_FACING_FRONT) => Some(Facing::User),
                Some(&ACAMERA_LENS_FACING_BACK) => Some(Facing::Environment),
                _ => None,
            },
            sensor: ints(ACAMERA_SENSOR_ORIENTATION)
                .first()
                .copied()
                .unwrap_or(0),
            // Each four numbers: the format, the size, and whether it is one the camera takes in
            modes: ints(ACAMERA_SCALER_AVAILABLE_STREAM_CONFIGURATIONS)
                .chunks_exact(4)
                .filter(|c| c[0] == AIMAGE_FORMAT_YUV_420_888 && c[3] == 0)
                .map(|c| Mode {
                    width: c[1].max(0) as u32,
                    height: c[2].max(0) as u32,
                    // Every one of these as fast as the light lets it
                    fps: 30.0,
                })
                .collect(),
        })
    }
}

/// The pictures a second the phone lets this request vary between, the fewer the darker it is.
fn rates(request: &Owned<ACaptureRequest>) -> &[i32] {
    // SAFETY: a live request and a place for the entry
    values(request, ACAMERA_TYPE_INT32, |entry| unsafe {
        ACaptureRequest_getConstEntry(request.0, ACAMERA_CONTROL_AE_TARGET_FPS_RANGE, entry)
    })
}

/// The values of `tag`, whose type is `kind` (which is `T`); none when it is not there.
fn entry<T>(data: &Owned<ACameraMetadata>, tag: u32, kind: u8) -> &[T] {
    // SAFETY: live metadata and a place for the entry
    values(data, kind, |entry| unsafe {
        ACameraMetadata_getConstEntry(data.0, tag, entry)
    })
}

/// The values `read` finds in `held`, which keeps them.
fn values<O, T>(
    _held: &Owned<O>,
    kind: u8,
    read: impl FnOnce(*mut ACameraMetadata_const_entry) -> c_int,
) -> &[T] {
    let mut entry = ACameraMetadata_const_entry {
        tag: 0,
        kind: 0,
        count: 0,
        data: std::ptr::null(),
    };
    let status = read(&mut entry);
    if status != ACAMERA_OK || entry.kind != kind || entry.count == 0 || entry.data.is_null() {
        return &[];
    }
    // SAFETY: `count` values of the type `kind` names, inside what `_held` keeps
    unsafe { std::slice::from_raw_parts(entry.data.cast::<T>(), entry.count as usize) }
}

/// A picture the reader lends us.
struct Picture(Owned<AImage>);

impl Picture {
    /// The newest one, the older ones dropped; None when none came since.
    fn latest(reader: &Owned<AImageReader>) -> Option<Self> {
        // SAFETY: a live reader, and a place for the picture
        made("picture", AImage_delete, |out| unsafe {
            AImageReader_acquireLatestImage(reader.0, out)
        })
        .ok()
        .map(Picture)
    }

    /// It as the camera's frame path takes it: tight, and upright for how the phone is held now.
    fn upright(&self, about: &About) -> Option<CameraFrame> {
        let image = self.0 .0;
        let (mut width, mut height) = (0, 0);
        // SAFETY: a live picture, and places for its numbers; each plane's bytes stay readable
        // until the picture is deleted, after this returns
        let planes = unsafe {
            if AImage_getWidth(image, &mut width) != AMEDIA_OK
                || AImage_getHeight(image, &mut height) != AMEDIA_OK
            {
                return None;
            }
            [plane(image, 0)?, plane(image, 1)?, plane(image, 2)?]
        };
        let turn = upright::turn(about.sensor, about.facing, SCREEN.load(Ordering::Relaxed));
        let (width, height) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
        let (data, width, height) = upright::upright(planes, width, height, turn)?;
        Some(CameraFrame {
            data,
            width: width as u32,
            height: height as u32,
            pixels: CameraPixels::I420,
            // A camera's YUV_420_888 is JPEG's: BT.601 over 0-255
            full_range: true,
            at: Instant::now(),
        })
    }
}

/// One plane of a picture: 0 Y, 1 U, 2 V.
///
/// # Safety
/// `image` is live, and stays so for as long as the plane is read.
unsafe fn plane<'a>(image: *const AImage, which: c_int) -> Option<Plane<'a>> {
    let (mut data, mut len, mut row, mut pixel) = (std::ptr::null_mut(), 0, 0, 0);
    let read = AImage_getPlaneData(image, which, &mut data, &mut len) == AMEDIA_OK
        && AImage_getPlaneRowStride(image, which, &mut row) == AMEDIA_OK
        && AImage_getPlanePixelStride(image, which, &mut pixel) == AMEDIA_OK;
    if !read || data.is_null() {
        return None;
    }
    Some(Plane {
        data: std::slice::from_raw_parts(data, usize::try_from(len).ok()?),
        row: usize::try_from(row).ok()?,
        pixel: usize::try_from(pixel).ok()?,
    })
}
