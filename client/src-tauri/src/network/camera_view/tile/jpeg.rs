//! A camera tile's native decoder (1.17): a thread of its own that decodes every whole frame the
//! tile hands it, in order, and gives the page the latest intact picture as a JPEG
//! (`camera-picture`). The app's way to show a camera where its WebView does not decode
//! (`view_queue.rs` `host_decodes`: Linux by default) and, where it does, for a codec the WebView
//! does not decode (`view_queue.rs` takes the others).

use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Instant;

use base64::Engine;
use tracing::{info, warn};
use voipc_protocol::types::VideoCodec;
use voipc_share::viewer::{Decode, MAX_DECODE_BATCH};

use super::{Counts, PictureOut, Whole};
use crate::network::camera_view::{share_first, timing};

/// A camera's picture is a face, not text: the share's q90 (H3-04) costs IPC for nothing here.
const JPEG_QUALITY: i32 = 80;

/// The tile's decoder thread: every frame decoded in order so the decoder keeps its reference
/// state, the chain judged (`Decode::judge`), and only the latest intact picture of a batch made a
/// JPEG for the page, fewer while a watched share is drawn behind (`share_first.rs`). Ends when
/// its tile goes (at the next frame waiting, or as the channel closes), and shows nothing after.
pub(super) fn decode_loop(
    from_tile: Receiver<Whole>,
    user: u32,
    codec: VideoCodec,
    counts: Arc<Counts>,
    out: PictureOut,
) {
    let mut view = Decode::default();
    if let Err(e) = view.open(user, codec) {
        warn!("camera {user}: no {codec:?} decoder here: {e}");
        counts.failed.store(true, Ordering::Relaxed);
        return;
    }
    let mut jpeg = match turbojpeg::Compressor::new().and_then(|mut c| {
        c.set_quality(JPEG_QUALITY)?;
        Ok(c)
    }) {
        Ok(c) => c,
        Err(e) => {
            warn!("camera {user}: no JPEG compressor: {e}");
            counts.failed.store(true, Ordering::Relaxed);
            return;
        }
    };
    // Intact pictures decoded, the share's way given by them
    let mut pictures: u32 = 0;
    while let Ok(first) = from_tile.recv() {
        let mut latest = Vec::new();
        let mut next = Some(first);
        let mut batch = 0;
        while let Some(whole) = next {
            if counts.is_closed() {
                info!("camera {user}: decoder thread ended with its tile");
                return;
            }
            batch += 1;
            let started = Instant::now();
            let decoded = view.decode(&whole.data);
            timing::decoded(started.elapsed());
            if let Err(e) = &decoded {
                warn!("camera {user}: {codec:?} decode error: {e}");
            }
            view.judge(whole.gap, whole.key, decoded.is_ok());
            if let Ok(d) = decoded {
                latest = d;
            }
            // Its frame did not say so (`Tile::frame`)
            let large = |p: &l4f_video::decoder::DecodedFrame| {
                voipc_share::camera::picture_too_large(p.width, p.height)
            };
            if latest.iter().any(large) {
                counts.is_too_large();
                return;
            }
            next = if batch < MAX_DECODE_BATCH {
                from_tile.try_recv().ok()
            } else {
                None
            };
        }
        counts.waiting.store(view.suppressed(), Ordering::Relaxed);
        if view.suppressed() {
            continue;
        }
        if let Some(picture) = latest.last_mut() {
            pictures = pictures.wrapping_add(1);
            // A watched share drawn behind gets the page's time first (rule 6)
            if !share_first::shows(pictures, share_first::picture_every()) {
                timing::gave_way();
                continue;
            }
            let started = Instant::now();
            if let Some(url) = to_jpeg(picture, &mut jpeg) {
                timing::emitted(started.elapsed(), url.len());
                counts.resolution.store(
                    (picture.width << 16) | (picture.height & 0xffff),
                    Ordering::Relaxed,
                );
                // Never once its tile closed: only frames still queued are left to it
                if !counts.show(|| out(user, url)) {
                    break;
                }
                counts.drawn.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    info!("camera {user}: decoder thread ended");
}

/// A decoded picture as a `data:` JPEG, in JPEG's own YCbCr (as the share's `render_frame`).
fn to_jpeg(
    picture: &mut l4f_video::decoder::DecodedFrame,
    jpeg: &mut turbojpeg::Compressor,
) -> Option<String> {
    let (width, height) = (picture.width as usize, picture.height as usize);
    l4f_video::to_jpeg_ycbcr(
        &mut picture.i420_data,
        width,
        height,
        picture.full_range,
        picture.bt709,
    );
    let yuv = turbojpeg::YuvImage {
        pixels: picture.i420_data.as_slice(),
        width,
        height,
        align: 1,
        subsamp: turbojpeg::Subsamp::Sub2x2,
    };
    match jpeg.compress_yuv_to_vec(yuv) {
        Ok(data) => Some(format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&data)
        )),
        Err(e) => {
            warn!("camera JPEG encode error: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_tiles_decoder_ends_with_frames_still_waiting() {
        let (tile, from_tile) = std::sync::mpsc::sync_channel(8);
        let counts = Arc::new(Counts::default());
        for _ in 0..8 {
            let (data, key, gap) = (vec![0; 64], true, false);
            tile.send(Whole { data, key, gap }).unwrap();
        }
        counts.close();
        let (done, ended) = std::sync::mpsc::channel();
        let seen = counts.clone();
        std::thread::spawn(move || {
            decode_loop(from_tile, 7, VideoCodec::Vp8, seen, Arc::new(|_, _| {}));
            done.send(()).unwrap();
        });
        // Its sending side is still there, so only the close ends it
        let ended = ended.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(ended, Ok(()));
        assert!(!counts.failed.load(Ordering::Relaxed), "a decoder opened");
        drop(tile);
    }
}
