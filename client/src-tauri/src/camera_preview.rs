//! Our own camera's preview in the app (1.17): the device's picture at the size its quality
//! goes out at, as a JPEG for our own main window (our tile, the camera test), at
//! most every [`PREVIEW_INTERVAL`], and none while the page draws it nowhere (`set_own_picture_shown`).
//! A picture it cannot make is said once, not every tick. The browser shows its stream instead.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use tracing::warn;
use voipc_share::camera;
use voipc_share::camera_send::{CameraConverter, CameraFrame, CameraPixels};
use voipc_share::codec::{Picture, Pixel};

/// Our preview at most this often: a check of the picture, every frame a JPEG over IPC.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(66);

/// What a picture is converted to before it is a JPEG: what this host's converter makes and
/// [`compress`] takes.
#[cfg(not(target_os = "android"))]
const FORMAT: Pixel = Pixel::RGB24;
#[cfg(target_os = "android")]
const FORMAT: Pixel = Pixel::YUVJ420P;

/// Whether the page draws our own picture somewhere, as it last said: our tile or the camera's
/// settings on screen. True until it says, so a page that never does still gets its picture. One
/// for the app, as its main window is: the call's camera and the camera test both ask it.
static SHOWN: AtomicBool = AtomicBool::new(true);

/// The page draws our own picture somewhere, or nowhere: then no picture is made for it.
#[tauri::command]
pub fn set_own_picture_shown(on: bool) {
    SHOWN.store(on, Ordering::Relaxed);
}

/// Our own preview: the picture at the size its quality goes out at, as a JPEG, at most every
/// [`PREVIEW_INTERVAL`].
pub(crate) struct OwnPreview {
    /// The quality its device was opened at (`voipc_share::camera::top`).
    top: usize,
    converter: Option<CameraConverter>,
    jpeg: Option<turbojpeg::Compressor>,
    at: Option<Instant>,
    /// The picture no converter could be built for: not tried again until the picture changes.
    unconvertible: Option<Shape>,
    /// A picture failed to convert or compress, said once.
    warned: bool,
}

/// What a converter is built for: the device's layout, range and size, and the size out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
    pixels: CameraPixels,
    full_range: bool,
    from: (u32, u32),
    to: (u32, u32),
}

impl OwnPreview {
    pub(crate) fn new(top: usize) -> Self {
        OwnPreview {
            top,
            converter: None,
            jpeg: None,
            at: None,
            unconvertible: None,
            warned: false,
        }
    }

    pub(crate) fn show(&mut self, frame: &CameraFrame) -> Option<String> {
        self.show_if(SHOWN.load(Ordering::Relaxed), frame)
    }

    fn show_if(&mut self, shown: bool, frame: &CameraFrame) -> Option<String> {
        if !shown {
            return None;
        }
        if self.at.is_some_and(|t| t.elapsed() < PREVIEW_INTERVAL) {
            return None;
        }
        self.at = Some(Instant::now());
        let size = camera::size((frame.width, frame.height), self.top);
        if !self
            .converter
            .as_ref()
            .is_some_and(|c| c.fits(frame, size, FORMAT))
        {
            let shape = Shape {
                pixels: frame.pixels,
                full_range: frame.full_range,
                from: (frame.width, frame.height),
                to: size,
            };
            if self.unconvertible == Some(shape) {
                return None;
            }
            self.converter = match CameraConverter::new(
                shape.pixels,
                shape.full_range,
                shape.from,
                shape.to,
                FORMAT,
            ) {
                Ok(c) => Some(c),
                Err(e) => {
                    warn!(?shape, "camera preview converter: {e}");
                    self.unconvertible = Some(shape);
                    return None;
                }
            };
        }
        let picture = match self.converter.as_mut()?.convert(frame) {
            Ok(picture) => picture,
            Err(e) => {
                warn_once(
                    &mut self.warned,
                    format_args!("camera preview: a picture did not convert: {e}"),
                );
                return None;
            }
        };
        if self.jpeg.is_none() {
            let mut c = turbojpeg::Compressor::new()
                .map_err(|e| {
                    warn_once(
                        &mut self.warned,
                        format_args!("camera preview: no JPEG: {e}"),
                    )
                })
                .ok()?;
            let _ = c.set_quality(80);
            self.jpeg = Some(c);
        }
        let data = match compress(self.jpeg.as_mut()?, picture) {
            Ok(data) => data,
            Err(e) => {
                warn_once(
                    &mut self.warned,
                    format_args!("camera preview: a JPEG failed: {e}"),
                );
                return None;
            }
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
        Some(format!("data:image/jpeg;base64,{b64}"))
    }
}

#[cfg(not(target_os = "android"))]
fn compress(jpeg: &mut turbojpeg::Compressor, rgb: &Picture) -> turbojpeg::Result<Vec<u8>> {
    jpeg.compress_to_vec(turbojpeg::Image {
        pixels: rgb.data(0),
        width: rgb.width() as usize,
        pitch: rgb.stride(0),
        height: rgb.height() as usize,
        format: turbojpeg::PixelFormat::RGB,
    })
}

#[cfg(target_os = "android")]
fn compress(jpeg: &mut turbojpeg::Compressor, yuv: &Picture) -> turbojpeg::Result<Vec<u8>> {
    jpeg.compress_yuv_to_vec(turbojpeg::YuvImage {
        pixels: yuv.data(),
        width: yuv.width() as usize,
        align: 1,
        height: yuv.height() as usize,
        subsamp: turbojpeg::Subsamp::Sub2x2,
    })
}

/// Says `what` unless `warned` says it was said.
fn warn_once(warned: &mut bool, what: std::fmt::Arguments) {
    if !std::mem::replace(warned, true) {
        warn!("{what} (said once)");
    }
}

#[cfg(test)]
mod tests;
