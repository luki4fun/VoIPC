//! Screen shares: their sessions, viewers and fans, the edges that serve them, keyframes,
//! loss reports, and what ends with a sharer.

use super::*;

impl ServerState {
    /// Start a screen share. Returns session_ids of other channel members for notification.
    pub async fn start_screen_share(
        &self,
        user_id: UserId,
        session_id: SessionId,
        channel_id: ChannelId,
        format: impl Into<ShareFormat>,
        resolution: u16,
    ) -> anyhow::Result<Vec<SessionId>> {
        let format = format.into();
        if channel_id == 0 {
            anyhow::bail!("cannot screen share in the General channel");
        }

        // Every refusal happens before the session is marked as sharing: a
        // bail after that flag is set leaves the user unable to ever share
        // again (it is only cleared on stop).
        let mut channels = self.channels.write().await;
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel not found"))?;
        // A kick may have come between the session's word for its room and this lock, and its
        // cleanup be done: the share would stay for good
        if !channel.members.contains(&user_id) {
            anyhow::bail!(NOT_IN_ROOM);
        }
        if !channel.info.screen_share {
            anyhow::bail!("screen sharing is off in this channel");
        }

        // Mark user as sharing
        let sharer_tx = if let Some(mut session) = self.sessions.get_mut(&session_id) {
            if session.listen_only.contains(&channel_id) {
                anyhow::bail!("you can only listen in this channel");
            }
            if session.silence.voice() {
                anyhow::bail!("you cannot share your screen on this server for now");
            }
            if session.is_screen_sharing {
                anyhow::bail!("already screen sharing");
            }
            session.is_screen_sharing = true;
            session.share_budget = crate::media::ShareBudget::of(share_ceiling_kbps(resolution));
            session.control_tx.clone()
        } else {
            anyhow::bail!("session not found");
        };

        channel.screen_shares.insert(
            user_id,
            ScreenShareSession::new(user_id, session_id, format, share_ceiling_kbps(resolution)),
        );
        // The only place a fan is made: `refan` updates a fan of this channel only
        self.share_fans
            .insert(user_id, Fan::new(channel_id, sharer_tx));

        // Return other members' session_ids for broadcasting
        let others: Vec<SessionId> = channel
            .members
            .iter()
            .filter(|&&uid| uid != user_id)
            .filter_map(|&uid| self.sessions.contains_key(&uid).then_some(uid))
            .collect();

        Ok(others)
    }

    /// A share over its budget: counted at the next ceiling from now on, with the budget that
    /// goes with it, if this relay and the edges that carry it have room for the difference.
    /// Whether it was. An app may have gone on to a larger picture, which it does not say;
    /// what is counted is then what goes out all the same.
    pub(crate) async fn raise_share(&self, sharer: SessionId) -> bool {
        let Some((from, user_id, channel_id)) = self
            .sessions
            .get(&sharer)
            .and_then(|s| Some((s.share_budget.wants_more()?, s.user_id, s.channel_id)))
        else {
            return false;
        };
        let raised = {
            let mut channels = self.channels.write().await;
            let sent = video_egress_kbps(&channels);
            let share = channels
                .get_mut(&channel_id)
                .and_then(|c| c.screen_shares.get_mut(&user_id))
                .filter(|s| s.ceiling_kbps == from);
            share.and_then(|share| {
                let more = next_ceiling_kbps(from) - from;
                let copies = (share.local_viewers() + share.edges_fed()) as u64;
                let room = copies == 0
                    || sent + more as u64 * copies <= self.media.video_egress_mbit as u64 * 1000;
                let edges = || {
                    self.pool
                        .as_deref()
                        .is_none_or(|pool| pool.raise(share.on_edge.values(), more))
                };
                (room && edges()).then(|| {
                    share.ceiling_kbps += more;
                    share.ceiling_kbps
                })
            })
        };
        let Some(mut session) = self.sessions.get_mut(&sharer) else {
            return false;
        };
        match raised {
            Some(ceiling) => session.share_budget = crate::media::ShareBudget::of(ceiling),
            None => session.share_budget.no_more(),
        }
        raised.is_some()
    }

    /// Stop a screen share. Returns (viewer_session_ids, channel_member_session_ids).
    pub async fn stop_screen_share(
        &self,
        user_id: UserId,
        session_id: SessionId,
        channel_id: ChannelId,
    ) -> anyhow::Result<(Vec<(UserId, SessionId)>, Vec<SessionId>)> {
        let mut channels = self.channels.write().await;
        let removed = channels
            .get_mut(&channel_id)
            .and_then(|c| c.screen_shares.remove(&user_id));
        // Unmark user as sharing, unless a share of theirs is left in another room
        // (`shares_anywhere`): a stop asked of this one does not end that
        if let Some(mut session) = self.sessions.get_mut(&session_id) {
            if removed.is_some() || !shares_anywhere(&channels, user_id) {
                session.is_screen_sharing = false;
            }
        }
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel not found"))?;

        let share = removed.ok_or_else(|| anyhow::anyhow!("not screen sharing"))?;
        self.share_fans
            .remove_if(&user_id, |_, fan| fan.channel_id == channel_id);
        end_share(self, &share);

        // Clear watching state for all viewers
        let viewer_sessions: Vec<(UserId, SessionId)> = share
            .viewers
            .iter()
            .filter_map(|&vid| {
                self.sessions.get_mut(&vid)?.watching_screenshare = None;
                Some((vid, vid))
            })
            .collect();

        // All channel members for broadcast
        let member_sessions: Vec<SessionId> = channel
            .members
            .iter()
            .filter(|&&uid| uid != user_id)
            .filter_map(|&uid| self.sessions.contains_key(&uid).then_some(uid))
            .collect();

        Ok((viewer_sessions, member_sessions))
    }

    /// Start watching a screen share. Enforces one-at-a-time: a viewer of another share is
    /// taken out of that one. With `[pool]`, a viewer past the share's first `local_first`
    /// may be placed on an media edge (`Watched::edge`). Watching the same share again is
    /// never refused; on an edge it gets a fresh ticket, and the one before is revoked.
    pub async fn watch_screen_share(
        &self,
        viewer_user_id: UserId,
        viewer_session_id: SessionId,
        sharer_user_id: UserId,
        channel_id: ChannelId,
    ) -> anyhow::Result<Watched> {
        // Check if viewer is already watching someone else — auto-unwatch
        let (prev_unwatch, tunnel, avoid) = {
            let mut session = self
                .sessions
                .get_mut(&viewer_session_id)
                .ok_or_else(|| anyhow::anyhow!("session not found"))?;
            let avoid = avoided(&mut session.edge_avoid, Instant::now());
            (session.watching_screenshare, session.tunnel, avoid)
        };
        let pool = self.pool.as_deref();

        // Every refusal comes before anything changes: a click on somebody
        // whose share just ended must not cost the stream being watched, nor
        // leave a watch recorded for a share that does not exist (it is what
        // lets a session ask that user for keyframes and report losses).
        let mut channels = self.channels.write().await;
        let channel = channels
            .get(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel not found"))?;
        // As in `start_screen_share`: put out of the room meanwhile, they would go on watching
        if !channel.members.contains(&viewer_user_id) {
            anyhow::bail!(NOT_IN_ROOM);
        }
        let Some(share) = channel.screen_shares.get(&sharer_user_id) else {
            anyhow::bail!("user is not screen sharing");
        };
        let rewatch = share.viewers.contains(&viewer_user_id);
        // Room for one more, unless they watch it already (`[media]`, `[pool]`)
        let spot = if rewatch {
            None
        } else {
            Some(
                self.seat(&channels, share, tunnel, &avoid)
                    .map_err(|why| anyhow::anyhow!(why))?,
            )
        };
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel not found"))?;

        // Its sharer is told the new count by the fan (`ShareNews`)
        if let Some(prev_sharer_id) = prev_unwatch.filter(|&id| id != sharer_user_id) {
            if let Some(prev_share) = channel.screen_shares.get_mut(&prev_sharer_id) {
                prev_share.drop_viewer(viewer_user_id, pool);
                self.refan(channel_id, prev_share);
            }
        }

        if let Some(mut session) = self.sessions.get_mut(&viewer_session_id) {
            session.watching_screenshare = Some(sharer_user_id);
        }

        let share = channel
            .screen_shares
            .get_mut(&sharer_user_id)
            .ok_or_else(|| anyhow::anyhow!("user is not screen sharing"))?;

        let mut edge = None;
        match spot {
            Some(Spot::Edge(placement, view)) => {
                edge = Some((placement.id, view));
                share.put_on_edge(viewer_user_id, placement);
            }
            Some(Spot::Here) => {}
            // Again on its edge: a fresh slot there, and the one before revoked, so a viewer
            // holds one live ticket however often it clicks
            None => {
                let held = share.on_edge.get(&viewer_user_id);
                if let Some((placement, view)) =
                    held.and_then(|p| pool.and_then(|pool| pool.reslot(p, share.sharer_session_id)))
                {
                    edge = Some((placement.id, view));
                    share.put_on_edge(viewer_user_id, placement);
                }
            }
        }
        share.viewers.insert(viewer_user_id);
        // Again on a watch of the same share too: it is the list, so nobody is in it twice
        let first_viewer = self.refan(channel_id, share);

        Ok(Watched {
            sharer_sid: share.sharer_session_id,
            first_viewer,
            codec: share.codec,
            same_clock: share.same_clock,
            edge,
        })
    }

    /// Where a viewer who does not watch `share` yet is to watch it from: a media edge
    /// (`Pool::place`), or this relay, or nowhere, with why. Past the share's first
    /// `[pool] local_first` an edge is tried first, unless the viewer comes through the TCP
    /// tunnel; this relay takes one under its own `[media]` caps, which count only the viewers
    /// it serves itself. Within the first `local_first`, a viewer this relay has no room for
    /// goes to an edge that carries the share already, which costs this relay nothing more,
    /// rather than be refused. Called under the `channels` write lock, which the counts are
    /// made in.
    pub(super) fn seat(
        &self,
        channels: &HashMap<ChannelId, Channel>,
        share: &ScreenShareSession,
        tunnel: bool,
        avoid: &[String],
    ) -> Result<Spot, &'static str> {
        let local = share.local_viewers();
        let sent = video_egress_kbps(channels);
        let room_here =
            sent + share.ceiling_kbps as u64 <= self.media.video_egress_mbit as u64 * 1000;
        if let Some(pool) = &self.pool {
            // Without `room_here`, only an edge that carries the share is eligible
            if !tunnel && (local >= pool.local_first as usize || !room_here) {
                if let Some((placement, view)) = pool.place(
                    share.sharer_session_id,
                    share.ceiling_kbps,
                    avoid,
                    room_here,
                ) {
                    return Ok(Spot::Edge(placement, view));
                }
            }
        }
        if local as u32 >= self.media.share_viewers {
            return Err(SHARE_FULL);
        }
        if !room_here {
            return Err(VIDEO_FULL);
        }
        Ok(Spot::Here)
    }

    /// Ask a sharer for a keyframe, within the per-share budget every viewer's
    /// request shares (a burst of joiners or of losses is one IDR a second).
    /// Whether it was asked.
    pub(crate) fn relay_keyframe_request(&self, sharer_sid: SessionId) -> bool {
        let sharer_tx = match self.sessions.get_mut(&sharer_sid) {
            Some(mut session) => {
                if !session.keyframe_relay_rate.try_consume() {
                    return false;
                }
                session.control_tx.clone()
            }
            None => return false,
        };
        let _ = voipc_relay_control::send_msg(&sharer_tx, &ServerMessage::KeyframeRequested);
        true
    }

    /// Ask a sharer for a keyframe on behalf of `viewer` (its `RequestKeyframe`, its join):
    /// within that viewer's gap first (`video_link`), so one bad link costs the others one
    /// keyframe per 2 s (a lossy path with room) or 4-16 s (one that cannot carry the share)
    /// and not one a second (FA-3 F6), then within the share's budget.
    /// Takes no guard across the two.
    pub(crate) fn viewer_keyframe_request(&self, viewer: SessionId, sharer_sid: SessionId) {
        let Some(link) = self.sessions.get(&viewer).map(|s| s.video_link.clone()) else {
            return;
        };
        link.ask_keyframe(sharer_sid, tokio::time::Instant::now(), || {
            self.relay_keyframe_request(sharer_sid)
        });
    }

    /// The relay dropped a fragment of frame `frame_id` for `viewer` of `sharer_sid`'s share
    /// (its media queue was full): counted for the sharer's link counts (row 4.6), once a frame
    /// in the relay's drops (row 6.2), and the keyframe that ends the drop asked for as the
    /// viewer's (`viewer_keyframe_request`).
    pub(crate) fn video_dropped_for(
        &self,
        viewer: SessionId,
        sharer_sid: SessionId,
        frame_id: u32,
    ) {
        let Some(link) = self.sessions.get(&viewer).map(|s| s.video_link.clone()) else {
            return;
        };
        let frame = crate::video_stream::FrameKey {
            stream: crate::video_stream::Stream::share(sharer_sid),
            id: frame_id,
        };
        if link.overflowed(frame) {
            self.video_drops
                .count(sharer_sid, crate::video_drops::Why::Overflow, 1);
        }
        let now = tokio::time::Instant::now();
        link.dropped(now);
        link.ask_keyframe(sharer_sid, now, || self.relay_keyframe_request(sharer_sid));
    }

    /// A piece of frame `frame_id` of `sharer`'s share (its session `sharer_sid`) was dropped at
    /// an edge's full feed when the share was fanned out (`media`): the frame is lost for every
    /// viewer on that edge. Counted once a frame in the relay's drops (row 6.2, W5 review R4),
    /// however many of its pieces or feeds.
    pub(crate) fn feed_overflowed(&self, sharer: UserId, sharer_sid: SessionId, frame_id: u32) {
        let mark = u64::from(frame_id) + 1;
        let first = self
            .share_fans
            .get(&sharer)
            .is_some_and(|fan| fan.feed_overflow.swap(mark, Ordering::Relaxed) != mark);
        if first {
            self.video_drops
                .count(sharer_sid, crate::video_drops::Why::Overflow, 1);
        }
    }

    /// Of `viewers` (a fan's own: an edge's are on that edge), how many the relay dropped
    /// frames for in the last second and how many are behind (`video_link`). Takes each
    /// session's guard only to clone its link.
    fn link_counts(
        &self,
        viewers: &[(UserId, mpsc::Sender<Bytes>)],
        now: tokio::time::Instant,
    ) -> LinkCounts {
        let mut counts = LinkCounts::default();
        for (viewer, _) in viewers {
            let Some(link) = self.sessions.get(viewer).map(|s| s.video_link.clone()) else {
                continue;
            };
            counts.dropped += link.dropped_lately(now) as u32;
            counts.behind += link.behind(now) as u32;
        }
        counts
    }

    /// Seats again a viewer of `sharer`'s share in `channel_id` whose edge failed it or went
    /// away, taken out of the share's `viewers` and `on_edge` already (`seat`), and tells it
    /// where the share comes from now: `WatchAt` with another edge, or with none for this
    /// relay. With no room anywhere it watches nothing and is told why. Whether it still
    /// watches. The caller refans.
    pub(super) fn reseat(
        &self,
        channels: &mut HashMap<ChannelId, Channel>,
        channel_id: ChannelId,
        sharer: UserId,
        viewer: UserId,
        avoid: &[String],
    ) -> bool {
        let tunnel = self.sessions.get(&viewer).is_some_and(|s| s.tunnel);
        let Some(share) = channels
            .get(&channel_id)
            .and_then(|c| c.screen_shares.get(&sharer))
        else {
            return false;
        };
        let spot = self.seat(channels, share, tunnel, avoid);
        let Some(share) = channels
            .get_mut(&channel_id)
            .and_then(|c| c.screen_shares.get_mut(&sharer))
        else {
            return false;
        };
        let told = match spot {
            Ok(Spot::Edge(placement, view)) => {
                let msg = ServerMessage::WatchAt {
                    sharer_user_id: sharer,
                    placement: placement.id,
                    edge: Some(view),
                };
                share.viewers.insert(viewer);
                share.put_on_edge(viewer, placement);
                vec![msg]
            }
            Ok(Spot::Here) => {
                share.viewers.insert(viewer);
                // It joins the fan mid-stream: a keyframe, as for any join
                self.viewer_keyframe_request(viewer, share.sharer_session_id);
                vec![ServerMessage::WatchAt {
                    sharer_user_id: sharer,
                    placement: self.pool.as_ref().map_or(0, |p| p.next_placement()),
                    edge: None,
                }]
            }
            Err(why) => {
                if let Some(mut session) = self.sessions.get_mut(&viewer) {
                    if session.watching_screenshare == Some(sharer) {
                        session.watching_screenshare = None;
                    }
                }
                vec![
                    ServerMessage::StoppedWatchingScreenShare {
                        reason: "edge_lost".into(),
                    },
                    ServerMessage::WatchRefused {
                        sharer_user_id: sharer,
                        reason: why.into(),
                    },
                ]
            }
        };
        let watches = matches!(told[0], ServerMessage::WatchAt { .. });
        if let Some(session) = self.sessions.get(&viewer) {
            for msg in &told {
                let _ = voipc_relay_control::send_msg(&session.control_tx, msg);
            }
        }
        watches
    }

    /// A viewer says the edge of its `WatchAt` numbered `placement` failed it
    /// (`ClientMessage::EdgeFailed`, from a viewer of `sharer`'s share, within its rate). It
    /// is moved off that edge, which is revoked its ticket and not picked for it again for
    /// `pool::AVOID_FOR`: to another edge, or to this relay, or, with no room, out of the
    /// share. Not while the share itself has sent nothing for `pool::SHARE_SILENT_MS`: then
    /// no edge is to blame, and a stalled sharer would empty every edge onto this relay.
    /// A placement that is not the viewer's current one is ignored, so a late word about an
    /// edge it left never moves it off the one it is on.
    pub async fn edge_failed(
        &self,
        viewer: UserId,
        sharer: UserId,
        placement: u64,
        channel_id: ChannelId,
    ) {
        let Some(pool) = self.pool.as_deref() else {
            return;
        };
        let mut channels = self.channels.write().await;
        let Some(share) = channels
            .get_mut(&channel_id)
            .and_then(|c| c.screen_shares.get_mut(&sharer))
        else {
            self.limits.count("edge failed", "no such share");
            return;
        };
        match share.on_edge.get(&viewer) {
            Some(p) if p.id == placement => {}
            Some(_) => return self.limits.count("edge failed", "stale placement"),
            None => return self.limits.count("edge failed", "not on an edge"),
        }
        if self.share_silent(sharer) {
            return self.limits.count("edge failed", "share silent");
        }
        let Some(failed) = share.take_off_edge(viewer) else {
            return;
        };
        share.viewers.remove(&viewer);
        pool.unplace(&failed, share.sharer_session_id, share.ceiling_kbps, true);
        let avoid = match self.sessions.get_mut(&viewer) {
            Some(mut session) => {
                let now = Instant::now();
                let list = &mut session.edge_avoid;
                list.retain(|(edge, _)| *edge != failed.edge);
                list.push((failed.edge.clone(), now));
                if list.len() > crate::pool::MAX_AVOID {
                    list.remove(0);
                }
                avoided(list, now)
            }
            None => vec![failed.edge.clone()],
        };
        let watches = self.reseat(&mut channels, channel_id, sharer, viewer, &avoid);
        self.limits
            .count("edge failed", if watches { "moved" } else { "no room" });
        if let Some(share) = channels
            .get(&channel_id)
            .and_then(|c| c.screen_shares.get(&sharer))
        {
            self.refan(channel_id, share);
        }
    }

    /// Whether `sharer`'s share has sent no video for `pool::SHARE_SILENT_MS`, or none yet.
    pub(super) fn share_silent(&self, sharer: UserId) -> bool {
        let last = self
            .share_fans
            .get(&sharer)
            .map_or(0, |fan| fan.last_packet_ms.load(Ordering::Relaxed));
        crate::pool::share_silent(last, self.uptime_ms())
    }

    /// The edge link `name`/`link` ended: closed, timed out, or its queue full. Its viewers
    /// are seated again, with a new placement each, as after `edge_failed` but avoiding
    /// nothing (`move_off_edge`). Nobody is moved back once it returns.
    pub async fn edge_lost(&self, name: &str, link: u64, why: &str) {
        let Some(pool) = self.pool.as_deref() else {
            return;
        };
        let mut channels = self.channels.write().await;
        if !pool.unlink(self, name, link) {
            // Replaced by a newer link of the same edge, which moved its viewers then
            return;
        }
        let (moved, refused) = self.move_off_edge(&mut channels, name, link);
        tracing::info!("edge {name} offline ({why}); {moved} viewers moved, {refused} refused");
    }

    /// Seats again every viewer placed on the edge link `name`/`link`, which is gone from the
    /// pool already: `(moved, refused)`.
    pub(crate) fn move_off_edge(
        &self,
        channels: &mut HashMap<ChannelId, Channel>,
        name: &str,
        link: u64,
    ) -> (usize, usize) {
        let mut stranded = Vec::new();
        for (&channel_id, channel) in channels.iter_mut() {
            for (&sharer, share) in channel.screen_shares.iter_mut() {
                let gone: Vec<UserId> = share
                    .on_edge
                    .iter()
                    .filter(|(_, p)| p.edge == name && p.link == link)
                    .map(|(&viewer, _)| viewer)
                    .collect();
                for &viewer in &gone {
                    share.take_off_edge(viewer);
                    share.viewers.remove(&viewer);
                }
                if !gone.is_empty() {
                    stranded.push((channel_id, sharer, gone));
                }
            }
        }
        let (mut moved, mut refused) = (0, 0);
        for (channel_id, sharer, viewers) in stranded {
            for viewer in viewers {
                if self.reseat(channels, channel_id, sharer, viewer, &[]) {
                    moved += 1;
                } else {
                    refused += 1;
                }
            }
            if let Some(share) = channels
                .get(&channel_id)
                .and_then(|c| c.screen_shares.get(&sharer))
            {
                self.refan(channel_id, share);
            }
        }
        (moved, refused)
    }

    /// Stop watching a screen share.
    /// Returns (sharer_user_id, sharer_session_id, old_count, new_count).
    pub async fn stop_watching_screen_share(
        &self,
        viewer_user_id: UserId,
        viewer_session_id: SessionId,
        channel_id: ChannelId,
    ) -> anyhow::Result<(UserId, SessionId, u32, u32)> {
        let sharer_user_id = {
            let session = self
                .sessions
                .get(&viewer_session_id)
                .ok_or_else(|| anyhow::anyhow!("session not found"))?;
            session
                .watching_screenshare
                .ok_or_else(|| anyhow::anyhow!("not watching any screen share"))?
        };

        // Clear watching state
        if let Some(mut session) = self.sessions.get_mut(&viewer_session_id) {
            session.watching_screenshare = None;
        }

        let mut channels = self.channels.write().await;
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel not found"))?;

        let share = channel
            .screen_shares
            .get_mut(&sharer_user_id)
            .ok_or_else(|| anyhow::anyhow!("screen share not found"))?;

        let old_count = share.viewers.len() as u32;
        share.drop_viewer(viewer_user_id, self.pool.as_deref());
        let new_count = share.viewers.len() as u32;
        self.refan(channel_id, share);

        Ok((
            sharer_user_id,
            share.sharer_session_id,
            old_count,
            new_count,
        ))
    }

    /// Points a share's fan at its viewers' media queues again, after who watches changed,
    /// and gives the sharer the new count (`ShareNews::viewers_now`).
    ///
    /// Called under the `channels` write lock, which orders the rebuilds and the counts, and
    /// with no `sessions` guard held, since it reads `sessions`. A viewer whose session is
    /// gone gets nothing, as when the video path looked each one up. A fan of another
    /// channel is left alone: only `start_screen_share` makes one, so a share left behind in
    /// a channel its sharer has moved out of never takes over the fan of the share in force.
    /// Viewers on an edge are not in it: their edge's feed is (`Fan::feeds`), and the count
    /// is of everyone. Whether the sharer was told to start by this (`ShareNews::viewers_now`).
    pub(super) fn refan(&self, channel_id: ChannelId, share: &ScreenShareSession) -> bool {
        let local: LocalViewers = share
            .viewers
            .iter()
            .filter(|vid| !share.on_edge.contains_key(vid))
            .filter_map(|&vid| Some((vid, self.sessions.get(&vid)?.media_tx.clone())))
            .collect();
        if let Some(mut fan) = self.share_fans.get_mut(&share.sharer_user_id) {
            if fan.channel_id == channel_id {
                fan.local = local;
                return fan
                    .news
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .viewers_now(share.viewers.len() as u32);
            }
        }
        false
    }

    /// A viewer of `sharer`'s share lost frames (`ClientMessage::VideoLossReport`, already
    /// checked to come from a viewer of it, within its rate). Takes no `channels` lock.
    pub fn loss_reported(
        &self,
        sharer: UserId,
        viewer: UserId,
        frames_dropped: u32,
        frames_received: u32,
    ) {
        let now_ms = self.uptime_ms();
        if let Some(fan) = self.share_fans.get(&sharer) {
            fan.news
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .loss(viewer, frames_dropped, frames_received, now_ms);
        }
    }

    /// Each second (main.rs): tells every sharer whose viewer count moved since it was last
    /// told, those with more than `LOSS_SUMMARY_ABOVE` viewers how many lose frames, and
    /// those whose viewers' links the relay had to drop frames for or finds behind, how many
    /// (`ShareLinkSummary`, row 4.6). Also ends the edges' feeds that no viewer was placed
    /// for in 10 s (`Pool::tick`).
    pub fn share_tick(&self) {
        let now_ms = self.uptime_ms();
        let now = tokio::time::Instant::now();
        // The fans' viewers first, so no fan's guard is held while their sessions are read
        let fans: Vec<(UserId, LocalViewers)> = self
            .share_fans
            .iter()
            .map(|fan| (*fan.key(), fan.local.clone()))
            .collect();
        for (sharer, viewers) in fans {
            let links = self.link_counts(&viewers, now);
            if let Some(fan) = self.share_fans.get(&sharer) {
                fan.news
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .tick(now_ms, links);
            }
        }
        if let Some(pool) = &self.pool {
            pool.tick(self, Instant::now());
        }
    }

    /// Clean up screen share state when a user disconnects or leaves a channel.
    /// Returns a list of actions to take: (viewer notifications, sharer notifications).
    /// The sharer of a share the user watched is told the new count from here (`refan`).
    pub async fn cleanup_screen_shares_for_user(
        &self,
        user_id: UserId,
        session_id: SessionId,
        channel_id: ChannelId,
    ) -> ScreenShareCleanup {
        let mut cleanup = ScreenShareCleanup::default();

        let mut channels = self.channels.write().await;
        let Some(channel) = channels.get_mut(&channel_id) else {
            return cleanup;
        };

        // If the user was screen sharing, remove their share and notify viewers
        if let Some(share) = channel.screen_shares.remove(&user_id) {
            self.share_fans
                .remove_if(&user_id, |_, fan| fan.channel_id == channel_id);
            end_share(self, &share);
            for &viewer_id in &share.viewers {
                if let Some(mut vs) = self.sessions.get_mut(&viewer_id) {
                    vs.watching_screenshare = None;
                    cleanup.viewers_to_notify_stopped.push(viewer_id);
                }
            }
            cleanup.stopped_sharer_user_id = Some(user_id);
        }

        // Unmark sharing on session, unless a share of theirs is left in another room
        // (`shares_anywhere`), which its own cleanup ends
        let removed = cleanup.stopped_sharer_user_id.is_some();
        if let Some(mut session) = self.sessions.get_mut(&session_id) {
            if session.is_screen_sharing && (removed || !shares_anywhere(&channels, user_id)) {
                session.is_screen_sharing = false;
            }
        }
        let Some(channel) = channels.get_mut(&channel_id) else {
            return cleanup;
        };

        // If the user was watching someone, remove them as a viewer
        let watching = self
            .sessions
            .get(&session_id)
            .and_then(|s| s.watching_screenshare);

        if let Some(sharer_id) = watching {
            if let Some(share) = channel.screen_shares.get_mut(&sharer_id) {
                share.drop_viewer(user_id, self.pool.as_deref());
                self.refan(channel_id, share);
            }
            if let Some(mut session) = self.sessions.get_mut(&session_id) {
                session.watching_screenshare = None;
            }
        }

        // Collect all remaining channel members for broadcast
        cleanup.channel_member_sessions = channel
            .members
            .iter()
            .filter(|&&uid| uid != user_id)
            .filter_map(|&uid| self.sessions.contains_key(&uid).then_some(uid))
            .collect();

        cleanup
    }
}

/// Tracks an active screen share session within a channel.
pub struct ScreenShareSession {
    pub sharer_user_id: UserId,
    pub sharer_session_id: SessionId,
    /// Set of user_ids currently watching this share.
    pub viewers: HashSet<UserId>,
    /// Codec the sharer encodes with; handed to every viewer on watch.
    pub codec: VideoCodec,
    /// The sharer's sound and picture stamps share one clock (`ShareFormat`); handed to
    /// every viewer on watch, as the codec is.
    pub same_clock: bool,
    /// What it may send each viewer at its resolution (kbit/s), for `[media]`'s budget.
    pub ceiling_kbps: u32,
    /// The viewers a media edge serves (`[pool]`), and where. The rest of `viewers` are
    /// served by this relay. `viewers` names both, so the count, keyframe requests and loss
    /// reports are the same wherever a viewer watches from.
    pub on_edge: HashMap<UserId, crate::pool::Placement>,
    /// How many of `on_edge` each edge serves, by its name: this relay sends each of these
    /// edges one copy of the share.
    edges: HashMap<String, u32>,
}

impl ScreenShareSession {
    pub(super) fn new(
        sharer_user_id: UserId,
        sharer_session_id: SessionId,
        format: ShareFormat,
        ceiling_kbps: u32,
    ) -> Self {
        Self {
            sharer_user_id,
            sharer_session_id,
            viewers: HashSet::new(),
            codec: format.codec,
            same_clock: format.same_clock,
            ceiling_kbps,
            on_edge: HashMap::new(),
            edges: HashMap::new(),
        }
    }

    /// The viewers this relay sends the share to itself.
    pub fn local_viewers(&self) -> usize {
        self.viewers.len().saturating_sub(self.on_edge.len())
    }

    /// The edges this relay sends the share to, one copy each.
    pub fn edges_fed(&self) -> usize {
        self.edges.len()
    }

    /// What the share costs this relay to send (kbit/s), counted at its resolution: one copy
    /// for each of its own viewers, and one for each edge that serves any.
    pub fn egress_kbps(&self) -> u64 {
        self.ceiling_kbps as u64 * (self.local_viewers() + self.edges_fed()) as u64
    }

    pub(super) fn put_on_edge(&mut self, viewer: UserId, placement: crate::pool::Placement) {
        *self.edges.entry(placement.edge.clone()).or_insert(0) += 1;
        if let Some(before) = self.on_edge.insert(viewer, placement) {
            self.forget_edge(&before.edge);
        }
    }

    pub(super) fn take_off_edge(&mut self, viewer: UserId) -> Option<crate::pool::Placement> {
        let placement = self.on_edge.remove(&viewer)?;
        self.forget_edge(&placement.edge);
        Some(placement)
    }

    pub(super) fn forget_edge(&mut self, edge: &str) {
        if let Some(n) = self.edges.get_mut(edge) {
            *n -= 1;
            if *n == 0 {
                self.edges.remove(edge);
            }
        }
    }

    /// Takes `viewer` out of the share. One an edge served has its ticket's slot revoked
    /// there (`CoreMsg::Revoke`), so the edge ends it, and the edge's counts here go down.
    /// Whether it watched. The caller refans.
    pub(crate) fn drop_viewer(&mut self, viewer: UserId, pool: Option<&crate::pool::Pool>) -> bool {
        if let Some(placement) = self.take_off_edge(viewer) {
            if let Some(pool) = pool {
                pool.unplace(&placement, self.sharer_session_id, self.ceiling_kbps, true);
            }
        }
        self.viewers.remove(&viewer)
    }
}

/// The end of a share: what the relay dropped of it is logged (`video_drops`), and each edge
/// that carries it is told `CoreMsg::ShareEnded`, which ends its viewers there, and its counts
/// and feed of the share go. Every path that removes a share from its channel comes here.
pub(super) fn end_share(state: &ServerState, share: &ScreenShareSession) {
    // What the relay dropped of it, once, for its operator (row 6.2): counts by why only
    if let Some(dropped) = state.video_drops.ended(share.sharer_session_id) {
        tracing::info!(
            sharer = share.sharer_session_id,
            "share ended; video the relay dropped of it: {}",
            dropped.line()
        );
    }
    if let Some(pool) = &state.pool {
        pool.end_share(
            state,
            share.sharer_session_id,
            share.ceiling_kbps,
            share.on_edge.values(),
        );
    }
}

/// Whether `user` shares in any channel: what `UserSession::is_screen_sharing` says. A share
/// can be left in a room its sharer was moved out of until that move's own cleanup ends it
/// (a kick's comes after the log is written), and the flag stays up until it does, so that
/// no second share of the same sharer starts meanwhile: past `channels`, a share is known by
/// its sharer alone (its fan, the pool's placements and feeds, an edge's tickets), and two
/// would feed each other's edges and end each other there.
pub(super) fn shares_anywhere(channels: &HashMap<ChannelId, Channel>, user: UserId) -> bool {
    channels
        .values()
        .any(|c| c.screen_shares.contains_key(&user))
}

/// What a share costs this relay to send, all of them together (kbit/s): what `[media]
/// video_egress_mbit` is weighed against.
pub(crate) fn video_egress_kbps(channels: &HashMap<ChannelId, Channel>) -> u64 {
    channels
        .values()
        .flat_map(|c| c.screen_shares.values())
        .map(ScreenShareSession::egress_kbps)
        .sum()
}

/// What a sharer says of its share at the start, and each viewer is told on watch: the codec,
/// and whether its sound and picture stamps share one clock (protocol 28's marker, which the
/// relay only passes on). A bare codec is a share without the marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareFormat {
    pub codec: VideoCodec,
    pub same_clock: bool,
}

impl From<VideoCodec> for ShareFormat {
    fn from(codec: VideoCodec) -> Self {
        ShareFormat {
            codec,
            same_clock: false,
        }
    }
}

/// What `watch_screen_share` says.
#[derive(Debug)]
pub struct Watched {
    pub sharer_sid: SessionId,
    /// Nobody watched, as far as the sharer was told: it starts encoding for this watch, on a
    /// keyframe.
    pub first_viewer: bool,
    pub codec: VideoCodec,
    /// The share's `ShareFormat::same_clock`.
    pub same_clock: bool,
    /// Where the viewer fetches the share, when an edge serves it: `ServerMessage::WatchAt`'s
    /// placement and edge, to go right after `WatchingScreenShare`.
    pub edge: Option<(u64, EdgeView)>,
}

/// Where a viewer is seated (`ServerState::seat`).
pub(super) enum Spot {
    Edge(crate::pool::Placement, EdgeView),
    Here,
}

/// The edges a viewer is to avoid now, of those that failed it (`UserSession::edge_avoid`),
/// once those past `pool::AVOID_FOR` are forgotten.
pub(super) fn avoided(list: &mut Vec<(String, Instant)>, now: Instant) -> Vec<String> {
    list.retain(|(_, at)| now.saturating_duration_since(*at) < crate::pool::AVOID_FOR);
    list.iter().map(|(edge, _)| edge.clone()).collect()
}

/// Where one share's packets go (`ServerState::share_fans`), kept beside `channels` so the
/// video path takes no `channels` lock per packet. With a read lock for each packet, every
/// join, leave and watch waited behind the fan-out, and as the lock is write-preferring, a
/// write that waited held up every share's packets in turn.
///
/// Each half is swapped whole and read by cloning the `Arc`, so a packet goes to the list as
/// it was when the packet came in.
///
/// A camera's too (`ServerState::camera_fans`, 1.17), with what its sender hears of its
/// viewers as `N` (`camera::CameraNews`); no edge carries a camera, so its `feeds` stay empty.
pub struct Fan<N = ShareNews> {
    /// The channel the share is in. A packet goes out only while its sharer is still there:
    /// a kick moves the sharer to General under the lock, and the share is ended after.
    pub channel_id: ChannelId,
    /// The viewers on this relay with their media queues, as the share's `viewers` names
    /// them (a user's session id is their user id). Rebuilt under the `channels` write lock
    /// on every change of who watches, which keeps two rebuilds in order
    /// (`ServerState::refan`).
    pub local: LocalViewers,
    /// The feeds of the edges that carry this share. Empty while no edge does; the pool
    /// swaps it without the `channels` lock.
    pub feeds: Arc<[mpsc::Sender<Bytes>]>,
    /// When the share last sent a video fragment, in `ServerState::uptime_ms`; 0 while it has
    /// sent none. Viewers who say they get nothing from an edge are not moved while the share
    /// itself is silent. Screen audio does not count: viewers judge an edge by its video.
    pub last_packet_ms: Arc<AtomicU64>,
    /// What the sharer is told of its viewers. Here and not under `channels`, so a loss
    /// report, of which a big share's viewers send up to a thousand a second, takes no
    /// `channels` lock.
    pub news: Mutex<N>,
    /// The last frame an edge's full feed lost a piece of, as its id + 1 (0: none): counted
    /// once a frame (`ServerState::feed_overflowed`).
    feed_overflow: AtomicU64,
}

impl Fan {
    pub(super) fn new(channel_id: ChannelId, sharer_tx: ControlTx) -> Self {
        Self::with_news(channel_id, ShareNews::new(sharer_tx))
    }
}

impl<N> Fan<N> {
    /// A fan of no viewer yet, whose sender is told `news`.
    pub(super) fn with_news(channel_id: ChannelId, news: N) -> Self {
        Self {
            channel_id,
            local: Arc::from(Vec::new()),
            feeds: Arc::from(Vec::new()),
            last_packet_ms: Arc::default(),
            news: Mutex::new(news),
            feed_overflow: AtomicU64::new(0),
        }
    }
}

/// A share's viewers on this relay with their media queues (`Fan::local`).
pub type LocalViewers = Arc<[(UserId, mpsc::Sender<Bytes>)]>;

/// Above this many viewers a sharer hears its viewers' loss as one `VideoLossSummary` a
/// second, not as each viewer's `VideoLossReported`: a thousand viewers who each report
/// every 2 s were 500 messages a second to one app.
pub const LOSS_SUMMARY_ABOVE: u32 = 8;

/// A viewer's loss report counts in the summary for this long, as it does in the apps'
/// own tally of `VideoLossReported` (viewers report every 2 s).
pub const LOSS_REPORT_TTL_MS: u64 = 2_000;

/// What a sharer hears about its viewers, each kind at most once a second
/// (`ServerState::share_tick`), apart from the count going from 0, which goes at once: the app
/// captures only while somebody watches. Its going to 0 waits like the rest, so a viewer who
/// comes and goes does not switch the sharer's encoder on and off as fast as they can ask.
///
/// Sent under this lock, so two counts reach the app in the order they were made. Each
/// change of who watches comes here under the `channels` write lock (`ServerState::refan`),
/// the tick and the loss reports with no `channels` lock.
pub struct ShareNews {
    /// The sharer's control queue, taken when the share started: nothing here looks
    /// `sessions` up while the fan's shard is held.
    tx: ControlTx,
    /// How many watch, as the share's `viewers` counts them.
    viewers: u32,
    /// The count the sharer was told last.
    told: u32,
    /// The viewers who reported loss in the last `LOSS_REPORT_TTL_MS`, with when
    /// (`ServerState::uptime_ms`). Filled only while more than `LOSS_SUMMARY_ABOVE` watch.
    lossy: HashMap<UserId, u64>,
    /// A loss report came in since the last summary: a summary goes out only after news.
    fresh: bool,
    /// The sharer was last told link counts that were not all zero: an all-clear follows.
    links_told: bool,
}

impl ShareNews {
    pub(super) fn new(tx: ControlTx) -> Self {
        Self {
            tx,
            viewers: 0,
            told: 0,
            lossy: HashMap::new(),
            fresh: false,
            links_told: false,
        }
    }

    /// Who watches changed: from 0 the sharer is told at once, and this says so; the rest
    /// waits for the tick, which sends the last count of the second, if it is not what was
    /// told.
    pub(super) fn viewers_now(&mut self, viewers: u32) -> bool {
        self.viewers = viewers;
        let starts = viewers > 0 && self.told == 0;
        if starts {
            self.tell_count();
        }
        starts
    }

    pub(super) fn tell_count(&mut self) {
        self.told = self.viewers;
        let _ = voipc_relay_control::send_msg(
            &self.tx,
            &ServerMessage::ViewerCountChanged {
                viewer_count: self.viewers,
            },
        );
    }

    /// A viewer lost frames: relayed as it is to a sharer with few viewers, kept for the
    /// summary above `LOSS_SUMMARY_ABOVE`. A report of no loss counts for nothing there,
    /// as the apps count it.
    pub(super) fn loss(
        &mut self,
        viewer: UserId,
        frames_dropped: u32,
        frames_received: u32,
        now_ms: u64,
    ) {
        if self.viewers <= LOSS_SUMMARY_ABOVE {
            let _ = voipc_relay_control::send_msg(
                &self.tx,
                &ServerMessage::VideoLossReported {
                    viewer_user_id: viewer,
                    frames_dropped,
                    frames_received,
                },
            );
        } else if frames_dropped > 0 {
            self.lossy.insert(viewer, now_ms);
            self.fresh = true;
        }
    }

    /// Once a second: the count, if the sharer was told another, a summary of the loss
    /// reported since the last one, and the link counts while there is something to say
    /// (and once more when there no longer is).
    pub(super) fn tick(&mut self, now_ms: u64, links: LinkCounts) {
        if self.viewers != self.told {
            self.tell_count();
        }
        self.lossy
            .retain(|_, at| now_ms.saturating_sub(*at) < LOSS_REPORT_TTL_MS);
        if std::mem::take(&mut self.fresh) && !self.lossy.is_empty() {
            // Somebody who reported and left within the 2 s still counts, but never past
            // how many watch: the app weighs the one against the other.
            let reporters = (self.lossy.len() as u32).min(self.viewers);
            let _ = voipc_relay_control::send_msg(
                &self.tx,
                &ServerMessage::VideoLossSummary {
                    reporters,
                    viewers: self.viewers,
                },
            );
        }
        let news = links.dropped > 0 || links.behind > 0;
        if news || self.links_told {
            // Never more than watch: the app weighs the one against the other
            let _ = voipc_relay_control::send_msg(
                &self.tx,
                &ServerMessage::ShareLinkSummary {
                    viewers: self.viewers,
                    dropped: links.dropped.min(self.viewers),
                    behind: links.behind.min(self.viewers),
                },
            );
        }
        self.links_told = news;
    }
}

/// Of a share's viewers on this relay, how many it dropped frames for in the last second and
/// how many are behind (`ServerState::link_counts`), for `ShareLinkSummary`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LinkCounts {
    pub dropped: u32,
    pub behind: u32,
}

/// What a share may send each viewer, by its resolution (kbit/s): the encoders' top rates.
pub fn share_ceiling_kbps(resolution: u16) -> u32 {
    match resolution {
        1080.. => crate::media::SHARE_TOP_KBPS,
        720.. => 4000,
        _ => 2000,
    }
}

/// The ceiling above `kbps` (`share_ceiling_kbps`).
fn next_ceiling_kbps(kbps: u32) -> u32 {
    if kbps < share_ceiling_kbps(720) {
        share_ceiling_kbps(720)
    } else {
        share_ceiling_kbps(1080)
    }
}

/// A share or a watch asked for a room its asker is out of by now.
const NOT_IN_ROOM: &str = "you are not in this channel";

/// A watch refused for room, not because of anything the viewer did.
pub const SHARE_FULL: &str =
    "This share is full: it has as many viewers as this server carries. Try again later.";

pub const VIDEO_FULL: &str = "This server is sending all the video it can. Try again later.";

/// Result of cleaning up screen share state when a user leaves.
#[derive(Default)]
pub struct ScreenShareCleanup {
    /// Viewers to notify that the share they were watching stopped.
    pub viewers_to_notify_stopped: Vec<SessionId>,
    /// The user_id of the share that stopped (if any).
    pub stopped_sharer_user_id: Option<UserId>,
    /// All remaining channel member session_ids (for broadcast).
    pub channel_member_sessions: Vec<SessionId>,
}
