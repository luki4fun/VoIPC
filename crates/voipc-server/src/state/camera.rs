//! Cameras (protocol 28, 1.17): whose camera is on in each channel, who watches whose, where a
//! camera's packets go (its `Fan`), and what its sender hears of its viewers (`CameraNews`).
//! The relay learns whose camera is on, who watches whose, and its frames' sizes and times, as
//! for a share; nothing from the picture. A camera has no sound of its own.

use super::share::{video_egress_kbps, LinkCounts, LocalViewers};
use super::*;
use crate::video_stream::{FrameKey, Stream};

/// The highest `camera_ceiling_kbps`: what a camera's own budget is made for.
pub(crate) const CAMERA_TOP_KBPS: u32 = 1250;

/// What a camera may send each viewer (kbit/s) while `cameras_on` are on in its room, for
/// `[media] video_egress_mbit`: the best quality the apps send then (`top_among` in
/// `voipc_share::camera`: 1100, 850 or 600 kbit/s), with its headers.
pub(crate) fn camera_ceiling_kbps(cameras_on: usize) -> u64 {
    match cameras_on {
        0..=2 => CAMERA_TOP_KBPS as u64,
        3..=4 => 950,
        _ => 700,
    }
}

/// Why a camera start is refused, in words the app shows as they are.
pub const CAMERA_NOT_HERE: &str = "You can turn your camera on only in a voice room.";
pub const CAMERAS_OFF: &str = "Cameras are off in this channel.";
pub const CAMERA_LISTEN_ONLY: &str =
    "You can only listen in this channel, so your camera stays off.";
pub const CAMERA_HELD: &str = "You cannot turn your camera on on this server for now.";
pub const CAMERAS_FULL: &str =
    "This channel has as many cameras on as this server carries. Try again later.";
/// Why a camera that was on is stopped by the relay (told with `CameraRefused`).
pub const CAMERAS_SWITCHED_OFF: &str = "Cameras were switched off in this channel.";
pub const CAMERA_NOW_LISTEN_ONLY: &str =
    "You can only listen in this channel now, so your camera is off.";
pub const CAMERA_NOW_HELD: &str = "You cannot have your camera on on this server for now.";

impl ServerState {
    /// Turn `user`'s camera on in `channel_id`, the channel it is in. Anyone who may speak
    /// there may (its gate, the server's restrictions), while the channel's `cameras` option is
    /// on and it has fewer than `[media] cameras_per_channel` on. A start while it is on
    /// already is its new format. The members to tell `CameraStarted` (all of them, the sender
    /// too), or why not.
    pub async fn start_camera(
        &self,
        user: UserId,
        channel_id: ChannelId,
        format: CameraFormat,
    ) -> Result<Vec<SessionId>, &'static str> {
        if channel_id == 0 {
            return Err(CAMERA_NOT_HERE);
        }
        let mut channels = self.channels.write().await;
        let channel = channels.get_mut(&channel_id).ok_or(CAMERA_NOT_HERE)?;
        if channel.info.text || !channel.members.contains(&user) {
            return Err(CAMERA_NOT_HERE);
        }
        if !channel.info.cameras {
            return Err(CAMERAS_OFF);
        }
        let sender_tx = {
            let session = self.sessions.get(&user).ok_or(CAMERA_NOT_HERE)?;
            if session.listen_only.contains(&channel_id) {
                return Err(CAMERA_LISTEN_ONLY);
            }
            if session.silence.voice() {
                return Err(CAMERA_HELD);
            }
            session.control_tx.clone()
        };
        // A camera left on in another channel (its move's cleanup still to come) is not
        // started twice: its fan is known by its sender alone
        if self
            .camera_fans
            .get(&user)
            .is_some_and(|fan| fan.channel_id != channel_id)
        {
            return Err(CAMERA_NOT_HERE);
        }
        match channel.cameras.get_mut(&user) {
            Some(camera) => {
                camera.format = format;
                // Its sender starts afresh: told the count again
                if let Some(fan) = self.camera_fans.get(&user) {
                    fan.news
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .tell_count();
                }
            }
            None => {
                if channel.cameras.len() >= self.media.cameras_per_channel as usize {
                    return Err(CAMERAS_FULL);
                }
                channel.cameras.insert(
                    user,
                    CameraSession {
                        format,
                        viewers: HashMap::new(),
                    },
                );
                self.camera_fans
                    .insert(user, Fan::with_news(channel_id, CameraNews::new(sender_tx)));
            }
        }
        Ok(channel
            .members
            .iter()
            .filter_map(|&uid| self.sessions.contains_key(&uid).then_some(uid))
            .collect())
    }

    /// Turn `user`'s camera off, wherever it is on. Its viewers watch it no more. The members
    /// of its channel to tell `CameraStopped` (all of them, the sender too), none if it was
    /// not on.
    pub async fn stop_camera(&self, user: UserId) -> Option<Vec<SessionId>> {
        let mut channels = self.channels.write().await;
        self.stop_camera_in(&mut channels, user)
    }

    /// `stop_camera` under the `channels` write lock.
    pub(super) fn stop_camera_in(
        &self,
        channels: &mut HashMap<ChannelId, Channel>,
        user: UserId,
    ) -> Option<Vec<SessionId>> {
        let channel_id = self.camera_fans.get(&user).map(|fan| fan.channel_id)?;
        self.camera_fans.remove(&user);
        let channel = channels.get_mut(&channel_id)?;
        let camera = channel.cameras.remove(&user)?;
        self.camera_ended(user, &camera);
        Some(
            channel
                .members
                .iter()
                .filter_map(|&uid| self.sessions.contains_key(&uid).then_some(uid))
                .collect(),
        )
    }

    /// A camera's end, on every path that removes one from its channel: its viewers watch it
    /// no more, and what the relay dropped of it is logged once (`video_drops`).
    pub(super) fn camera_ended(&self, user: UserId, camera: &CameraSession) {
        for viewer in camera.viewers.keys() {
            if let Some(mut session) = self.sessions.get_mut(viewer) {
                session.watching_cameras.remove(&user);
                session.video_link.forget_camera(user);
            }
        }
        if let Some(dropped) = self.video_drops.ended(Stream::camera(user)) {
            tracing::info!(
                sender = user,
                "camera off; video the relay dropped of it: {}",
                dropped.line()
            );
        }
    }

    /// The cameras `viewer` shows now (`WatchCameras`): the whole set each time. Of
    /// `wanted`, the first `[media] cameras_watched` that are on in its channel and not its
    /// own, while the video this relay sends stays within `[media] video_egress_mbit` (a
    /// share's viewer is never refused for cameras: cameras take what the shares leave). Those
    /// it stops watching and those it starts are refanned, and their senders told the counts.
    /// The cameras it starts watching that had viewers already: each needs a keyframe asked
    /// for it (a first viewer's sender starts encoding on one).
    pub async fn watch_cameras(
        &self,
        viewer: UserId,
        channel_id: ChannelId,
        wanted: &[UserId],
        decodes: u16,
    ) -> Vec<SessionId> {
        let mut channels = self.channels.write().await;
        let Some(before) = self
            .sessions
            .get(&viewer)
            .map(|s| s.watching_cameras.clone())
        else {
            return Vec::new();
        };
        let mut now: HashSet<UserId> = HashSet::new();
        if let Some(channel) = channels.get(&channel_id).filter(|_| channel_id != 0) {
            let budget = self.media.video_egress_mbit as u64 * 1000;
            // Counted only for a camera it does not watch yet: a set that only drops some, or
            // names the same again, walks no channel
            let mut sent: Option<u64> = None;
            for &camera in wanted {
                if now.len() >= self.media.cameras_watched as usize {
                    break;
                }
                if camera == viewer || now.contains(&camera) {
                    continue;
                }
                if !channel.cameras.contains_key(&camera) {
                    continue;
                }
                if !before.contains(&camera) {
                    let so_far = *sent.get_or_insert_with(|| {
                        video_egress_kbps(&channels) + Self::camera_egress_kbps(&channels)
                    });
                    let more = so_far + camera_ceiling_kbps(channel.cameras.len());
                    if more > budget {
                        self.limits.count("camera watch", "video full");
                        continue;
                    }
                    sent = Some(more);
                }
                now.insert(camera);
            }
        }
        let mut asks = Vec::new();
        for &camera in before.difference(&now) {
            self.leave_camera(&mut channels, viewer, camera);
        }
        if let Some(channel) = channels.get_mut(&channel_id) {
            for &camera in &now {
                let Some(cam) = channel.cameras.get_mut(&camera) else {
                    continue;
                };
                let had = cam.viewers.len();
                let new = cam.viewers.insert(viewer, decodes) != Some(decodes);
                if new {
                    self.refan_camera(channel_id, camera, cam);
                }
                if !before.contains(&camera) && had > 0 {
                    asks.push(camera);
                }
            }
        }
        if let Some(mut session) = self.sessions.get_mut(&viewer) {
            session.watching_cameras = now;
        }
        asks
    }

    /// What the cameras this relay sends cost it, all together (kbit/s), at each one's ceiling:
    /// one copy per viewer (no edge carries a camera).
    pub(crate) fn camera_egress_kbps(channels: &HashMap<ChannelId, Channel>) -> u64 {
        channels
            .values()
            .map(|c| {
                let watched: usize = c.cameras.values().map(|camera| camera.viewers.len()).sum();
                watched as u64 * camera_ceiling_kbps(c.cameras.len())
            })
            .sum()
    }

    /// `viewer` stops watching `camera`, in whichever channel it is on: refanned.
    fn leave_camera(
        &self,
        channels: &mut HashMap<ChannelId, Channel>,
        viewer: UserId,
        camera: UserId,
    ) {
        if let Some(session) = self.sessions.get(&viewer) {
            session.video_link.forget_camera(camera);
        }
        let Some(channel_id) = self.camera_fans.get(&camera).map(|fan| fan.channel_id) else {
            return;
        };
        if let Some(cam) = channels
            .get_mut(&channel_id)
            .and_then(|c| c.cameras.get_mut(&camera))
        {
            if cam.viewers.remove(&viewer).is_some() {
                self.refan_camera(channel_id, camera, cam);
            }
        }
    }

    /// Points a camera's fan at its viewers' media queues again, after who watches changed,
    /// and gives its sender the new count and codecs (`CameraNews::viewers_now`). Under the
    /// `channels` write lock, with no `sessions` guard held, as the share's `refan`.
    fn refan_camera(&self, channel_id: ChannelId, sender: UserId, camera: &CameraSession) {
        let local: LocalViewers = camera
            .viewers
            .keys()
            .filter_map(|&vid| Some((vid, self.sessions.get(&vid)?.media_tx.clone())))
            .collect();
        let decodes = camera.viewers.values().fold(u16::MAX, |all, &d| all & d);
        if let Some(mut fan) = self.camera_fans.get_mut(&sender) {
            if fan.channel_id == channel_id {
                fan.local = local;
                fan.news
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .viewers_now(camera.viewers.len() as u32, decodes);
            }
        }
    }

    /// What ends with `user` in `channel_id` (leave, move, kick, disconnect): its own camera
    /// (the members to tell `CameraStopped`, if it was on) and its watching of every camera.
    pub async fn cleanup_cameras_for_user(&self, user: UserId) -> Option<Vec<SessionId>> {
        let mut channels = self.channels.write().await;
        let stopped = self.stop_camera_in(&mut channels, user);
        let watching = self
            .sessions
            .get_mut(&user)
            .map(|mut s| std::mem::take(&mut s.watching_cameras))
            .unwrap_or_default();
        for camera in watching {
            self.leave_camera(&mut channels, user, camera);
        }
        stopped
    }

    /// A session is gone (`remove_session`, under the `channels` write lock): out of every
    /// camera's viewers and its own camera's fan gone, whatever cleanup ran before.
    pub(super) fn cameras_session_gone(
        &self,
        channels: &mut HashMap<ChannelId, Channel>,
        user: UserId,
    ) {
        let _ = self.stop_camera_in(channels, user);
        for (&channel_id, channel) in channels.iter_mut() {
            for (&sender, camera) in channel.cameras.iter_mut() {
                if camera.viewers.remove(&user).is_some() {
                    self.refan_camera(channel_id, sender, camera);
                }
            }
        }
    }

    /// `CameraStarted` for each camera on in `channel_id`: what a joiner is told.
    pub async fn cameras_on_in(&self, channel_id: ChannelId) -> Vec<ServerMessage> {
        self.channels
            .read()
            .await
            .get(&channel_id)
            .map(|c| {
                c.cameras
                    .iter()
                    .map(|(&user, camera)| camera.format.started(user))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whose cameras are on in `channel_id`.
    pub async fn cameras_in(&self, channel_id: ChannelId) -> Vec<UserId> {
        self.channels
            .read()
            .await
            .get(&channel_id)
            .map(|c| c.cameras.keys().copied().collect())
            .unwrap_or_default()
    }

    /// The channel `user`'s camera is on in, if it is on.
    pub fn camera_channel(&self, user: UserId) -> Option<ChannelId> {
        self.camera_fans.get(&user).map(|fan| fan.channel_id)
    }

    /// Ask a camera's sender for a keyframe, within its own budget, which every viewer's ask
    /// shares (a burst of joiners or losses is one keyframe a second). Only while it is on.
    /// Whether it was asked.
    pub(crate) fn relay_camera_keyframe_request(&self, sender: SessionId) -> bool {
        if !self.camera_fans.contains_key(&sender) {
            return false;
        }
        let tx = match self.sessions.get_mut(&sender) {
            Some(mut session) => {
                if !session.camera_key_rate.try_consume() {
                    return false;
                }
                session.control_tx.clone()
            }
            None => return false,
        };
        let _ = voipc_relay_control::send_msg(&tx, &ServerMessage::CameraKeyframeRequested);
        true
    }

    /// Ask a camera's sender for a keyframe on behalf of `viewer` (its `RequestCameraKeyframe`,
    /// its watch): within that viewer's gap for that camera (`video_link`), then within the
    /// camera's budget.
    pub(crate) fn viewer_camera_keyframe_request(&self, viewer: SessionId, sender: SessionId) {
        let Some(link) = self.sessions.get(&viewer).map(|s| s.video_link.clone()) else {
            return;
        };
        link.ask_camera_keyframe(sender, tokio::time::Instant::now(), || {
            self.relay_camera_keyframe_request(sender)
        });
    }

    /// A fragment of frame `frame_id` of `sender`'s camera was dropped at `viewer`'s full media
    /// queue when it was fanned out: counted once a frame, for the camera's link counts, and
    /// the keyframe that ends it asked as the viewer's.
    pub(crate) fn camera_dropped_for(&self, viewer: SessionId, sender: SessionId, frame_id: u32) {
        let Some(link) = self.sessions.get(&viewer).map(|s| s.video_link.clone()) else {
            return;
        };
        let stream = Stream::camera(sender);
        if link.overflowed(FrameKey {
            stream,
            id: frame_id,
        }) {
            self.video_drops
                .count(stream, crate::video_drops::Why::Overflow, 1);
        }
        let now = tokio::time::Instant::now();
        link.camera_dropped(sender, now);
        link.ask_camera_keyframe(sender, now, || self.relay_camera_keyframe_request(sender));
    }

    /// A viewer of `sender`'s camera lost frames (`CameraLossReport`, already checked to come
    /// from a viewer of it, within its rate): counted for the sender's `CameraLinkSummary`,
    /// never passed on with who.
    pub fn camera_loss_reported(&self, sender: UserId, viewer: UserId, frames_dropped: u32) {
        let now_ms = self.uptime_ms();
        if let Some(fan) = self.camera_fans.get(&sender) {
            fan.news
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .loss(viewer, frames_dropped, now_ms);
        }
    }

    /// Each second (tickers.rs): tells each camera's sender a viewer count that moved since it
    /// was last told, and while there is something to say, how many of its viewers reported
    /// loss, how many it dropped frames for and how many are behind (`CameraLinkSummary`).
    pub fn camera_tick(&self) {
        let now_ms = self.uptime_ms();
        let now = tokio::time::Instant::now();
        // The fans' viewers first, so no fan's guard is held while their sessions are read
        let fans: Vec<(UserId, LocalViewers)> = self
            .camera_fans
            .iter()
            .map(|fan| (*fan.key(), fan.local.clone()))
            .collect();
        for (sender, viewers) in fans {
            let mut links = LinkCounts::default();
            for (viewer, _) in viewers.iter() {
                let Some(link) = self.sessions.get(viewer).map(|s| s.video_link.clone()) else {
                    continue;
                };
                links.dropped += link.camera_dropped_lately(sender, now) as u32;
                links.behind += link.behind(now) as u32;
            }
            if let Some(fan) = self.camera_fans.get(&sender) {
                fan.news
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .tick(now_ms, links);
            }
        }
    }
}

/// A camera that is on (`Channel::cameras`).
pub struct CameraSession {
    pub format: CameraFormat,
    /// Who watches it, with the codecs each decodes (`WatchCameras.decodes`).
    pub viewers: HashMap<UserId, u16>,
}

/// What a camera's sender says of it at its start (`StartCamera`), and its channel is told
/// (`CameraStarted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraFormat {
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub same_clock: bool,
}

impl CameraFormat {
    pub fn started(&self, user_id: UserId) -> ServerMessage {
        ServerMessage::CameraStarted {
            user_id,
            codec: self.codec,
            width: self.width,
            height: self.height,
            same_clock: self.same_clock,
        }
    }
}

/// A camera's viewer reports count for this long (apps report every 2 s, as for a share).
pub const CAMERA_LOSS_TTL_MS: u64 = 2_000;

/// What a camera's sender hears about its viewers, each kind at most once a second
/// (`ServerState::camera_tick`), apart from the count going to 0 or from 0, which goes at
/// once: its app encodes only while somebody watches. Counts only, never who. Sent under this
/// lock, so two counts reach the app in the order they were made.
pub struct CameraNews {
    tx: ControlTx,
    /// How many watch, and the codecs all of them decode.
    viewers: u32,
    decodes: u16,
    /// What the sender was told last.
    told: (u32, u16),
    /// The viewers who reported loss in the last `CAMERA_LOSS_TTL_MS`, with when.
    lossy: HashMap<UserId, u64>,
    /// The sender was last told link counts that were not all zero: an all-clear follows.
    links_told: bool,
}

impl CameraNews {
    pub(super) fn new(tx: ControlTx) -> Self {
        Self {
            tx,
            viewers: 0,
            decodes: 0,
            told: (0, 0),
            lossy: HashMap::new(),
            links_told: false,
        }
    }

    /// Who watches changed: to 0 or from 0 the sender is told at once, the rest waits for the
    /// tick.
    pub(super) fn viewers_now(&mut self, viewers: u32, decodes: u16) {
        self.viewers = viewers;
        self.decodes = if viewers == 0 { 0 } else { decodes };
        if (viewers == 0) != (self.told.0 == 0) {
            self.tell_count();
        }
    }

    pub(super) fn tell_count(&mut self) {
        self.told = (self.viewers, self.decodes);
        let _ = voipc_relay_control::send_msg(
            &self.tx,
            &ServerMessage::CameraViewerCount {
                count: self.viewers,
                decodes: self.decodes,
            },
        );
    }

    /// A viewer lost frames: counted, never passed on. A report of no loss counts for nothing.
    pub(super) fn loss(&mut self, viewer: UserId, frames_dropped: u32, now_ms: u64) {
        if frames_dropped > 0 {
            self.lossy.insert(viewer, now_ms);
        }
    }

    /// Once a second: the count, if the sender was told another, and the link counts while
    /// there is something to say (and once more when there no longer is), each never past how
    /// many watch.
    pub(super) fn tick(&mut self, now_ms: u64, links: LinkCounts) {
        if (self.viewers, self.decodes) != self.told {
            self.tell_count();
        }
        self.lossy
            .retain(|_, at| now_ms.saturating_sub(*at) < CAMERA_LOSS_TTL_MS);
        let reporters = (self.lossy.len() as u32).min(self.viewers);
        let news = reporters > 0 || links.dropped > 0 || links.behind > 0;
        if news || self.links_told {
            let _ = voipc_relay_control::send_msg(
                &self.tx,
                &ServerMessage::CameraLinkSummary {
                    viewers: self.viewers,
                    reporters,
                    dropped: links.dropped.min(self.viewers),
                    behind: links.behind.min(self.viewers),
                },
            );
        }
        self.links_told = news;
    }
}

#[cfg(test)]
mod tests;
