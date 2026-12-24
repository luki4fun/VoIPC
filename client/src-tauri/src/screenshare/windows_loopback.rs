//! The share's sound on Windows 10 2004 and later: WASAPI process loopback of every process
//! but VoIPC's own tree, so viewers never hear the call's voices or VoIPC's sounds back through
//! a share (row 5.1, op F1). `windows.rs` falls back to the endpoint loopback where it fails.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::info;
use windows::core::{implement, IUnknown, Interface, Ref, HRESULT};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, BLOB, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use super::AudioProcessor;

/// What we ask the virtual device for: it has no mix format of its own, and converts to this.
pub(crate) const RATE: u32 = 48_000;
pub(crate) const CHANNELS: u16 = 2;
/// WAVE_FORMAT_IEEE_FLOAT
const IEEE_FLOAT: u16 = 3;
/// The capture buffer, 100 ns units (20 ms, one Opus frame)
const BUFFER_HNS: i64 = 200_000;
/// The capture thread's longest wait for a buffer: the share sound's 20 ms clock
const TICK_MS: u32 = 20;
/// How long activation may take before the endpoint loopback is used instead
const ACTIVATE_WAIT: Duration = Duration::from_secs(3);

/// A running process-loopback capture. Dropping it stops the capture and joins its thread.
pub(crate) struct ProcessLoopback {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for ProcessLoopback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Start capturing every process's sound but ours into `processor` (set to 48 kHz stereo).
/// Err when this Windows has no process loopback (before 10 2004) or it cannot start; one that
/// stops later says why through `stopped`.
pub(crate) fn start(
    processor: Arc<Mutex<AudioProcessor>>,
    active: Arc<AtomicBool>,
    stopped: impl FnOnce(&str) + Send + 'static,
) -> Result<ProcessLoopback, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
    let thread_stop = stop.clone();
    let thread = std::thread::Builder::new()
        .name("share-sound".into())
        .spawn(move || {
            // COM for this thread: the audio client lives and is read here
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            match open(std::process::id()) {
                Ok((client, capture)) => {
                    let _ = ready_tx.send(Ok(()));
                    if let Err(e) = run(&client, &capture, &processor, &active, &thread_stop) {
                        stopped(&format!("process loopback stopped: {e}"));
                    }
                    let _ = unsafe { client.Stop() };
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
            if com.is_ok() {
                unsafe { CoUninitialize() };
            }
        })
        .map_err(|e| format!("share sound thread: {e}"))?;
    let mut handle = ProcessLoopback {
        stop,
        thread: Some(thread),
    };
    match ready_rx.recv_timeout(ACTIVATE_WAIT + Duration::from_secs(1)) {
        Ok(Ok(())) => {
            info!("share sound: process loopback, VoIPC's own playback left out");
            Ok(handle)
        }
        Ok(Err(e)) => Err(e),
        Err(_) => {
            // Leave the thread to end on its own: joining it here could wait on Windows
            handle.thread = None;
            handle.stop.store(true, Ordering::Relaxed);
            Err("process loopback did not start in time".into())
        }
    }
}

/// Signals the activation's end; its result is read from the operation afterwards.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Mutex<Option<mpsc::Sender<()>>>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        if let Some(done) = self.0.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = done.send(());
        }
        Ok(())
    }
}

/// Activate the process-loopback client that leaves out `pid`'s tree, initialised to 48 kHz
/// stereo float with an event per buffer.
fn open(pid: u32) -> Result<(IAudioClient, IAudioCaptureClient), String> {
    // Boxed, both: if the activation outlasts our wait below, Windows may still read them, and
    // they are then left alive (a few bytes, once) rather than freed under it
    let params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    });
    // A VT_BLOB over `params`, never cleared: PROPVARIANT's drop (PropVariantClear) would hand
    // `params` to CoTaskMemFree and their box would then free them again, a double free that
    // crashed the app with heap corruption the moment a share started
    let prop = Box::new(std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: &*params as *const AUDIOCLIENT_ACTIVATION_PARAMS as *mut u8,
                    },
                },
            }),
        },
    }));
    let (done_tx, done_rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler =
        Activated(Mutex::new(Some(done_tx))).into();
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&**prop as *const PROPVARIANT),
            &handler,
        )
    }
    .map_err(|e| format!("ActivateAudioInterfaceAsync: {e}"))?;
    if done_rx.recv_timeout(ACTIVATE_WAIT).is_err() {
        std::mem::forget(prop);
        std::mem::forget(params);
        return Err("process loopback activation did not complete".into());
    }
    let mut result = HRESULT(0);
    let mut unknown: Option<IUnknown> = None;
    unsafe { operation.GetActivateResult(&mut result, &mut unknown) }
        .map_err(|e| format!("GetActivateResult: {e}"))?;
    result
        .ok()
        .map_err(|e| format!("process loopback activation: {e}"))?;
    let client: IAudioClient = unknown
        .ok_or("process loopback gave no interface")?
        .cast()
        .map_err(|e| format!("IAudioClient: {e}"))?;

    let format = WAVEFORMATEX {
        wFormatTag: IEEE_FLOAT,
        nChannels: CHANNELS,
        nSamplesPerSec: RATE,
        nAvgBytesPerSec: RATE * u32::from(CHANNELS) * 4,
        nBlockAlign: CHANNELS * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_HNS,
            0,
            &format,
            None,
        )
    }
    .map_err(|e| format!("IAudioClient::Initialize: {e}"))?;
    let capture: IAudioCaptureClient =
        unsafe { client.GetService() }.map_err(|e| format!("IAudioCaptureClient: {e}"))?;
    Ok((client, capture))
}

/// Read every buffer the client signals into the processor until the share ends.
fn run(
    client: &IAudioClient,
    capture: &IAudioCaptureClient,
    processor: &Mutex<AudioProcessor>,
    active: &AtomicBool,
    stop: &AtomicBool,
) -> Result<(), String> {
    let event = unsafe { CreateEventW(None, false, false, None) }
        .map_err(|e| format!("CreateEventW: {e}"))?;
    let result = (|| {
        unsafe { client.SetEventHandle(event) }.map_err(|e| format!("SetEventHandle: {e}"))?;
        unsafe { client.Start() }.map_err(|e| format!("Start: {e}"))?;
        let mut bytes: Vec<u8> = Vec::new();
        while active.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
            // Woken by a buffer or every 20 ms: the tick below keeps the sound's clock
            // through a pause the device sends nothing in (row 5.2)
            if unsafe { WaitForSingleObject(event, TICK_MS) } != WAIT_OBJECT_0 {
                processor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .tick(Instant::now());
                continue;
            }
            loop {
                let next = unsafe { capture.GetNextPacketSize() }
                    .map_err(|e| format!("GetNextPacketSize: {e}"))?;
                if next == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
                    .map_err(|e| format!("GetBuffer: {e}"))?;
                let len = frames as usize * usize::from(CHANNELS) * 4;
                bytes.clear();
                if data.is_null() || flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 {
                    bytes.resize(len, 0);
                } else {
                    bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len) });
                }
                unsafe { capture.ReleaseBuffer(frames) }
                    .map_err(|e| format!("ReleaseBuffer: {e}"))?;
                processor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .process(&bytes);
            }
            processor
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .tick(Instant::now());
        }
        Ok(())
    })();
    let _ = unsafe { CloseHandle(event) };
    result
}
