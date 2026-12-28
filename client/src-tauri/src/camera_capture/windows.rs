//! The camera on Windows: Media Foundation's video capture devices, one opened through a source
//! reader that hands its pictures over as NV12 (it decodes a camera's MJPEG or converts its YUY2
//! itself), at the mode `pick_mode` chooses; the source is shut down when the capture ends, on
//! every path, and from the capture's drop too, so a read waiting on a stalled camera returns.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use tracing::{info, warn};
use voipc_share::camera_send::{CameraFrame, CameraPixels};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample,
    IMFSourceReader, MF2DBuffer_LockFlags_Read, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFMediaType_Video,
    MFNominalRange_0_255, MFShutdown, MFStartup, MFVideoFormat_NV12, MFSTARTUP_LITE,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

use super::{
    choose, libraries_ready, pack_rows, pick_mode, remember_devices, CameraDevice, Capture, Mode,
    PictureSlot, Want, MEDIA_FOUNDATION, NO_MEDIA_FOUNDATION,
};

/// Whether Media Foundation is on this machine, asked once before any call into it: the exe
/// delay-loads it (`build.rs`), and a delay-loaded call into a library that is not there would
/// end the process, so the capture's `open` asks this before anything here calls into it.
pub(super) fn ready() -> Result<(), &'static str> {
    static READY: OnceLock<Result<(), &'static str>> = OnceLock::new();
    *READY.get_or_init(|| {
        let ready = libraries_ready(&MEDIA_FOUNDATION, loads_from_system32, NO_MEDIA_FOUNDATION);
        if ready.is_err() {
            warn!("no Media Foundation on this Windows: the camera cannot open here");
        }
        ready
    })
}

/// Loads `dll` from System32 only, and keeps it loaded: the delay-load's own load by name then
/// finds this copy, never one beside the exe.
fn loads_from_system32(dll: &str) -> bool {
    let name: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a NUL-terminated name that outlives the call; the module is never freed
    unsafe { LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.is_ok()
}

pub(super) async fn open(
    device: Option<String>,
    want: Want,
    slot: Arc<PictureSlot>,
) -> Result<Capture, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let open = Arc::new(OpenSource::default());
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new()
        .name("camera-capture".into())
        .spawn({
            let (slot, stop, open) = (slot.clone(), stop.clone(), open.clone());
            move || {
                let mut ready = Some(ready_tx);
                // SAFETY: COM and Media Foundation are started and ended on this thread, around
                // every call below
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let started = unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) };
                let result = match &started {
                    Ok(()) => run(device, want, &slot, &stop, &open, &mut ready),
                    Err(e) => Err(format!("Media Foundation did not start ({e}).")),
                };
                if let Err(e) = result {
                    warn!("camera capture: {e}");
                    if let Some(tx) = ready.take() {
                        let _ = tx.send(Err(e));
                    }
                }
                slot.close();
                if started.is_ok() {
                    let _ = unsafe { MFShutdown() };
                }
                if com.is_ok() {
                    unsafe { CoUninitialize() };
                }
            }
        })
        .map_err(|e| format!("The camera could not start: {e}"))?;
    // The drop shuts the source down itself: a `ReadSample` waiting on a stalled camera returns
    // (cam-b review F1), and the light goes out without waiting for the next picture
    let capture = Capture::new(stop, thread, slot).unblocked_by(move || open.shut_down());
    match ready_rx.await {
        Ok(Ok(devices)) => {
            remember_devices(devices);
            Ok(capture)
        }
        Ok(Err(e)) => Err(e),
        Err(_) => Err("The camera stopped as it opened.".into()),
    }
}

/// The source being read, shared with the capture's drop, which shuts it down to end a read
/// that waits on the device. Taken by whoever shuts it down first; the capture thread takes it
/// back before Media Foundation ends.
#[derive(Default)]
struct OpenSource(Mutex<Option<Source>>);

/// A media source handed between threads.
struct Source(IMFMediaSource);

// SAFETY: Media Foundation's media sources are free-threaded: they are made for calls from any
// thread of the multithreaded apartment, which the capture thread joined (`COINIT_MULTITHREADED`)
// and which a thread without COM of its own belongs to implicitly while that one lives. Only
// `Shutdown` is called from the other thread, under the lock, and the capture thread takes the
// source back before it ends Media Foundation and COM.
unsafe impl Send for Source {}

impl OpenSource {
    fn hold(&self, source: &IMFMediaSource) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Source(source.clone()));
    }

    /// Shuts the source down, once, from whichever thread comes first.
    fn shut_down(&self) {
        if let Some(Source(source)) = self.0.lock().unwrap_or_else(PoisonError::into_inner).take() {
            // SAFETY: a live source; a second shutdown (the capture thread's) answers
            // MF_E_SHUTDOWN and does nothing
            let _ = unsafe { source.Shutdown() };
        }
    }
}

/// Shuts the source down however `run` leaves (cam-b review F8: an error path used to release
/// it without), after the reader declared below it is gone.
struct ShutOnDrop<'a>(&'a OpenSource);

impl Drop for ShutOnDrop<'_> {
    fn drop(&mut self) {
        self.0.shut_down();
    }
}

/// An attribute's string, or empty.
fn string(attrs: &IMFAttributes, key: &windows::core::GUID) -> String {
    let mut value = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: Media Foundation allocates the string; it is read, then freed with CoTaskMemFree
    unsafe {
        if attrs.GetAllocatedString(key, &mut value, &mut len).is_err() || value.is_null() {
            return String::new();
        }
        let text = value.to_string().unwrap_or_default();
        CoTaskMemFree(Some(value.0 as *const _));
        text
    }
}

/// The video capture devices, each with its id (the symbolic link) and name.
fn devices() -> Result<Vec<(IMFActivate, CameraDevice)>, String> {
    // SAFETY: the array Media Foundation hands back is read once, each entry taken out of it,
    // then freed with CoTaskMemFree as documented
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).map_err(|e| e.to_string())?;
        let attrs = attrs.ok_or("no attributes")?;
        attrs
            .SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )
            .map_err(|e| e.to_string())?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFEnumDeviceSources(&attrs, &mut list, &mut count).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        if !list.is_null() {
            for entry in std::slice::from_raw_parts_mut(list, count as usize) {
                if let Some(activate) = entry.take() {
                    let device = CameraDevice {
                        id: string(
                            &activate,
                            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                        ),
                        label: string(&activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME),
                        facing: None,
                    };
                    out.push((activate, device));
                }
            }
            CoTaskMemFree(Some(list as *const _));
        }
        Ok(out)
    }
}

/// A media type's size and frame rate.
fn mode_of(t: &IMFMediaType) -> Option<Mode> {
    // SAFETY: plain attribute reads on a live media type
    unsafe {
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let rate = t.GetUINT64(&MF_MT_FRAME_RATE).ok().unwrap_or(30 << 32 | 1);
        let (num, den) = ((rate >> 32) as u32, (rate & 0xffff_ffff) as u32);
        Some(Mode {
            width: (size >> 32) as u32,
            height: (size & 0xffff_ffff) as u32,
            fps: f64::from(num) / f64::from(den.max(1)),
        })
    }
}

/// The size and frame rate the reader hands its pictures over at now, and whether they are full
/// range.
fn picture_format(reader: &IMFSourceReader, stream: u32) -> Result<(Mode, bool), String> {
    // SAFETY: plain reads on a live reader and its media type
    unsafe {
        let current = reader
            .GetCurrentMediaType(stream)
            .map_err(|e| e.to_string())?;
        let Some(mode) = mode_of(&current) else {
            return Err("The camera gave no picture size.".into());
        };
        let full_range = current
            .GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE)
            .is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
        Ok((mode, full_range))
    }
}

fn run(
    wanted: Option<String>,
    want: Want,
    slot: &Arc<PictureSlot>,
    stop: &AtomicBool,
    open: &OpenSource,
    ready: &mut Option<tokio::sync::oneshot::Sender<Result<Vec<CameraDevice>, String>>>,
) -> Result<(), String> {
    let found = devices()?;
    let listed: Vec<CameraDevice> = found.iter().map(|(_, d)| d.clone()).collect();
    let index = choose(found.iter().map(|(_, d)| d.id.as_str()), wanted.as_deref())?;
    let Some((activate, chosen)) = found.into_iter().nth(index) else {
        return Err("No camera was found.".into());
    };
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    // SAFETY: Media Foundation calls on this thread's live objects; the reader and the source
    // are released (the source shut down) before the thread ends
    unsafe {
        let source: IMFMediaSource = activate
            .ActivateObject()
            .map_err(|e| format!("The camera could not be opened ({e})."))?;
        open.hold(&source);
        // Declared before the reader: the reader goes first, then the source is shut down
        let _shut = ShutOnDrop(open);
        // A close asked for while it activated: the drop's shutdown found nothing to shut
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let reader = open_reader(&source, stream, want)?;
        let (mut mode, mut full_range) = picture_format(&reader, stream)?;
        info!(
            camera = %chosen.label,
            width = mode.width,
            height = mode.height,
            fps = mode.fps,
            full_range,
            "camera open"
        );
        if let Some(tx) = ready.take() {
            let _ = tx.send(Ok(listed));
        }
        while !stop.load(Ordering::Relaxed) {
            let mut flags = 0u32;
            let mut sample: Option<IMFSample> = None;
            if let Err(e) =
                reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
            {
                warn!("camera read: {e}");
                break;
            }
            let ended = (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32;
            if flags & ended != 0 {
                warn!("the camera went away");
                break;
            }
            // The device changed its picture meanwhile (another app, its driver): this sample is
            // in the new one already
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                (mode, full_range) = picture_format(&reader, stream)?;
                info!(
                    width = mode.width,
                    height = mode.height,
                    full_range,
                    "camera picture changed"
                );
            }
            let Some(sample) = sample else { continue };
            if let Some(frame) = picture(&sample, mode.width, mode.height, full_range) {
                slot.put(frame);
            }
        }
        drop(reader);
        info!("camera closed");
    }
    Ok(())
}

/// A source reader on `source` that hands over NV12 at the mode `pick_mode` chose.
unsafe fn open_reader(
    source: &IMFMediaSource,
    stream: u32,
    want: Want,
) -> Result<IMFSourceReader, String> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1).map_err(|e| e.to_string())?;
        let attrs = attrs.ok_or("no attributes")?;
        // Lets the reader decode MJPEG and convert YUY2 to the NV12 asked for
        attrs
            .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
            .map_err(|e| e.to_string())?;
        let reader = MFCreateSourceReaderFromMediaSource(source, &attrs)
            .map_err(|e| format!("The camera could not be read ({e})."))?;
        let mut native = Vec::new();
        while let Ok(t) = reader.GetNativeMediaType(stream, native.len() as u32) {
            native.push(t);
        }
        let modes: Vec<Mode> = native
            .iter()
            .map(|t| {
                mode_of(t).unwrap_or(Mode {
                    width: 0,
                    height: 0,
                    fps: 0.0,
                })
            })
            .collect();
        if let Some(i) = pick_mode(&modes, want) {
            let _ = reader.SetCurrentMediaType(stream, None, &native[i]);
        }
        let out = MFCreateMediaType().map_err(|e| e.to_string())?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| e.to_string())?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
            .map_err(|e| e.to_string())?;
        reader
            .SetCurrentMediaType(stream, None, &out)
            .map_err(|e| format!("The camera gives no picture this app reads ({e})."))?;
        Ok(reader)
    }
}

/// One sample as a tight NV12 picture; None when it is not whole.
unsafe fn picture(
    sample: &IMFSample,
    width: u32,
    height: u32,
    full_range: bool,
) -> Option<CameraFrame> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ok()?;
        let (w, h) = (width as usize, height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        let mut out = Vec::with_capacity(CameraPixels::Nv12.len(width, height));
        // The buffer says how long it is: a picture it is too short for is not whole, whatever
        // size the reader named. One that cannot say goes the plain way below
        if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
            let (mut scan0, mut start) = (std::ptr::null_mut::<u8>(), std::ptr::null_mut::<u8>());
            let (mut pitch, mut len) = (0i32, 0u32);
            two.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut scan0,
                &mut pitch,
                &mut start,
                &mut len,
            )
            .ok()?;
            let whole = pitch > 0 && !start.is_null() && scan0 >= start && {
                let (stride, first) = (pitch as usize, scan0 as usize - start as usize);
                let raw = std::slice::from_raw_parts(start, len as usize);
                pack_rows(&mut out, raw, first, stride, w, h)
                    && pack_rows(&mut out, raw, first + stride * h, stride, 2 * cw, ch)
            };
            let _ = two.Unlock2D();
            if !whole {
                return None;
            }
        } else {
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut data, None, Some(&mut len)).ok()?;
            let whole = !data.is_null() && {
                let raw = std::slice::from_raw_parts(data, len as usize);
                pack_rows(&mut out, raw, 0, w, w, h)
                    && pack_rows(&mut out, raw, w * h, w, 2 * cw, ch)
            };
            let _ = buffer.Unlock();
            if !whole {
                return None;
            }
        }
        Some(CameraFrame {
            data: out,
            width,
            height,
            pixels: CameraPixels::Nv12,
            full_range,
            at: Instant::now(),
        })
    }
}
