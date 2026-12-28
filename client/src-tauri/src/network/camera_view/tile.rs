//! One camera we watch: its fragments into whole frames in frame id order (its own assembler and
//! frame budget, `voipc_share::viewer`; none its view showed before it was made, its
//! `TileFloor`), handed to what makes its pictures, with what the tile tells the relay of it
//! (keyframe asks, its loss window). Its pictures are made by a decoder
//! thread of its own (`tile/jpeg.rs`), or, for a codec the WebView decodes (`view_queue.rs`
//! `host_decodes`), by the WebView from a stream of the tile's own, which marks the frames it
//! need not draw while a watched share is drawn behind (`share_first.rs`). The browser's `Tile`
//! in `web/backend/camera-view.ts`.

mod jpeg;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::warn;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::VideoCodec;
use voipc_protocol::video::{AssembledFrame, VideoPacket};
use voipc_share::camera::TileFloor;
use voipc_share::viewer::{Assembly, FrameBudget};

use super::{share_first, timing};
use crate::network::ControlTx;
use crate::view_queue::{self, CameraFeed, Pushed};

/// A tile asks for its camera's keyframe at most this often (the relay spaces them too):
/// `KEYFRAME_REQUEST_INTERVAL_MS` on the page.
pub(super) const KEYFRAME_REASK: Duration = Duration::from_secs(1);
/// Each tile's loss window, reported to its sender through the relay as counts
/// (`LOSS_REPORT_INTERVAL_MS` on the page).
pub(super) const LOSS_WINDOW: Duration = Duration::from_secs(2);
/// Whole frames waiting for the tile's decoder: past it a frame is lost like on the wire, and a
/// keyframe asked for. A camera sends 30 a second at most; a decoder this far behind is behind.
const DECODE_QUEUE: usize = 8;

/// Where a tile's pictures go: the person, and the picture as a `data:` URL.
pub(crate) type PictureOut = Arc<dyn Fn(u32, String) + Send + Sync>;

/// What a tile's decoder thread and its receiving side both see, and the stats read.
#[derive(Default)]
pub(super) struct Counts {
    pub(super) received: AtomicU32,
    pub(super) dropped: AtomicU32,
    /// Pictures handed to the page.
    pub(super) drawn: AtomicU32,
    pub(super) bytes: AtomicU64,
    /// `(width << 16) | height` of the last picture.
    pub(super) resolution: AtomicU32,
    /// The decoder's chain is broken: nothing is shown until a keyframe mends it.
    pub(super) waiting: AtomicBool,
    /// No decoder opens for this camera's codec here, or its picture is `too_large`.
    pub(super) failed: AtomicBool,
    /// Its picture is larger than a camera's may be (`camera::VIEW_PIXELS_MAX`).
    pub(super) too_large: AtomicBool,
    /// The tile closed: its decoder thread hands the page nothing more.
    closed: Mutex<bool>,
}

impl Counts {
    /// Runs `show` (a picture to the page) unless the tile closed, under the lock its close
    /// takes: once [`Counts::close`] returned, no picture of this tile reaches the page, where
    /// a late one would land on whoever has that tile next (another server's person with the
    /// same id after a voice handover, EB E5). Whether it ran.
    pub(super) fn show(&self, show: impl FnOnce()) -> bool {
        let closed = self.closed.lock().unwrap_or_else(PoisonError::into_inner);
        if *closed {
            return false;
        }
        show();
        true
    }

    /// Its picture is past what a camera may send: nothing more of it is decoded, and the view
    /// says so and drops the tile.
    fn is_too_large(&self) {
        self.too_large.store(true, Ordering::Relaxed);
        self.failed.store(true, Ordering::Relaxed);
    }

    /// Whether the tile closed: what still waits for its decoder is for nobody.
    fn is_closed(&self) -> bool {
        *self.closed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tile closed (its drop).
    fn close(&self) {
        *self.closed.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }
}

/// One whole frame for the decoder thread.
struct Whole {
    data: Vec<u8>,
    key: bool,
    /// Frames went missing just before it: the chain is broken unless it is a keyframe.
    gap: bool,
}

/// What makes the tile's pictures.
enum Out {
    /// Its decoder thread (`tile/jpeg.rs`).
    Native(SyncSender<Whole>),
    /// The WebView, which pulls the tile's frames (`view_queue.rs`).
    WebView(CameraFeed),
}

pub(super) struct Tile {
    pub(super) user: u32,
    pub(super) codec: VideoCodec,
    assembly: Assembly,
    budget: FrameBudget,
    out: Out,
    /// Where the decoder thread's pictures go, kept for a WebView that hands the tile back.
    picture: PictureOut,
    pub(super) counts: Arc<Counts>,
    /// What its view showed of this camera before the tile was made: frames at or below it
    /// are a replay (`camera_view.rs` drops them before they reach the tile).
    pub(super) floor: TileFloor,
    /// A frame went missing since the last one handed on.
    gap: bool,
    window_started: Instant,
    window_dropped: u32,
    window_received: u32,
    last_key_ask: Option<Instant>,
    opened: Instant,
    /// Frames handed to the WebView, which a watched share drawn behind thins (`share_first.rs`).
    handed: u32,
}

impl Tile {
    /// A tile for `user`'s camera in `codec`, past `floor` (what its view showed already): to
    /// the WebView when it decodes `codec`, else to a decoder thread of its own, started here.
    pub(super) fn open(
        user: u32,
        codec: VideoCodec,
        picture: PictureOut,
        now: Instant,
        floor: TileFloor,
    ) -> Self {
        let counts = Arc::new(Counts {
            waiting: AtomicBool::new(true),
            ..Counts::default()
        });
        let out = match view_queue::camera(codec) {
            Some(feed) => Out::WebView(feed),
            None => Out::Native(native(user, codec, &counts, &picture)),
        };
        Tile {
            user,
            codec,
            assembly: Assembly::default(),
            budget: FrameBudget::camera(now),
            out,
            picture,
            counts,
            floor,
            gap: false,
            window_started: now,
            window_dropped: 0,
            window_received: 0,
            last_key_ask: None,
            opened: now,
            handed: 0,
        }
    }

    /// The generation the WebView's pulls of this tile name, while the WebView makes its pictures.
    pub(super) fn webview(&self) -> Option<u64> {
        match &self.out {
            Out::WebView(feed) => Some(feed.gen()),
            Out::Native(_) => None,
        }
    }

    /// The WebView cannot show this camera after all: the tile's own decoder takes it from its
    /// next keyframe, and the WebView's pull of it is over.
    pub(super) fn back_to_native(&mut self) {
        if matches!(self.out, Out::Native(_)) {
            return;
        }
        self.counts.waiting.store(true, Ordering::Relaxed);
        self.gap = true;
        self.out = Out::Native(native(self.user, self.codec, &self.counts, &self.picture));
    }

    /// One fragment of this camera, already opened, at `now_ms` on the receiver's clock. A tile
    /// with nothing clean to show asks for a keyframe on a delta (as the page's `push`).
    pub(super) fn add(&mut self, packet: &VideoPacket, now_ms: u64, tcp: &ControlTx) {
        let now = Instant::now();
        for frame in self.assembly.add(packet, now_ms) {
            self.frame(frame, now, tcp);
        }
        if self.waiting() && !packet.packet_type.is_keyframe() {
            self.request_keyframe(now, tcp);
        }
    }

    /// The frames that waited past the reorder wait by `now_ms`.
    pub(super) fn poll(&mut self, now_ms: u64, tcp: &ControlTx) {
        let now = Instant::now();
        for frame in self.assembly.poll(now_ms) {
            self.frame(frame, now, tcp);
        }
    }

    /// When `poll` has frames to give up waiting for.
    pub(super) fn deadline(&self) -> Option<u64> {
        self.assembly.deadline()
    }

    /// Nothing clean to show: no keyframe came yet, or the decoder's chain broke.
    pub(super) fn waiting(&self) -> bool {
        let broken = match &self.out {
            Out::Native(_) => self.counts.waiting.load(Ordering::Relaxed),
            // Its sink says so in its pulls
            Out::WebView(feed) => feed.wants_key(),
        };
        broken || !self.assembly.has_keyframe()
    }

    /// Once in a while: ask again while waiting for a keyframe, and the loss window. Not in the
    /// tile's first second: a first viewer's camera starts on a key, and one already running
    /// sends deltas, the first of which asks (`add`); asked at once too, a first viewer cost its
    /// camera a second key (cam-a review F8). `asks`: its frames open here; while they do
    /// not, no keyframe is asked, since that one would not open either.
    pub(super) fn tick(&mut self, now: Instant, tcp: &ControlTx, asks: bool) {
        if asks && self.waiting() && now.saturating_duration_since(self.opened) >= KEYFRAME_REASK {
            self.request_keyframe(now, tcp);
        }
        if now.saturating_duration_since(self.window_started) >= LOSS_WINDOW {
            if self.window_dropped > 0 {
                let _ = tcp.send(&ClientMessage::CameraLossReport {
                    user_id: self.user,
                    frames_dropped: self.window_dropped,
                    frames_received: self.window_received,
                });
            }
            self.window_started = now;
            self.window_dropped = 0;
            self.window_received = 0;
        }
    }

    fn request_keyframe(&mut self, now: Instant, tcp: &ControlTx) {
        if self
            .last_key_ask
            .is_some_and(|at| now.saturating_duration_since(at) < KEYFRAME_REASK)
        {
            return;
        }
        self.last_key_ask = Some(now);
        let _ = tcp.send(&ClientMessage::RequestCameraKeyframe { user_id: self.user });
    }

    fn lost(&mut self) {
        self.gap = true;
        self.counts.dropped.fetch_add(1, Ordering::Relaxed);
        self.window_dropped += 1;
    }

    /// One whole frame, in frame id order, to the decoder thread.
    fn frame(&mut self, frame: AssembledFrame, now: Instant, tcp: &ControlTx) {
        // Every frame, not only one marked a keyframe: the mark is its sender's word
        if voipc_share::camera::frame_too_large(self.codec, &frame.data) {
            self.counts.is_too_large();
        }
        if self.counts.failed.load(Ordering::Relaxed) {
            return;
        }
        if frame.gap_before {
            self.lost();
            // A keyframe needs nothing before it (share-rules.ts gapHoldsForKey)
            if !frame.is_keyframe {
                self.counts.waiting.store(true, Ordering::Relaxed);
                self.request_keyframe(now, tcp);
            }
        }
        self.counts.received.fetch_add(1, Ordering::Relaxed);
        self.window_received += 1;
        timing::came();
        // Past what any camera sends: lost like on the wire (S-045)
        if !self.budget.take(now) {
            self.lost();
            self.request_keyframe(now, tcp);
            return;
        }
        let (key, gap) = (frame.is_keyframe, self.gap);
        // A watched share drawn behind gets the page's time first (rule 6): the WebView decodes
        // every frame and draws every n-th, as the decoder thread makes a JPEG of every n-th
        let hide = matches!(self.out, Out::WebView(_)) && {
            self.handed = self.handed.wrapping_add(1);
            !share_first::shows(self.handed, share_first::picture_every())
        };
        match &self.out {
            Out::Native(to_decoder) => match to_decoder.try_send(Whole {
                data: frame.data,
                key,
                gap,
            }) {
                Ok(()) => self.gap = false,
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                    self.lost();
                    self.request_keyframe(now, tcp);
                }
            },
            Out::WebView(feed) => {
                let len = frame.data.len();
                match feed.push(view_queue::Whole {
                    data: frame.data,
                    key,
                    gap,
                    captured_ms: frame.timestamp,
                    hide,
                }) {
                    Pushed::Queued => {
                        self.gap = false;
                        timing::to_webview(len);
                        if hide {
                            timing::gave_way();
                        }
                    }
                    // A keyframe past the caps (the queue keeps the gap), or a feed already over
                    Pushed::TooLarge | Pushed::Native(_) => self.lost(),
                }
            }
        }
    }
}

impl Drop for Tile {
    /// A tile goes (off screen, the camera off, a move, the call or the connection gone): its
    /// decoder thread ends as its queue closes, and shows nothing more meanwhile.
    fn drop(&mut self) {
        self.counts.close();
    }
}

/// A decoder thread for `user`'s camera in `codec` (`tile/jpeg.rs`): the sender its frames go
/// to. A thread that cannot start marks the tile failed (the view says so and drops it).
fn native(
    user: u32,
    codec: VideoCodec,
    counts: &Arc<Counts>,
    picture: &PictureOut,
) -> SyncSender<Whole> {
    let (to_decoder, from_tile) = sync_channel(DECODE_QUEUE);
    let (thread_counts, out) = (counts.clone(), picture.clone());
    let spawned = std::thread::Builder::new()
        .name(format!("camera-view-{user}"))
        .spawn(move || jpeg::decode_loop(from_tile, user, codec, thread_counts, out));
    if let Err(e) = spawned {
        warn!("camera {user}: no decoder thread: {e}");
        counts.failed.store(true, Ordering::Relaxed);
    }
    to_decoder
}
