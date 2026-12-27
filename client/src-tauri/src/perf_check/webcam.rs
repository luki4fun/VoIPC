//! The check's webcam step: the real camera opened as a call opens it, five seconds of its
//! pictures converted and encoded as our camera does, then closed apart; what the camera
//! delivered (size, layout, range, frame rate, gaps) and what each picture cost.

use std::sync::Arc;
use std::time::{Duration, Instant};

use l4f_video::encoder::Encoder;
use voipc_protocol::types::VideoCodec;
use voipc_share::camera;
use voipc_share::camera_send::{CameraConverter, CameraEncoder};

use super::figures::{ms, Figures};
use crate::camera_capture::{self, CameraDevice, PictureSlot, CLOSE_WITHIN};

#[cfg(test)]
mod tests;

/// How long the camera is watched.
const LISTEN: Duration = Duration::from_secs(5);
/// How long one take waits for a picture.
const TAKE: Duration = Duration::from_millis(500);

/// What the camera delivered and what it cost.
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct Webcam {
    /// The device's name, as the camera's picker shows it.
    pub label: String,
    pub width: u32,
    pub height: u32,
    /// The pixel layout it delivered (`Yuyv`, `Nv12`, …).
    pub pixels: String,
    /// Its YUV spans 0-255 rather than 16-235.
    pub full_range: bool,
    pub frames: usize,
    pub fps: f64,
    pub interval_ms: Figures,
    pub longest_gap_ms: f64,
    pub convert_ms: Figures,
    pub encode_ms: Figures,
    /// The camera's encoder did not open or encode: why (the delivery is measured anyway).
    pub encoder_error: Option<String>,
    /// A call started: the step stopped, its device let go at once.
    #[serde(skip)]
    pub call_started: bool,
}

/// Opens `device` (None: the system's choice), watches it for `LISTEN` or until `in_call` says
/// a call started, and closes it on a thread of its own. Err in plain words when it does not
/// open (no camera, refused, no Media Foundation) or a call started.
pub(crate) async fn measure(
    device: Option<String>,
    in_call: impl Fn() -> bool + Send + 'static,
) -> Result<Webcam, String> {
    let slot = PictureSlot::new();
    let capture = camera_capture::open(device.clone(), camera::DEFAULT_TOP, slot.clone()).await?;
    let label = label_of(&camera_capture::known_devices(), device.as_deref());
    let watching = slot.clone();
    let taken =
        tauri::async_runtime::spawn_blocking(move || watch(&watching, LISTEN, &in_call)).await;
    // The device closes apart: a stalled one never holds the check (camera_capture.rs)
    camera_capture::close_apart(capture, CLOSE_WITHIN, |_| {});
    let mut got = taken.map_err(|e| format!("The camera step failed: {e}"))?;
    if got.call_started {
        return Err("A call started, so the camera step stopped.".into());
    }
    if got.frames == 0 {
        return Err("The camera opened but sent no picture in 5 seconds.".into());
    }
    got.label = label;
    Ok(got)
}

/// The label of the camera opened: the one asked for, else the first (the system's choice).
pub(crate) fn label_of(known: &[CameraDevice], device: Option<&str>) -> String {
    let found = match device {
        Some(id) => known.iter().find(|d| d.id == id),
        None => known.first(),
    };
    found.map(|d| d.label.clone()).unwrap_or_default()
}

/// Takes the pictures `slot` gets for `how_long`, each converted and encoded as our camera does,
/// until `in_call` says a call started.
fn watch(slot: &Arc<PictureSlot>, how_long: Duration, in_call: &dyn Fn() -> bool) -> Webcam {
    let until = Instant::now() + how_long;
    let mut out = Webcam::default();
    let mut at: Vec<Instant> = Vec::new();
    let (mut convert, mut encode) = (Vec::new(), Vec::new());
    let mut coder: Option<(Encoder, CameraConverter, (u32, u32))> = None;
    loop {
        let now = Instant::now();
        if now >= until {
            break;
        }
        if in_call() {
            out.call_started = true;
            break;
        }
        let Some(picture) = slot.take(TAKE.min(until - now)) else {
            if !slot.is_open() {
                break;
            }
            continue;
        };
        at.push(picture.at);
        if out.frames == 0 {
            out.width = picture.width;
            out.height = picture.height;
            out.pixels = format!("{:?}", picture.pixels);
            out.full_range = picture.full_range;
        }
        out.frames += 1;
        if out.encoder_error.is_some() {
            continue;
        }
        let src = (picture.width, picture.height);
        let dst = camera::size(src, camera::DEFAULT_TOP);
        let fits = coder.as_ref().is_some_and(|(enc, conv, size)| {
            *size == dst && conv.fits(&picture, dst, enc.pixel_format())
        });
        if !fits {
            let rung = camera::LEVELS[camera::DEFAULT_TOP];
            let opened = <Encoder as CameraEncoder>::open_camera(
                VideoCodec::H264,
                dst.0,
                dst.1,
                rung.kbps,
                rung.fps,
            )
            .and_then(|enc| {
                let conv = CameraConverter::new(
                    picture.pixels,
                    picture.full_range,
                    src,
                    dst,
                    enc.pixel_format(),
                )?;
                Ok((enc, conv, dst))
            });
            match opened {
                Ok(c) => coder = Some(c),
                Err(e) => {
                    out.encoder_error = Some(format!("{e:#}"));
                    continue;
                }
            }
        }
        let Some((enc, conv, _)) = coder.as_mut() else {
            continue;
        };
        let started = Instant::now();
        let yuv = match conv.convert(&picture) {
            Ok(yuv) => yuv,
            Err(e) => {
                out.encoder_error = Some(format!("{e:#}"));
                continue;
            }
        };
        convert.push(ms(started.elapsed()));
        let started = Instant::now();
        if let Err(e) = enc.encode_video_frame(yuv, encode.is_empty()) {
            out.encoder_error = Some(format!("{e:#}"));
            continue;
        }
        encode.push(ms(started.elapsed()));
    }
    let gaps: Vec<f64> = at
        .windows(2)
        .map(|w| ms(w[1].saturating_duration_since(w[0])))
        .collect();
    out.interval_ms = Figures::of(&gaps);
    out.longest_gap_ms = out.interval_ms.max;
    let span = match (at.first(), at.last()) {
        (Some(a), Some(b)) => b.saturating_duration_since(*a).as_secs_f64(),
        _ => 0.0,
    };
    out.fps = if span > 0.0 {
        ((at.len() - 1) as f64 / span * 10.0).round() / 10.0
    } else {
        0.0
    };
    out.convert_ms = Figures::of(&convert);
    out.encode_ms = Figures::of(&encode);
    out
}
