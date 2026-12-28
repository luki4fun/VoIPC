//! Being in channels: joining and leaving voice, following text channels, and the rosters
//! and channel lists that tell everyone who is where.

use super::*;
use voipc_protocol::types::ChannelId;
use voipc_protocol::types::UserId;

/// What channels may fill one list's frame, less what goes around them.
pub(super) const CHANNELS_FRAME_BYTES: usize = 60 * 1024;

/// Handle a channel join request.
pub(super) async fn handle_join_channel(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    password: Option<&str>,
    tx: &ControlTx,
) -> Result<()> {
    // Rate-limit password attempts to prevent brute force
    if password.is_some() {
        let allowed = state.spend(session_id, |s| &mut s.password_attempt_rate);
        if !allowed {
            channel_error(tx, "too many password attempts, slow down").await;
            return Ok(());
        }
    }

    // Either kind of join announces itself to every session on the server —
    // a voice one twice, being a leave and a join — so both draw on the same
    // budget. See `join_rate`.
    let allowed = state.spend(session_id, |s| &mut s.join_rate);
    if !allowed {
        channel_error(tx, "joining and leaving too fast, slow down").await;
        return Ok(());
    }

    // A password for a channel from channels.json is checked against its hash
    // here, before the channel lock (Argon2 is slow)
    let checked = state
        .channel_password_attempt(channel_id, user_id, password)
        .await;
    let password = checked.as_deref().map(|p| p.as_str());

    // A text channel is a subscription, not a move: the user keeps the voice
    // channel they stand in, and every other text channel they are in. It
    // needs no separate validation pass either — there is no current channel to
    // protect, and `join_text_channel` checks the password, the capacity and
    // the per-user subscription cap itself, after the membership check that
    // makes a repeated join a no-op.
    if state.is_text_channel(channel_id).await {
        match state.join_text_channel(user_id, channel_id, password).await {
            // Nobody is told and no roster comes: the admission was this, and following it
            // is one more frame's work
            Ok(_) => {
                state
                    .follow_text_channels(user_id, &[channel_id], &[], tx)
                    .await;
            }
            Err(e) => {
                channel_error(tx, e.to_string()).await;
            }
        }
        return Ok(());
    }

    // A join of the voice room they stand in is no move: nobody leaves, nobody is told, and
    // the room's group key keeps their seat. The roster goes again, since an app takes it as
    // the room's word (its way back to a call it held on another server). Leaving first, as
    // any other join does, exited the seat of someone who never left (1.18.0-rc.2).
    if channel_id != 0 && state.stands_in(user_id, session_id, channel_id).await {
        let users = state.users_in_channel_for(channel_id, session_id).await;
        send_roster(tx, channel_id, users, user_list);
        tell_listen_only(state, session_id, channel_id, tx);
        camera::tell_cameras_on(state, channel_id, tx).await;
        return Ok(());
    }

    // Validate the join BEFORE leaving the current channel.
    // This way, if the password is wrong or the channel is full,
    // the user stays where they are instead of being dumped into General.
    if let Err(e) = state.validate_join(channel_id, password, user_id).await {
        channel_error(tx, e.to_string()).await;
        return Ok(());
    }

    // Capture the old channel BEFORE leaving so we can clean up screenshare state
    let old_channel_id = state
        .sessions
        .get(&session_id)
        .map(|s| s.channel_id)
        .unwrap_or(0);

    // Clean up screenshare and camera state from the old channel before leaving
    if old_channel_id != channel_id && old_channel_id != 0 {
        cleanup_and_notify_screen_shares(state, user_id, session_id, old_channel_id).await;
        cleanup_and_notify_cameras(state, user_id).await;
    }

    // Now leave the current channel
    if let Some((left_channel_id, remaining_count)) =
        state.leave_current_channel(user_id, session_id).await
    {
        crate::files::left_channel(state, session_id, left_channel_id);
        broadcast_user_left(state, user_id, left_channel_id, Some(user_id)).await;

        if remaining_count == 0 && left_channel_id != 0 {
            start_channel_delete_timer(state, left_channel_id).await;
        }
    }

    // Join the new channel (should succeed since we validated above)
    if let Err(e) = state
        .join_channel(user_id, session_id, channel_id, password)
        .await
    {
        warn!(user_id, "join failed after validation: {}", e);
        back_in_general(state, user_id, session_id, &e.to_string(), tx).await;
        return Ok(());
    }

    // Send user list for the new channel to the joining user: the lobby's, only their own
    // row since 25 (its people come a page at a time)
    let users = if channel_id == 0 {
        vec![user_info_for(state, user_id, session_id, 0)]
    } else {
        state.users_in_channel_for(channel_id, session_id).await
    };
    send_roster(tx, channel_id, users, user_list);
    tell_listen_only(state, session_id, channel_id, tx);
    camera::tell_cameras_on(state, channel_id, tx).await;

    // Media keys are generated by clients and exchanged over pairwise Signal
    // sessions (DistributeMediaKey) — the server never sees them.

    // Build user info for the join notification
    let user_info = user_info_for(state, user_id, session_id, channel_id);

    broadcast_user_joined(state, user_info).await;

    Ok(())
}

/// Someone who had left their room for another, which refused them after all (its last seat went
/// meanwhile, or it was closed): they stand in General now, are told `why`, and everyone else
/// sees them there.
pub(super) async fn back_in_general(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    why: &str,
    tx: &ControlTx,
) {
    let _ = state.join_channel(user_id, session_id, 0, None).await;
    let me = user_info_for(state, user_id, session_id, 0);
    send_roster(tx, 0, vec![me.clone()], user_list);
    channel_error(tx, why).await;
    broadcast_user_joined(state, me).await;
}

pub(super) fn user_list(channel_id: ChannelId, users: Vec<UserInfo>) -> ServerMessage {
    ServerMessage::UserList { channel_id, users }
}

/// A roster to one person: what a frame holds, in id order, as `first`, and any more behind
/// it as `ChannelPage`s. Past some 800 rows the old way was no list at all.
pub(super) fn send_roster(
    tx: &ControlTx,
    channel_id: ChannelId,
    mut users: Vec<UserInfo>,
    first: fn(ChannelId, Vec<UserInfo>) -> ServerMessage,
) {
    users.sort_unstable_by_key(|u| u.user_id);
    let total = users.len() as u32;
    let (head, mut rest) = crate::state::cut_rows(users);
    let _ = send_msg(tx, &first(channel_id, head));
    while !rest.is_empty() {
        let (rows, more) = crate::state::cut_rows(rest);
        let next = if more.is_empty() {
            0
        } else {
            rows.last().map_or(0, |u| u.user_id)
        };
        let _ = send_msg(
            tx,
            &ServerMessage::ChannelPage {
                channel_id,
                ids: Vec::new(),
                rows,
                next,
                total,
            },
        );
        rest = more;
    }
}

/// The channel list: in one `ChannelList` while it fits, and past that all of it as
/// `ChannelListMore`, so a `ChannelList` is always the whole list.
pub(crate) fn send_channel_list(tx: &ControlTx, channels: Vec<ChannelInfo>) {
    let whole = ServerMessage::ChannelList { channels };
    if let Ok(data) = encode_server_msg(&whole) {
        let _ = tx.try_send(data.into());
        return;
    }
    let ServerMessage::ChannelList { channels } = whole else {
        return;
    };
    let mut frames: Vec<Vec<ChannelInfo>> = vec![Vec::new()];
    let mut bytes = 0;
    for channel in channels {
        let cost = postcard::to_allocvec(&channel).map_or(0, |b| b.len());
        if bytes + cost > CHANNELS_FRAME_BYTES {
            frames.push(Vec::new());
            bytes = 0;
        }
        bytes += cost;
        if let Some(frame) = frames.last_mut() {
            frame.push(channel);
        }
    }
    let last = frames.len() - 1;
    for (i, channels) in frames.into_iter().enumerate() {
        let msg = ServerMessage::ChannelListMore {
            channels,
            more: i < last,
        };
        let _ = send_msg(tx, &msg);
    }
}

/// A join into a channel where its gate lets them only listen says so: the
/// relay drops what they say there, and that must never be silent.
pub(super) fn tell_listen_only(
    state: &ServerState,
    session_id: SessionId,
    channel_id: ChannelId,
    tx: &ControlTx,
) {
    let listen = state
        .sessions
        .get(&session_id)
        .is_some_and(|s| s.listen_only.contains(&channel_id));
    if listen {
        let _ = send_msg(
            tx,
            &ServerMessage::ListenOnly {
                channel_id,
                on: true,
            },
        );
    }
}

/// The joiner, as the join notification describes them. `channel_id` is the
/// channel they joined — the voice room they moved into, or the text channel
/// they subscribed to.
pub(crate) fn user_info_for(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
) -> UserInfo {
    // Everything off the one guard: `state.is_admin` would take the same shard
    // again while this one is still held, which is the re-entry the invite
    // handler documents working around.
    let session = state.sessions.get(&session_id);
    UserInfo {
        user_id,
        username: session
            .as_ref()
            .map(|s| s.username.clone())
            .unwrap_or_default(),
        channel_id,
        is_muted: session.as_ref().map(|s| s.is_muted).unwrap_or(false),
        is_deafened: session.as_ref().map(|s| s.is_deafened).unwrap_or(false),
        is_screen_sharing: false,
        is_admin: session.as_ref().is_some_and(|s| s.is_admin),
        shares_history: session.as_ref().is_some_and(|s| s.shares_history),
        account: session
            .as_ref()
            .and_then(|s| s.account.as_ref().map(|a| a.user.id.0)),
        is_moderator: session
            .as_ref()
            .is_some_and(|s| s.powers.has(Powers::CHANNELS)),
        badges: session
            .as_ref()
            .map(|s| s.badges_with(s.account_id()))
            .unwrap_or_default(),
    }
}

/// Unsubscribe from a text channel.
///
/// The `UserLeft` goes to everyone including the leaver: it is what tells
/// their own client the subscription is gone, and everyone else's that the
/// member list shrank.
pub(super) async fn handle_leave_text_channel(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    channel_id: ChannelId,
    tx: &ControlTx,
) -> Result<()> {
    // Same budget as the join, and for the same reason: leaving is also a
    // broadcast to every session plus a write of the channel map, and a
    // subscription can be dropped and retaken as fast as a client likes.
    let allowed = state.spend(session_id, |s| &mut s.join_rate);
    if !allowed {
        channel_error(tx, "joining and leaving too fast, slow down").await;
        return Ok(());
    }
    match state.leave_text_channel(user_id, channel_id).await {
        Some(remaining) => {
            // Out of its log too: what is written there from now on is not
            // for them (1.0, D10)
            crate::accounts::out_of_log(state, channel_id, session_id).await;
            crate::files::left_channel(state, session_id, channel_id);
            let _ = send_msg(
                tx,
                &ServerMessage::UserLeft {
                    user_id,
                    channel_id,
                },
            );
            member_gone(state, channel_id, user_id).await;
            if remaining == 0 {
                start_channel_delete_timer(state, channel_id).await;
            }
        }
        None => {
            channel_error(tx, "not a text channel you are in").await;
        }
    }
    Ok(())
}

/// `user_id` is out of a channel where a device asks who is here: it answers them nothing
/// from now on, whatever its last list says. To its followers, and only where a list exists
/// to go stale: in an open channel anyone online may read anyway.
pub(super) async fn member_gone(state: &ServerState, channel_id: ChannelId, user_id: UserId) {
    let txs: Vec<ControlTx> = {
        let channels = state.channels.read().await;
        let Some(channel) = channels.get(&channel_id).filter(|c| c.tells_who_left()) else {
            return;
        };
        let followers = channel.follow.joined.keys();
        followers
            .chain(channel.follow.quiet.keys())
            .filter_map(|uid| Some(state.sessions.get(uid)?.control_tx.clone()))
            .collect()
    };
    let msg = ServerMessage::MemberGone {
        channel_id,
        user_id,
    };
    if let Ok(data) = encode_server_msg(&msg).map(bytes::Bytes::from) {
        for tx in txs {
            let _ = tx.try_send(data.clone());
        }
    }
}

/// Announce a join to everyone but the joiner, each recipient getting the
/// name they may see. `user.username` carries the real name.
///
/// This goes to every session, not just the channel's, because it doubles as
/// the user-count update — so a recipient who is not in the channel gets no
/// name at all. Otherwise moving between an anonymous channel and an ordinary
/// one would hand outsiders both names for the same id, and the members left
/// behind would learn who the pseudonym had been.
pub(super) async fn broadcast_user_joined(state: &Arc<ServerState>, user: UserInfo) {
    broadcast_user(state, user, false).await;
}

/// A member's badges or privileges changed (`UserUpdated`): told, under the
/// join's rules, to the people whose roster shows them.
pub(crate) async fn broadcast_user_updated(state: &Arc<ServerState>, user: UserInfo) {
    broadcast_user(state, user, true).await;
}

pub(super) async fn broadcast_user(state: &Arc<ServerState>, user: UserInfo, updated: bool) {
    let (real, alias) = state.names_of_in(user.channel_id, user.user_id).await;
    let roster = roster_audience(state, user.channel_id).await;
    // What a recipient is told turns on three things only (told the name, an admin, may be
    // told who): one frame for each, shared, where this encoded one for every session
    let mut frames: [Option<bytes::Bytes>; 8] = Default::default();
    let mut tell = |session: &crate::state::UserSession| {
        if session.user_id == user.user_id || !crate::gates::passes(session, &roster.gate) {
            return;
        }
        // Two different questions. The name goes to the channel's own people
        // only, always has, and that is what keeps a move between an anonymous
        // channel and an ordinary one from handing outsiders both names for
        // one person. The *id* is the narrower rule below: a channel that
        // hides its members hides them here too.
        //
        // A public room is told by name to everyone inside its gate: anyone may ask its
        // list, and every app would, so a blank protected nothing and each join cost an
        // ask. A bare id in `KeysOwed` leans on this.
        let told_name = roster.knows_them(session.user_id) || roster.public;
        if updated && !(told_name || session.is_admin) {
            return;
        }
        let may_name = roster.may_name(session.user_id, user.user_id) || session.is_admin;
        let class =
            told_name as usize | (session.is_admin as usize) << 1 | (may_name as usize) << 2;
        if frames[class].is_none() {
            let username = if told_name || session.is_admin {
                crate::state::pick_name(&real, &alias, session.is_admin)
            } else {
                // The client only renders this for its own channel anyway
                String::new()
            };
            let account = crate::state::account_shown(
                user.account,
                told_name && alias.is_none(),
                session.is_admin,
            );
            let mut info = UserInfo {
                username,
                user_id: roster.tell(may_name, user.user_id),
                account,
                // Where the account is withheld, so are the badges that would name it
                badges: if account.is_some() {
                    user.badges.clone()
                } else {
                    Vec::new()
                },
                ..user.clone()
            };
            // Under a pseudonym, no role or switch of the person behind it (G1)
            if alias.is_some() && !session.is_admin {
                crate::state::masked(&mut info);
            }
            // Nor of someone whose id is kept back: an admin's mark on a nameless row, or a
            // moderator's, says who it is where there are few
            if !may_name {
                crate::state::masked(&mut info);
                crate::state::masked_flags(&mut info);
            }
            let msg = if updated {
                ServerMessage::UserUpdated { user: info }
            } else {
                ServerMessage::UserJoined { user: info }
            };
            let Ok(data) = encode_server_msg(&msg)
                .inspect_err(|e| warn!("refusing to send a message that cannot be framed: {e}"))
            else {
                return;
            };
            frames[class] = Some(data.into());
        }
        if let Some(frame) = &frames[class] {
            let _ = session.control_tx.try_send(frame.clone());
        }
    };
    for_lobby_or_all(state, user.channel_id, |s| tell(s)).await;
}

/// Tell every session that somebody left a channel, under the same rule as
/// the join above: an outsider gets the count and nothing else.
///
/// `exclude` is for the leaver themselves, where something better is already
/// on its way to them (a `UserList` for the room they moved into, or the end
/// of their connection). Leaving a *text* channel passes `None`: that
/// broadcast is what drops the subscription on their own side.
pub(super) async fn broadcast_user_left(
    state: &Arc<ServerState>,
    user_id: UserId,
    channel_id: ChannelId,
    exclude: Option<UserId>,
) {
    let roster = roster_audience(state, channel_id).await;
    // Named or not: one frame each, shared
    let frame = |may_name: bool| {
        encode_server_msg(&ServerMessage::UserLeft {
            user_id: roster.tell(may_name, user_id),
            channel_id,
        })
        .map(bytes::Bytes::from)
    };
    let (Ok(named), Ok(unnamed)) = (frame(true), frame(false)) else {
        return;
    };
    for_lobby_or_all(state, channel_id, |session| {
        if Some(session.user_id) == exclude {
            return;
        }
        // Outside a gate, not even the count: the channel is not there
        if session.user_id != user_id && !crate::gates::passes(session, &roster.gate) {
            return;
        }
        let may_name = roster.may_name(session.user_id, user_id) || session.is_admin;
        let _ = session
            .control_tx
            .try_send(if may_name { &named } else { &unnamed }.clone());
    })
    .await;
}

/// Each session a join, leave or change in `channel_id` is told to: everyone, but for the
/// lobby only its watchers while it is small (`lobby::hearers`); `ChannelCounts` tells the
/// rest how many.
pub(super) async fn for_lobby_or_all(
    state: &ServerState,
    channel_id: ChannelId,
    mut tell: impl FnMut(&crate::state::UserSession),
) {
    if channel_id == 0 {
        for uid in crate::lobby::hearers(state).await {
            if let Some(session) = state.sessions.get(&uid) {
                tell(&session);
            }
        }
    } else {
        for entry in state.sessions.iter() {
            tell(entry.value());
        }
    }
}

/// Who may learn *who* is in a channel, as opposed to how many.
///
/// `is_channel_public_or_member` is that rule and the roster query has always
/// honoured it. The join and leave broadcasts did not: they go to every
/// session, because they double as the user-count update, and they carried the
/// user id even where the name was blanked. One `#general` everybody is in
/// maps every id to a name, so a client that kept the ids could rebuild
/// exactly the roster a `hide_members` or password channel withholds. An
/// outsider now gets the count and nothing else.
pub(super) struct RosterAudience {
    members: std::collections::HashSet<UserId>,
    private: bool,
    /// A room whose list anyone inside its gate may ask for.
    public: bool,
    /// The groups that see the channel at all (`ChannelGate::groups`).
    gate: Vec<String>,
}

impl RosterAudience {
    /// Whether this recipient is one of the channel's own people, who may be
    /// told the name. Membership rather than `session.channel_id`: for a text
    /// channel those people are its subscribers, who are all standing in voice
    /// channels of their own.
    fn knows_them(&self, recipient: UserId) -> bool {
        self.members.contains(&recipient)
    }

    /// Whether this recipient may be told *which person* it is. Everyone
    /// learns of a join or leave, because the same message is the member
    /// count — but in a channel that keeps its roster to itself, an outsider
    /// learns only that the count moved. You always learn about yourself:
    /// leaving is a thing your own client has to act on.
    fn may_name(&self, recipient: UserId, subject: UserId) -> bool {
        recipient == subject || self.knows_them(recipient) || !self.private
    }

    /// The id to put on the wire: nobody, for a recipient who may not be told
    /// (user ids start at 1).
    fn tell(&self, may_name: bool, user_id: UserId) -> UserId {
        if may_name {
            user_id
        } else {
            0
        }
    }
}

pub(super) async fn roster_audience(state: &ServerState, channel_id: ChannelId) -> RosterAudience {
    // The lobby: open, ungated, and everyone in it. Its members are not copied: told only to
    // its watchers, each of whom may be named, and a copy of everyone online each join was
    // the biggest cost of a join on a big relay
    if channel_id == 0 {
        return RosterAudience {
            members: Default::default(),
            private: false,
            public: true,
            gate: Vec::new(),
        };
    }
    let channels = state.channels.read().await;
    match channels.get(&channel_id) {
        Some(channel) => RosterAudience {
            members: channel.members.clone(),
            // An anonymous room's outsiders learn the count, never who: the id they would be
            // told is the one every other roster shows with the name (G1)
            private: channel.info.hide_members
                || channel.password.is_some()
                || channel.info.anonymous,
            public: !channel.info.text
                && !channel.info.anonymous
                && !channel.info.hide_members
                && channel.password.is_none(),
            gate: channel.gate.groups.clone(),
        },
        None => RosterAudience {
            members: Default::default(),
            private: false,
            public: false,
            gate: Vec::new(),
        },
    }
}

/// Send every member of a channel the member list as they may now see it.
pub(super) async fn resend_user_list(state: &Arc<ServerState>, channel_id: ChannelId) {
    let members: Vec<SessionId> = {
        let channels = state.channels.read().await;
        let Some(channel) = channels.get(&channel_id) else {
            return;
        };
        channel
            .members
            .iter()
            .filter_map(|uid| state.sessions.contains_key(uid).then_some(*uid))
            .collect()
    };
    for sid in members {
        let users = state.users_in_channel_for(channel_id, sid).await;
        if let Some(session) = state.sessions.get(&sid) {
            send_roster(&session.control_tx, channel_id, users, user_list);
        }
    }
}

/// How often exits go out. A ban across 300 channels is then one frame per writer.
pub(crate) const EXITS_EVERY_SECS: u64 = 1;

/// How often a quiet channel's news goes out.
pub(crate) const MARKS_EVERY_SECS: u64 = 60;

/// The exits queued since the last tick, each to the writer it concerns.
pub(crate) fn send_exits(state: &ServerState) {
    let due: Vec<UserId> = state.exits_due.iter().map(|e| *e.key()).collect();
    for writer in due {
        let Some((_, channels)) = state.exits_due.remove(&writer) else {
            continue;
        };
        let Some(session) = state.sessions.get(&writer) else {
            continue;
        };
        let channels: Vec<ChannelId> = channels.into_iter().collect();
        for channels in channels.chunks(10_000) {
            let _ = send_msg(
                &session.control_tx,
                &ServerMessage::ChannelExits {
                    channels: channels.to_vec(),
                },
            );
        }
    }
}

/// Quiet channels with a post since `since`, each to whoever is quiet there, only those.
/// A push, so a mark shows nothing about when an app is in front. When this ran, for the next.
pub(crate) async fn send_marks(state: &ServerState, since: u64) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut marks: std::collections::HashMap<UserId, Vec<(ChannelId, u64)>> = Default::default();
    {
        let channels = state.channels.read().await;
        for channel in channels.values() {
            let at = channel
                .follow
                .last_post_ms
                .load(std::sync::atomic::Ordering::Relaxed);
            if at == 0 || at < since {
                continue;
            }
            for uid in channel.follow.quiet.keys() {
                marks
                    .entry(*uid)
                    .or_default()
                    .push((channel.info.channel_id, at));
            }
        }
    }
    for (uid, marks) in marks {
        if let Some(session) = state.sessions.get(&uid) {
            for marks in marks.chunks(4000) {
                let _ = send_msg(
                    &session.control_tx,
                    &ServerMessage::ChannelMarks {
                        marks: marks.to_vec(),
                    },
                );
            }
        }
    }
    now
}

/// `ClientMessage::JoinTextChannels`.
pub(super) async fn on_join_text_channels(
    cx: &Cx<'_>,
    channels: Vec<ChannelId>,
    quiet: Vec<ChannelId>,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    // A line that says which path a client's text goes by: a device pass found none
    debug!(
        user_id,
        channels = channels.len(),
        quiet = quiet.len(),
        "following text channels on the live path"
    );
    if state.spend(session_id, |s| &mut s.join_rate) {
        state
            .follow_text_channels(user_id, &channels, &quiet, tx)
            .await;
    } else {
        channel_error(tx, "joining and leaving too fast, slow down").await;
    }
    Ok(())
}

/// `ClientMessage::SetQuiet`.
pub(super) async fn on_set_quiet(cx: &Cx<'_>, channels: Vec<ChannelId>, quiet: bool) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if state.spend(session_id, |s| &mut s.join_rate) {
        state.set_quiet(user_id, &channels, quiet, tx).await;
    } else {
        channel_error(tx, "joining and leaving too fast, slow down").await;
    }
    Ok(())
}

/// `ClientMessage::RequestChannelPage`.
pub(super) async fn on_request_channel_page(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    after: UserId,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    // Silent: an honest app stays under it, and an empty page would read as nobody here
    if !state.spend(session_id, |s| &mut s.roster_rate) {
        return Ok(());
    }
    // The lobby comes by `RequestLobbyPage` since 25, sorted and never whole
    let allowed = channel_id != 0
        && (state.is_channel_public_or_member(channel_id, user_id).await
            || state.is_admin(session_id));
    if !allowed && unnamed_from_outside(state, session_id, channel_id).await {
        return Ok(());
    }
    let (ids, rows, next, total) = if allowed {
        state.channel_page(channel_id, session_id, after).await
    } else {
        (Vec::new(), Vec::new(), 0, 0)
    };
    let _ = send_msg(
        tx,
        &ServerMessage::ChannelPage {
            channel_id,
            ids,
            rows,
            next,
            total,
        },
    );
    Ok(())
}

/// Whether an outsider's question who is in `channel_id` gets no answer at all: an anonymous
/// room they see in their list. Apps up to 1.18.0 ask about one and take an empty list to say
/// that nobody is there. A room they may not know of is answered as one that does not exist.
async fn unnamed_from_outside(
    state: &ServerState,
    session_id: SessionId,
    channel_id: ChannelId,
) -> bool {
    state.is_anonymous_channel(channel_id).await && state.may_reach(session_id, channel_id).await
}

/// `ClientMessage::RequestChannelList`.
pub(super) async fn on_request_channel_list(cx: &Cx<'_>) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    let channels = state.channel_list_for(session_id).await;
    send_channel_list(tx, channels);
    crate::layout::send(state, session_id).await;
    Ok(())
}

/// `ClientMessage::RequestChannelUsers`.
pub(super) async fn on_request_channel_users(cx: &Cx<'_>, channel_id: ChannelId) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !state.spend(session_id, |s| &mut s.roster_rate) {
        return Ok(());
    }
    let allowed = channel_id != 0
        && (state.is_channel_public_or_member(channel_id, user_id).await
            || state.is_admin(session_id));
    if !allowed && unnamed_from_outside(state, session_id, channel_id).await {
        return Ok(());
    }
    let users = if allowed {
        state.users_in_channel_for(channel_id, session_id).await
    } else {
        vec![]
    };
    send_roster(tx, channel_id, users, |channel_id, users| {
        ServerMessage::ChannelUsers { channel_id, users }
    });
    Ok(())
}
