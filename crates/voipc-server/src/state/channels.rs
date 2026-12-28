//! Channels themselves: the model, creating and deleting them, and their password,
//! proximity, options and routing.

use super::*;

impl ServerState {
    /// Forget every routing decision for one channel. Called when its `routed`
    /// flag goes off, so the switch hands everybody back at once rather than
    /// leaving a stale table deciding who is audible.
    ///
    /// `members` are the people standing in it right now: their own "these are
    /// the ones I want to hear" requests belong to the channel as much as the
    /// game server's table does, and a filter left behind would be enforced
    /// again the moment somebody switched routing back on.
    pub fn clear_routing(&self, channel_id: ChannelId, members: impl IntoIterator<Item = UserId>) {
        let sessions = members
            .into_iter()
            .filter(|uid| self.sessions.contains_key(uid));
        self.routing.clear_channel(channel_id, sessions);
    }

    /// Create a new user-created channel.
    pub async fn create_channel(
        &self,
        name: String,
        password: Option<String>,
        proximity: ProximityMode,
        anonymous: bool,
        text: bool,
        created_by: UserId,
    ) -> anyhow::Result<ChannelInfo> {
        // A text channel has no voice, so no mode and no screen share.
        let proximity = if text { ProximityMode::Off } else { proximity };
        // Pseudonyms only hide a member who is nowhere else: user ids are the
        // same everywhere, and a text channel is one you are in *besides* the
        // voice channel you stand in, so anyone could match the two rosters up.
        if text && anonymous {
            anyhow::bail!("a text channel cannot be anonymous");
        }
        if proximity != ProximityMode::Off && !self.settings.proximity_enabled {
            anyhow::bail!("proximity chat is disabled on this server");
        }

        let mut channels = self.channels.write().await;

        // Count only user-created channels (exclude General and persistent channels)
        let user_channels = channels
            .values()
            .filter(|ch| !ch.persistent && ch.info.channel_id != 0)
            .count();
        if user_channels >= self.settings.max_channels as usize {
            anyhow::bail!("maximum number of channels reached");
        }

        // Check for duplicate names, ignoring case as channels.json does: a
        // made-up "Announcements" beside the real "announcements" is a look-alike.
        // By the one rule a channel made in the panel goes by, where a text channel
        // may share the lobby's name (W3-32)
        let lower = name.to_lowercase();
        if crate::layout::name_taken(&channels, &lower, text, None) {
            anyhow::bail!("a channel with that name already exists");
        }

        let channel_id = self.next_channel_id();
        // Guard the insert, not the counter. An id that is already in the map
        // means the counter wrapped and came back round to something live —
        // and the first id it comes back to is 0, which is General. Inserting
        // over it would delete the lobby and every membership in it, so refuse
        // the creation instead; the counter is the thing that is broken, and
        // the map is where that becomes visible.
        if channels.contains_key(&channel_id) {
            anyhow::bail!("channel id {} is already in use", channel_id);
        }
        let has_password = password.is_some();

        let info = ChannelInfo {
            channel_id,
            name,
            has_password,
            created_by: Some(created_by),
            proximity,
            // A user-created channel is an ordinary room; the rest are set
            // afterwards through SetChannelOptions.
            anonymous,
            screen_share: !text,
            // A text channel carries no camera, as no screen share
            cameras: !text,
            text,
            // Only a channel from channels.json can ask every client to join
            // it; a user-created one is joined by the people who want it.
            auto_join: false,
            // Off until somebody sets it, like every other option here.
            message_ttl_secs: 0,
            // A temporary channel keeps nothing: it is gone when it empties.
            log: String::new(),
            ..Default::default()
        };

        channels.insert(
            channel_id,
            Channel {
                info: info.clone(),
                members: HashSet::new(),
                password: password.map(Zeroizing::new),
                delete_timer: None,
                invited_users: HashSet::new(),
                summons: HashMap::new(),
                screen_shares: HashMap::new(),
                cameras: HashMap::new(),
                persistent: false,
                pseudonyms: HashMap::new(),
                log_conv: String::new(),
                gate: ChannelGate::default(),
                gate_key: String::new(),
                kept: false,
                follow: Follow::default(),
            },
        );

        Ok(info)
    }

    /// Delete an empty, non-General, non-persistent channel. Returns the groups its gate let
    /// see it: nobody else is to hear of its end.
    pub async fn delete_channel(&self, channel_id: ChannelId) -> anyhow::Result<Vec<String>> {
        if channel_id == 0 {
            anyhow::bail!("cannot delete the General channel");
        }

        let mut channels = self.channels.write().await;
        let channel = channels
            .get(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        if channel.persistent {
            anyhow::bail!("cannot delete a persistent channel");
        }

        if !channel.members.is_empty() {
            anyhow::bail!("channel is not empty");
        }
        let groups = channel.gate.groups.clone();

        // Plain drop, no abort: the caller IS the timer task whose handle is
        // stored here — aborting it would cancel the ChannelDeleted broadcast
        // that follows at its next yield point.
        self.remove_channel(&mut channels, channel_id);
        // And with it whatever a game server had told us about who could hear
        // whom in it: the ids will be handed to different people. (The channel
        // is empty — that is checked above — so there are no members' own
        // requests left to forget.)
        self.routing.clear_channel(channel_id, []);

        Ok(groups)
    }

    /// Takes `channel_id` out of `channels`, with every share (and camera) still in it: of a
    /// sharer moved out before that move's cleanup ran, or of one who came in while it was
    /// being emptied.
    /// Each ends as a stop ends it, but for the room's own messages, since everyone who
    /// could see the channel is told it is gone: its edges let it go (`end_share`), its fan
    /// goes, its sharer may share again, and a viewer still watching it is told it stopped.
    /// Every path that removes a channel comes here, under the `channels` write lock.
    pub(crate) fn remove_channel(
        &self,
        channels: &mut HashMap<ChannelId, Channel>,
        channel_id: ChannelId,
    ) {
        let Some(gone) = channels.remove(&channel_id) else {
            return;
        };
        for share in gone.screen_shares.values() {
            let sharer = share.sharer_user_id;
            self.share_fans
                .remove_if(&sharer, |_, fan| fan.channel_id == channel_id);
            end_share(self, share);
            if let Some(mut session) = self.sessions.get_mut(&share.sharer_session_id) {
                if !shares_anywhere(channels, sharer) {
                    session.is_screen_sharing = false;
                }
            }
            for viewer in &share.viewers {
                if let Some(mut session) = self.sessions.get_mut(viewer) {
                    if session.watching_screenshare == Some(sharer) {
                        session.watching_screenshare = None;
                        let _ = voipc_relay_control::send_msg(
                            &session.control_tx,
                            &ServerMessage::StoppedWatchingScreenShare {
                                reason: "sharer_left".into(),
                            },
                        );
                    }
                }
            }
        }
        // Its cameras end as a stop ends them; their senders and viewers are told the channel
        // is gone, as for a share
        for (&sender, camera) in &gone.cameras {
            self.camera_fans
                .remove_if(&sender, |_, fan| fan.channel_id == channel_id);
            self.camera_ended(sender, camera);
        }
        // A text channel's group goes with it, retired as a moved one is and followed by
        // nobody: a delete takes its followers out in bulk (layout's, with no word to the
        // group), a purged conversation's rows must not be written back, and an `r:` id
        // comes back with the channel id. Its name for the group and its gate go with it: an
        // id made again starts open. So does a voice room's
        if self.gk.on {
            let id = match gone.info.text {
                true => self.gk_id(&gone),
                false => self.gk.room_id(channel_id),
            };
            self.gk.on_channel_gone(channel_id, &id);
        }
    }

    /// Change a channel's password (creator or admin). Returns the updated
    /// info, or `None` when the password is the one the channel already had —
    /// see `OptionsChanged` for why a change that did not happen must not be
    /// announced to every session on the server.
    pub async fn set_channel_password(
        &self,
        channel_id: ChannelId,
        user_id: UserId,
        password: Option<String>,
        overrides: bool,
    ) -> anyhow::Result<Option<ChannelInfo>> {
        if channel_id == 0 {
            anyhow::bail!("cannot modify the General channel");
        }

        // A channel from channels.json is checked against a hash
        // (`check_admission`), so that is what it keeps here too: stored as
        // typed, the right password never matched and nobody got in
        // (1.0 audit H1-05). Hashed before the lock: Argon2 takes a while.
        let persistent = self
            .channels
            .read()
            .await
            .get(&channel_id)
            .is_some_and(|c| c.persistent);
        let password = match password {
            Some(p) if persistent => {
                let _turn = self
                    .password_turn(user_id)
                    .await
                    .ok_or_else(|| anyhow::anyhow!("you are not connected"))?;
                Some(
                    tokio::task::spawn_blocking(move || crate::channels::hash_password(&p))
                        .await??,
                )
            }
            p => p,
        };

        let mut channels = self.channels.write().await;
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        if !overrides && channel.info.created_by != Some(user_id) {
            anyhow::bail!("only the channel creator can change the password");
        }
        if channel.persistent != persistent {
            anyhow::bail!("the channel changed meanwhile, try again");
        }
        if channel.password.as_ref().map(|p| p.as_str()) == password.as_deref() {
            return Ok(None);
        }
        channel.info.has_password = password.is_some();
        channel.password = password.map(Zeroizing::new);

        Ok(Some(channel.info.clone()))
    }

    /// Change a channel's proximity mode (creator or admin — persistent
    /// channels have no creator, so those are admin-only, exactly as their
    /// password is). Returns the updated info, or `None` when it is the mode
    /// the channel was already in.
    pub async fn set_channel_proximity(
        &self,
        channel_id: ChannelId,
        user_id: UserId,
        proximity: ProximityMode,
        overrides: bool,
    ) -> anyhow::Result<Option<ChannelInfo>> {
        if channel_id == 0 {
            anyhow::bail!("cannot modify the General channel");
        }
        if proximity != ProximityMode::Off && !self.settings.proximity_enabled {
            anyhow::bail!("proximity chat is disabled on this server");
        }

        let mut channels = self.channels.write().await;
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        if !overrides && channel.info.created_by != Some(user_id) {
            anyhow::bail!("only the channel creator can change the proximity mode");
        }
        if channel.info.text {
            anyhow::bail!("a text channel carries no voice to place");
        }

        if channel.info.proximity == proximity {
            return Ok(None);
        }
        channel.info.proximity = proximity;

        Ok(Some(channel.info.clone()))
    }

    /// Change the other channel options (creator or admin — persistent
    /// channels have no creator, so those are admin-only, exactly as their
    /// password is). `None` leaves an option alone. Returns the updated info
    /// and what actually moved.
    pub async fn set_channel_options(
        &self,
        channel_id: ChannelId,
        user_id: UserId,
        request: ChannelOptions,
        overrides: bool,
    ) -> anyhow::Result<(ChannelInfo, OptionsChanged)> {
        let ChannelOptions {
            hidden,
            anonymous,
            screen_share,
            hide_members,
            routed,
            message_ttl_secs,
            announce,
            slow_mode_secs,
            nsfw,
            cameras,
        } = request;
        if channel_id == 0 {
            anyhow::bail!("cannot modify the General channel");
        }

        let mut channels = self.channels.write().await;
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        if !overrides && channel.info.created_by != Some(user_id) {
            anyhow::bail!("only the channel creator can change the channel options");
        }
        let group_was = self.gk_id(channel);

        // A text channel carries no voice, so the options about voice do not
        // apply there — and turning screen share "on" in one would advertise
        // something the share path refuses anyway.
        let voice = !channel.info.text;

        // Everything that can be refused is refused before anything changes:
        // a request that fails halfway would leave the channel with part of
        // it applied and nobody told, because the error is all that is sent.
        if anonymous == Some(true) && !voice {
            // Same reason as at creation: a text channel's members are in other
            // channels at the same time, where the same ids carry real names.
            anyhow::bail!("a text channel cannot be anonymous");
        }
        if announce == Some(true) && voice {
            anyhow::bail!("only a text channel can be an announcement channel");
        }
        if slow_mode_secs.is_some_and(|v| v > MAX_SLOW_MODE_SECS) {
            anyhow::bail!("slow mode can be at most 6 hours");
        }

        let mut changed = OptionsChanged::default();

        if let Some(v) = hidden {
            changed.any |= channel.info.hidden != v;
            channel.info.hidden = v;
        }
        if let Some(v) = screen_share.filter(|_| voice) {
            changed.any |= channel.info.screen_share != v;
            channel.info.screen_share = v;
        }
        // A text channel carries no camera, as no share
        if let Some(v) = cameras.filter(|_| voice) {
            changed.any |= channel.info.cameras != v;
            channel.info.cameras = v;
        }
        if let Some(v) = hide_members {
            changed.any |= channel.info.hide_members != v;
            channel.info.hide_members = v;
        }
        if let Some(v) = routed.filter(|_| voice) {
            changed.any |= channel.info.routed != v;
            channel.info.routed = v;
            // Unconditional, even when the flag was already off: this is the
            // switch people reach for when a table has gone wrong, and it has
            // to mean "forget all of it" every time it is used.
            if !v {
                // Switching it off hands everybody back at once: whatever any
                // client asked for, and whatever a game server had us
                // enforcing, is forgotten rather than left half-applied.
                let members: Vec<UserId> = channel.members.iter().copied().collect();
                self.clear_routing(channel_id, members);
            }
        }
        if let Some(v) = message_ttl_secs {
            // Bounded like the timer inside a message is, and for the same
            // reason: this number decides when somebody's chat is deleted, and
            // a channel advertising a year is advertising "never" in a way that
            // reads like a setting.
            let v = v.min(voipc_crypto::MAX_MESSAGE_TTL_SECS);
            changed.any |= channel.info.message_ttl_secs != v;
            channel.info.message_ttl_secs = v;
        }
        if let Some(v) = announce {
            changed.any |= channel.info.announce != v;
            channel.info.announce = v;
        }
        if let Some(v) = slow_mode_secs {
            changed.any |= channel.info.slow_mode_secs != v;
            channel.info.slow_mode_secs = v;
        }
        if let Some(v) = nsfw {
            changed.any |= channel.info.nsfw != v;
            channel.info.nsfw = v;
        }
        if let Some(v) = anonymous {
            if v != channel.info.anonymous {
                changed.any = true;
                changed.anonymity = true;
                channel.info.anonymous = v;
                // Everyone here needs the names the channel now goes by: fresh
                // pseudonyms when switching on, the real names when switching off.
                channel.pseudonyms.clear();
                if v {
                    let members: Vec<UserId> = channel.members.iter().copied().collect();
                    for uid in members {
                        let name = mint_pseudonym(&channel.pseudonyms);
                        channel.pseudonyms.insert(uid, name);
                    }
                }
                // A voice room's seats are named anew (open choice 11)
                if !channel.info.text {
                    self.gk.on_room_anonymous(channel_id, v);
                }
            }
        }
        // ponytail: a log switched off this way keeps its stored members and
        // entries until they expire; clients just stop writing to it.
        channel.refresh_log();
        self.gk_moved(channel, &group_was);

        Ok((channel.info.clone(), changed))
    }

    /// Store a delete timer handle for a channel (replaces any existing one).
    pub async fn set_channel_delete_timer(
        &self,
        channel_id: ChannelId,
        handle: tokio::task::JoinHandle<()>,
    ) {
        let mut channels = self.channels.write().await;
        match channels.get_mut(&channel_id) {
            Some(channel) => {
                if let Some(old) = channel.delete_timer.take() {
                    old.abort();
                }
                channel.delete_timer = Some(handle);
            }
            // The channel went away while we were spawning the timer for it.
            // Dropping a JoinHandle does not stop the task, so without this
            // the timer sleeps out the whole empty-channel timeout before
            // waking to delete something that is already gone.
            None => handle.abort(),
        }
    }
}

/// A channel/room on the server.
pub struct Channel {
    pub info: ChannelInfo,
    /// Set of user_ids currently in this channel.
    pub members: HashSet<UserId>,
    /// Channel password (None = no password required). Zeroized on drop.
    pub password: Option<Zeroizing<String>>,
    /// Handle to the auto-delete timer task (cancelled when a user joins).
    pub delete_timer: Option<tokio::task::JoinHandle<()>>,
    /// Users who have been invited (bypass password on join).
    pub invited_users: HashSet<UserId>,
    /// An invite sent by someone other than the creator, who hears its answer
    /// (`add_invite`): invited -> who asked.
    pub summons: HashMap<UserId, UserId>,
    /// Active screen shares: sharer_user_id -> ScreenShareSession.
    pub screen_shares: HashMap<UserId, ScreenShareSession>,
    /// The cameras on here (protocol 28, `camera`): sender -> its camera.
    pub cameras: HashMap<UserId, super::camera::CameraSession>,
    /// Whether this channel was loaded from channels.json and cannot be auto-deleted.
    pub persistent: bool,
    /// The name each member is known by here while the channel is anonymous.
    /// Assigned on join, dropped on leave; admins are told the real names.
    pub pseudonyms: HashMap<UserId, String>,
    /// The stored-message log this channel would keep (`ChannelEntry::log_conv`):
    /// persistent channels on a relay with accounts and storage, else empty.
    pub log_conv: String,
    /// Who may see, join and speak here (`gates`).
    pub gate: ChannelGate,
    /// What the gate of a persistent channel is kept under in the database
    /// (`ChannelEntry::log_conv`); empty for the temporary ones people make.
    pub gate_key: String,
    /// Made in the app (`crate::layout`): a row of `voipc_channels`, not of the file.
    pub kept: bool,
    /// Who follows it on the live path, if it is a text channel.
    pub follow: Follow,
}

impl Channel {
    /// Whether a list of groups keeps people out.
    pub fn gated(&self) -> bool {
        !self.gate.groups.is_empty()
    }

    /// Where a device asks who is here, so a person's going is pushed to it: a gate, or one
    /// joined by hand. Elsewhere anyone online may read anyway.
    pub fn tells_who_left(&self) -> bool {
        self.info.text && (self.gated() || !self.info.auto_join || self.password.is_some())
    }

    /// A `TextJoined` row, for a follower who listens only or not.
    pub fn seat_row(&self, listen_only: bool) -> (ChannelId, bool, bool, u64) {
        (
            self.info.channel_id,
            listen_only,
            self.gated(),
            self.follow.last_post_ms.load(Ordering::Relaxed),
        )
    }

    /// A persistent channel, as an entry says. `logs`: this relay keeps messages.
    pub fn from_entry(
        entry: &ChannelEntry,
        channel_id: ChannelId,
        logs: bool,
        proximity_enabled: bool,
    ) -> Channel {
        // A server with proximity chat switched off serves every channel
        // as `off`, so clients never see a mode they may not use.
        let proximity = if proximity_enabled {
            entry.proximity
        } else {
            if entry.proximity != ProximityMode::Off {
                warn!(
                    channel = %entry.name,
                    "proximity chat is disabled on this server; channel served as off"
                );
            }
            ProximityMode::Off
        };
        let mut channel = Channel {
            info: ChannelInfo {
                channel_id,
                name: entry.name.clone(),
                description: entry.description.clone(),
                max_users: entry.max_users,
                has_password: entry.password_hash.is_some(),
                // A text channel has no voice, so no mode to serve.
                proximity: if entry.text {
                    ProximityMode::Off
                } else {
                    proximity
                },
                routed: entry.routed,
                hidden: entry.hidden,
                anonymous: entry.anonymous,
                screen_share: entry.screen_share && !entry.text,
                cameras: entry.cameras && !entry.text,
                hide_members: entry.hide_members,
                text: entry.text,
                auto_join: entry.auto_join,
                message_ttl_secs: entry.message_ttl_secs,
                announce: entry.announce && entry.text,
                slow_mode_secs: entry.slow_mode_secs.min(MAX_SLOW_MODE_SECS),
                nsfw: entry.nsfw,
                ..Default::default()
            },
            members: HashSet::new(),
            password: entry.password_hash.clone().map(Zeroizing::new),
            delete_timer: None,
            invited_users: HashSet::new(),
            summons: HashMap::new(),
            screen_shares: HashMap::new(),
            cameras: HashMap::new(),
            persistent: true,
            pseudonyms: HashMap::new(),
            log_conv: if logs {
                entry.log_conv()
            } else {
                String::new()
            },
            gate: ChannelGate::default(),
            gate_key: entry.log_conv(),
            kept: false,
            follow: Follow::default(),
        };
        channel.refresh_log();
        channel
    }

    /// The entry a channel made in the app is kept as, its options as they are now.
    pub fn to_entry(&self) -> ChannelEntry {
        let i = &self.info;
        ChannelEntry {
            name: i.name.clone(),
            description: i.description.clone(),
            password_hash: self.password.as_ref().map(|p| p.to_string()),
            max_users: i.max_users,
            proximity: i.proximity,
            hidden: i.hidden,
            anonymous: i.anonymous,
            screen_share: i.screen_share,
            cameras: i.cameras,
            hide_members: i.hide_members,
            routed: i.routed,
            text: i.text,
            auto_join: i.auto_join,
            message_ttl_secs: i.message_ttl_secs,
            announce: i.announce,
            slow_mode_secs: i.slow_mode_secs,
            nsfw: i.nsfw,
            uid: self.gate_key.strip_prefix("c:").map(String::from),
            ..ChannelEntry::default()
        }
    }

    /// An invite of `user_id` is over, used or not. Whether there was one.
    pub(super) fn end_invite(&mut self, user_id: UserId) -> bool {
        self.summons.remove(&user_id);
        self.invited_users.remove(&user_id)
    }

    /// Who hears the answer to an invite of `user_id`.
    pub fn inviter_of(&self, user_id: UserId) -> Option<UserId> {
        self.summons.get(&user_id).copied().or(self.info.created_by)
    }

    /// Offers the log in `info.log` unless an option rules it out: in an
    /// anonymous channel, or one hiding its members, a log would show who is
    /// there (its members wrap keys to each other by account).
    pub fn refresh_log(&mut self) {
        self.info.log = if self.info.anonymous || self.info.hide_members {
            String::new()
        } else {
            self.log_conv.clone()
        };
    }
}

/// What a `set_channel_options` call actually moved. Both answers exist to
/// stop the caller paying for a change that did not happen: a client is free
/// to re-send the options a channel already has, and every one of those
/// announces itself to every session on the server, while an `anonymous` that
/// did not flip would additionally rebuild one roster per member.
#[derive(Debug, Default)]
pub struct OptionsChanged {
    /// Any option now holds a different value than it did.
    pub any: bool,
    /// `anonymous` in particular flipped, so the names the members go by here
    /// have all changed and their clients are holding the old ones.
    pub anonymity: bool,
}

/// How long `last` (a member's previous post) still holds them back in a
/// channel with `secs` of slow mode, in whole seconds rounded up; `None` when
/// they may post now.
///
/// Half a second of grace: the client counts the wait from when it sent, we
/// count it from when the previous post arrived, and the two posts need not
/// cross the network equally fast. Without it a client that waits exactly as
/// long as it was told is refused now and then.
pub fn slow_mode_wait(last: Option<Instant>, now: Instant, secs: u32) -> Option<u64> {
    if secs == 0 {
        return None;
    }
    let elapsed = now.saturating_duration_since(last?) + std::time::Duration::from_millis(500);
    let need = std::time::Duration::from_secs(secs.into());
    (elapsed < need).then(|| (need - elapsed).as_secs_f64().ceil().max(1.0) as u64)
}
