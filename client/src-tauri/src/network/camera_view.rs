//! The cameras we watch on one connection (1.17): whose camera is on in our room, which of them
//! we ask the relay for (`WatchCameras`: the tiles on screen, at most nine) and the tile each one
//! gets (`tile.rs`; a tile the WebView decodes is announced to the page, `camera-pull`). The
//! browser's `web/backend/camera-view.ts`; our own camera is `camera.rs`, what watching costs
//! `camera_view/timing.rs`, how far the tiles give way to a watched share that falls behind
//! `camera_view/share_first.rs`.

pub(crate) mod share_first;
mod tile;
pub(crate) mod timing;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tauri::{Emitter, State};
use tokio::sync::Notify;
use voipc_protocol::messages::ClientMessage;
use voipc_protocol::types::{UserId, VideoCodec};
use voipc_protocol::video::VideoPacket;
use voipc_share::camera::{cameras_to_watch, ShownFloors};

pub(crate) use self::tile::PictureOut;
use self::tile::Tile;
use super::{emit_server, ConnCtx, ControlTx};
use crate::app_state::{voice, AppState};

/// A new set of tiles waits this long for the next before it is told: at most four a second,
/// the relay's `WatchCameras` budget (`camera_watch_rate`), past which it drops one without a
/// word (`WATCH_SETTLE_MS` on the page, cam-a review F6).
pub(crate) const WATCH_SETTLE: Duration = Duration::from_millis(250);
/// How often the tiles look at their key asks and loss windows while any is open.
const TICK: Duration = Duration::from_millis(250);

/// Where this connection's camera news goes: an event's name and what it carries.
pub(crate) type Emit = Arc<dyn Fn(&'static str, serde_json::Value) + Send + Sync>;

/// The cameras of one connection: the one owner of what is watched (CLAUDE.md rule 6). The
/// control reader tells it who turned a camera on or off, the page which tiles are on screen,
/// the video receiver hands it each camera fragment, and its tick task tells the relay.
pub(crate) struct CameraView {
    own_user_id: u32,
    tcp_tx: ControlTx,
    /// Only the connection that carries the call watches cameras.
    is_voice: Arc<AtomicBool>,
    emit: Emit,
    picture: PictureOut,
    inner: Mutex<Inner>,
    /// Wakes the tick task: something waits to be told, or a tile opened.
    wake: Notify,
}

#[derive(Default)]
struct Inner {
    /// The cameras on in our room, ours included, by user: their codec.
    on: HashMap<UserId, VideoCodec>,
    /// The tiles the page shows, in its order.
    on_screen: Vec<UserId>,
    /// The set last told to the relay.
    told: Vec<UserId>,
    tiles: HashMap<UserId, Tile>,
    /// Cameras no decoder here opens for: not asked for again in this room.
    undecodable: HashSet<UserId>,
    /// Cameras whose frames do not open here (`key_health.rs`): their sender is asked nothing
    /// meanwhile, since no keyframe of theirs would open either.
    sealed: HashSet<UserId>,
    /// A change waits to be told until then.
    settle_at: Option<Instant>,
    /// The highest frame id handed to a tile, per sender and stream, until the room is left: a
    /// tile made later drops what this view already showed (cam-e2e-review E2, `ShownFloors`).
    shown: ShownFloors,
}

/// What the page drew of one tile its WebView decodes, since its last report (`report_camera_view`).
#[derive(Debug, serde::Deserialize)]
pub(crate) struct PageTile {
    pub user_id: UserId,
    /// The generation it pulls the tile under (`camera-pull`).
    pub gen: u64,
    pub drew: u32,
    /// `(width << 16) | height` of the last picture it drew.
    pub resolution: u32,
}

/// What a tile got and drew (`get_camera_stats`, the page's `CameraView.getStats`).
#[derive(Debug, serde::Serialize, PartialEq)]
pub(crate) struct TileStats {
    pub user_id: UserId,
    pub frames_recv: u32,
    pub frames_dropped: u32,
    pub frames_drawn: u32,
    pub bytes_recv: u64,
    pub width: u32,
    pub height: u32,
}

impl CameraView {
    pub(crate) fn new(
        own_user_id: u32,
        tcp_tx: ControlTx,
        is_voice: Arc<AtomicBool>,
        emit: Emit,
        picture: PictureOut,
    ) -> Arc<Self> {
        Arc::new(CameraView {
            own_user_id,
            tcp_tx,
            is_voice,
            emit,
            picture,
            inner: Mutex::new(Inner::default()),
            wake: Notify::new(),
        })
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whose frames do not open here now (`KeyHealth`'s whole list): a tile of theirs asks its
    /// sender for no keyframe meanwhile. One viewer without the room's keys cost a camera a
    /// keyframe a second, for everyone who watched it (ivy, 2026-12-22).
    pub(crate) fn sealed(&self, users: &[UserId]) {
        self.inner().sealed = users.iter().copied().collect();
    }

    /// The cameras on in our room, others' and ours.
    pub(crate) fn cameras_on(&self) -> Vec<UserId> {
        let mut on: Vec<UserId> = self.inner().on.keys().copied().collect();
        on.sort_unstable();
        on
    }

    /// The tiles the page shows now, in its order: the cameras among them are watched.
    pub(crate) fn watch(&self, user_ids: Vec<UserId>) {
        self.inner().on_screen = user_ids;
        self.rewatch();
    }

    /// `ServerMessage::CameraStarted`: `user`'s camera came on (or is on as we join), in `codec`.
    pub(crate) fn started(&self, user: UserId, codec: VideoCodec, width: u16, height: u16) {
        let was = self.inner().on.insert(user, codec);
        (self.emit)(
            "camera-started",
            serde_json::json!({"user_id": user, "width": width, "height": height}),
        );
        // Ours: the room was told (camera.rs)
        if user == self.own_user_id {
            return;
        }
        // Started again in another codec: its tile's decoder is the old one's (cam-a review F9)
        if was.is_some_and(|c| c != codec) {
            let mut inner = self.inner();
            inner.tiles.remove(&user);
            inner.undecodable.remove(&user);
        }
        self.rewatch();
    }

    /// `ServerMessage::CameraStopped`: `user`'s camera went off, or they left.
    pub(crate) fn stopped(&self, user: UserId) {
        {
            let mut inner = self.inner();
            inner.on.remove(&user);
            inner.undecodable.remove(&user);
            // The relay dropped it from our watched set: told again if it comes back (F6)
            inner.told.retain(|&id| id != user);
        }
        (self.emit)("camera-stopped", serde_json::json!({"user_id": user}));
        if user != self.own_user_id {
            self.rewatch();
        }
    }

    /// A move to another room, or the call gone from this connection: every camera we knew
    /// belonged to the old one (the relay tells the new room's again), and every tile closes.
    pub(crate) fn forget(&self) {
        let tiles = {
            let mut inner = self.inner();
            inner.on.clear();
            inner.undecodable.clear();
            inner.told.clear();
            inner.settle_at = None;
            inner.shown.forget();
            std::mem::take(&mut inner.tiles)
        };
        // Outside the lock: each tile's decoder thread ends as its queue closes
        drop(tiles);
    }

    /// Whether a fragment from `sender` has a tile to go to: none watched is dropped unopened.
    pub(crate) fn watches(&self, sender: UserId) -> bool {
        self.inner().tiles.contains_key(&sender)
    }

    /// One camera fragment, opened, `wire_len` bytes on the wire, at `now_ms` on the video
    /// receiver's clock: to its sender's tile, unless that tile was made after this view showed
    /// it (a replay, `TileFloor`). Its ids are the sealed ones: the frame id and the stream id
    /// make the nonce, so a fragment that opened carries the sender's own.
    pub(crate) fn packet(&self, packet: &VideoPacket, wire_len: usize, now_ms: u64) {
        let mut inner = self.inner();
        let Inner { tiles, shown, .. } = &mut *inner;
        if let Some(tile) = tiles.get_mut(&packet.session_id) {
            tile.counts
                .bytes
                .fetch_add(wire_len as u64, Ordering::Relaxed);
            if tile.floor.replayed(packet.stream_id, packet.frame_id) {
                return;
            }
            tile.add(packet, now_ms, &self.tcp_tx);
            shown.handed(packet.session_id, packet.stream_id, packet.frame_id);
        }
    }

    /// When a tile has frames to give up waiting for (the earliest).
    pub(crate) fn deadline(&self) -> Option<u64> {
        self.inner().tiles.values().filter_map(Tile::deadline).min()
    }

    /// The frames every tile waited for past the reorder wait by `now_ms`.
    pub(crate) fn poll(&self, now_ms: u64) {
        let mut inner = self.inner();
        for tile in inner.tiles.values_mut() {
            tile.poll(now_ms, &self.tcp_tx);
        }
    }

    /// What each tile got and drew.
    pub(crate) fn stats(&self) -> Vec<TileStats> {
        let inner = self.inner();
        let mut out: Vec<TileStats> = inner
            .tiles
            .values()
            .map(|t| {
                let c = &t.counts;
                let res = c.resolution.load(Ordering::Relaxed);
                TileStats {
                    user_id: t.user,
                    frames_recv: c.received.load(Ordering::Relaxed),
                    frames_dropped: c.dropped.load(Ordering::Relaxed),
                    frames_drawn: c.drawn.load(Ordering::Relaxed),
                    bytes_recv: c.bytes.load(Ordering::Relaxed),
                    width: res >> 16,
                    height: res & 0xffff,
                }
            })
            .collect();
        out.sort_by_key(|s| s.user_id);
        out
    }

    /// The page drew `drew` pictures of each WebView tile it reports since its last report: such a
    /// tile's stats are what the page drew (`frames_drawn`, its size). A report of a tile made
    /// since (another generation) is not this tile's; a native tile counts its own.
    pub(crate) fn page_drew(&self, tiles: &[PageTile]) {
        let inner = self.inner();
        for t in tiles {
            let Some(tile) = inner.tiles.get(&t.user_id) else {
                continue;
            };
            if tile.webview() != Some(t.gen) {
                continue;
            }
            tile.counts.drawn.fetch_add(t.drew, Ordering::Relaxed);
            if t.resolution != 0 {
                tile.counts
                    .resolution
                    .store(t.resolution, Ordering::Relaxed);
            }
        }
    }

    /// Something changed what we watch: told once it settles (`tick`).
    fn rewatch(&self) {
        let mut inner = self.inner();
        if inner.settle_at.is_none() {
            inner.settle_at = Some(Instant::now() + WATCH_SETTLE);
        }
        drop(inner);
        self.wake.notify_one();
    }

    /// The set settled by `now` is told and the tiles made to match; each tile asks for its
    /// keyframe while it waits and reports its loss window; a tile no decoder opens for goes.
    /// When the next tick is due, or None while nothing is open or waiting.
    pub(crate) fn tick(&self, now: Instant) -> Option<Instant> {
        let mut failed = Vec::new(); // who, and whether for its size
        let mut pulls = Vec::new();
        let mut inner = self.inner();
        if inner.settle_at.is_some_and(|at| at <= now) {
            inner.settle_at = None;
            pulls = self.apply(&mut inner, now);
        }
        let Inner { tiles, sealed, .. } = &mut *inner;
        for tile in tiles.values_mut() {
            if tile.counts.failed.load(Ordering::Relaxed) {
                failed.push((tile.user, tile.counts.too_large.load(Ordering::Relaxed)));
            } else {
                tile.tick(now, &self.tcp_tx, !sealed.contains(&tile.user));
            }
        }
        timing::tiles(inner.tiles.len());
        drop(inner);
        // The WebView pulls each new tile it decodes by its generation (native-camera-view.ts)
        for (user, gen, codec) in pulls {
            (self.emit)(
                "camera-pull",
                serde_json::json!({"user_id": user, "gen": gen, "codec": format!("{codec:?}")}),
            );
        }
        for (user, too_large) in failed {
            self.tile_failed(user, too_large);
        }
        let inner = self.inner();
        let ticking = (!inner.tiles.is_empty()).then(|| now + TICK);
        [inner.settle_at, ticking].into_iter().flatten().min()
    }

    /// The tiles made to match what is told; the new ones the WebView decodes, with their
    /// generation and codec.
    fn apply(&self, inner: &mut Inner, now: Instant) -> Vec<(UserId, u64, VideoCodec)> {
        let next = if self.is_voice.load(Ordering::Relaxed) {
            let Inner {
                on,
                undecodable,
                on_screen,
                ..
            } = &*inner;
            cameras_to_watch(
                on_screen,
                |id| on.contains_key(&id) && !undecodable.contains(&id),
                self.own_user_id,
            )
        } else {
            Vec::new()
        };
        inner.tiles.retain(|id, _| next.contains(id));
        if next != inner.told {
            inner.told = next.clone();
            let _ = self.tcp_tx.send(&ClientMessage::WatchCameras {
                user_ids: next.clone(),
                decodes: 0,
            });
        }
        let mut pulls = Vec::new();
        for id in next {
            if inner.tiles.contains_key(&id) {
                continue;
            }
            if let Some(&codec) = inner.on.get(&id) {
                let floor = inner.shown.floor_of(id);
                let tile = Tile::open(id, codec, self.picture.clone(), now, floor);
                if let Some(gen) = tile.webview() {
                    pulls.push((id, gen, codec));
                }
                inner.tiles.insert(id, tile);
            }
        }
        pulls
    }

    /// The WebView cannot show `user`'s camera it pulls under `gen`: the tile's own decoder takes
    /// it over from its next keyframe (as the share's `view_fallback`). A later tile's is kept.
    pub(crate) fn fallback(&self, user: UserId, gen: u64) {
        if let Some(tile) = self.inner().tiles.get_mut(&user) {
            if tile.webview() == Some(gen) {
                tile.back_to_native();
            }
        }
        // The tick looks at the new decoder (one that cannot open is said and dropped)
        self.wake.notify_one();
    }

    /// No decoder here opens for `user`'s camera: said once, and not asked for again in this room.
    fn tile_failed(&self, user: UserId, too_large: bool) {
        let codec = {
            let mut inner = self.inner();
            inner.undecodable.insert(user);
            inner.tiles.remove(&user).map(|t| t.codec)
        };
        (self.emit)(
            "camera-error",
            serde_json::json!({
                "user_id": user,
                "reason": if too_large {
                    "This camera's picture is larger than VoIPC shows".to_string()
                } else {
                    format!("This device cannot decode the {codec:?} video this camera sends")
                },
            }),
        );
        self.rewatch();
    }

    /// The connection ends: every tile closes.
    pub(crate) fn close(&self) {
        self.forget();
    }
}

/// The tick task of one connection's cameras: wakes when the view says something is due.
pub(crate) async fn tick_task(view: Arc<CameraView>) {
    loop {
        match view.tick(Instant::now()) {
            Some(at) => {
                tokio::select! {
                    _ = tokio::time::sleep_until(at.into()) => {}
                    _ = view.wake.notified() => {}
                }
            }
            None => view.wake.notified().await,
        }
    }
}

/// The page's pictures for a connection's tiles: to the main window only, where the tiles are
/// (a pop-out has none), with the server they came from.
pub(crate) fn picture_out(app: &tauri::AppHandle, server: &Arc<str>) -> PictureOut {
    let (app, server) = (app.clone(), server.clone());
    Arc::new(move |user, url| {
        let _ = app.emit_to(
            "main",
            "camera-picture",
            serde_json::json!({"server": &*server, "user_id": user, "url": url}),
        );
    })
}

/// A connection's camera news, as `emit_server` sends it.
pub(crate) fn emit_of(app: &tauri::AppHandle, server: &Arc<str>) -> Emit {
    let (app, server) = (app.clone(), server.clone());
    Arc::new(move |event, data| emit_server(&app, &server, event, data))
}

/// `ServerMessage::CameraStarted`: ours too, which the room was told of (`camera.rs`).
pub(super) fn on_camera_started(
    cx: &ConnCtx,
    user_id: UserId,
    codec: VideoCodec,
    width: u16,
    height: u16,
) {
    cx.cameras.started(user_id, codec, width, height);
    cx.camera.on_cameras_on(cx.cameras.cameras_on().len());
    if user_id == cx.own_user_id {
        cx.camera.on_started();
    }
}

/// `ServerMessage::CameraStopped`: ours too, which the relay ended (`camera.rs`).
pub(super) fn on_camera_stopped(cx: &ConnCtx, user_id: UserId) {
    cx.cameras.stopped(user_id);
    cx.camera.on_cameras_on(cx.cameras.cameras_on().len());
    if user_id == cx.own_user_id {
        // The device closes apart from the control reader (`OwnCamera::stop`)
        cx.camera.on_stopped_by_relay();
    }
}

/// The tiles on screen, in the page's order: the cameras among them are watched (at most nine).
#[tauri::command]
pub async fn watch_cameras(state: State<'_, AppState>, user_ids: Vec<u32>) -> Result<(), String> {
    if user_ids.len() > 256 {
        return Err("invalid userIds".into());
    }
    let conns = state.connections.read().await;
    voice(&state, &conns)?.cameras.watch(user_ids);
    Ok(())
}

/// The WebView cannot show the camera tile it pulls under `gen` (no decoder for it after all):
/// the app's own decoder takes that tile over.
#[tauri::command]
pub async fn camera_view_fallback(
    state: State<'_, AppState>,
    user_id: u32,
    gen: u64,
) -> Result<(), String> {
    let conns = state.connections.read().await;
    voice(&state, &conns)?.cameras.fallback(user_id, gen);
    Ok(())
}

/// The page's side of the `camera view:` line: over `span_ms`, the pictures that reached it and
/// those it drew, every tile together; and what it drew of each tile its WebView decodes, for
/// that tile's stats.
#[tauri::command]
pub async fn report_camera_view(
    state: State<'_, AppState>,
    span_ms: u32,
    came: u32,
    drew: u32,
    tiles: Option<Vec<PageTile>>,
) -> Result<(), String> {
    timing::page(span_ms, came, drew);
    if let Some(tiles) = tiles.filter(|t| !t.is_empty()) {
        if tiles.len() > 256 {
            return Err("invalid tiles".into());
        }
        let conns = state.connections.read().await;
        if let Ok(c) = voice(&state, &conns) {
            c.cameras.page_drew(&tiles);
        }
    }
    Ok(())
}
