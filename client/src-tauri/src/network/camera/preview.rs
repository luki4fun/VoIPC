//! Our own camera's preview on the desktop app (1.17): the device's picture at the size it goes
//! out at the top rung, as a JPEG for our own main window (the preview dialog and our tile), at
//! most every [`PREVIEW_INTERVAL`]. The browser shows its stream instead.

use std::time::{Duration, Instant};

use base64::Engine;
use l4f_video::convert::Pixel;
use tracing::warn;
use voipc_share::camera;
use voipc_share::camera_send::{CameraConverter, CameraFrame};

/// Our preview at most this often: a check of the picture, every frame a JPEG over IPC.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(66);

/// Our own preview: the picture at the size it goes out at the top rung, as a JPEG, at most
/// every [`PREVIEW_INTERVAL`].
#[derive(Default)]
pub(super) struct OwnPreview {
    converter: Option<CameraConverter>,
    jpeg: Option<turbojpeg::Compressor>,
    at: Option<Instant>,
}

impl OwnPreview {
    pub(super) fn show(&mut self, frame: &CameraFrame) -> Option<String> {
        if self.at.is_some_and(|t| t.elapsed() < PREVIEW_INTERVAL) {
            return None;
        }
        self.at = Some(Instant::now());
        let size = camera::size((frame.width, frame.height), 0);
        if !self
            .converter
            .as_ref()
            .is_some_and(|c| c.fits(frame, size, Pixel::RGB24))
        {
            self.converter = CameraConverter::new(
                frame.pixels,
                frame.full_range,
                (frame.width, frame.height),
                size,
                Pixel::RGB24,
            )
            .map_err(|e| warn!("camera preview converter: {e}"))
            .ok();
        }
        let rgb = self.converter.as_mut()?.convert(frame).ok()?;
        if self.jpeg.is_none() {
            let mut c = turbojpeg::Compressor::new().ok()?;
            let _ = c.set_quality(80);
            self.jpeg = Some(c);
        }
        let image = turbojpeg::Image {
            pixels: rgb.data(0),
            width: size.0 as usize,
            pitch: rgb.stride(0),
            height: size.1 as usize,
            format: turbojpeg::PixelFormat::RGB,
        };
        let data = self.jpeg.as_mut()?.compress_to_vec(image).ok()?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
        Some(format!("data:image/jpeg;base64,{b64}"))
    }
}
