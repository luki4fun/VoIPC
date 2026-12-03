//! Following text channels: who follows where, quiet followers, the keys writers owe,
//! and the rules and stamps of a post.

use super::*;

impl ServerState {
    /// Whether this session may write in `channel_id` now, live or into the
    /// channel's stored log: a member there, the announcement rule, and slow
    /// mode, whose clock starts when the post passes. Neither rule needs to
    /// read a post: who writes where, and when, is all they are about, and
    /// the relay has always seen that much. The channel's managers are held
    /// to neither.
    pub async fn post_rules(
        &self,
        session_id: SessionId,
        user_id: UserId,
        channel_id: ChannelId,
        stamp: PostStamp,
    ) -> Result<(), String> {
        if channel_id == 0 {
            return Err("Chat is not available in the lobby".into());
        }
        // The sender names the channel (they may be in several text channels
        // at once), so membership is what decides whether they may write there.
        if !self.is_member(channel_id, user_id).await {
            return Err("you are not in that channel".into());
        }
        let rules = {
            let channels = self.channels.read().await;
            channels.get(&channel_id).map(|c| {
                (
                    c.info.announce,
                    c.info.slow_mode_secs,
                    c.info.created_by,
                    c.info.name.clone(),
                )
            })
        };
        let Some((announce, slow_mode_secs, created_by, name)) = rules else {
            return Err("you are not in that channel".into());
        };
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|s| s.listen_only.contains(&channel_id))
        {
            return Err(format!("you can only read in #{name}"));
        }
        // Before the managers' pass below, which would let them through, and
        // before slow mode's clock, which a refused post must not start
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|s| s.silence.text())
        {
            return Err(crate::restrict::TEXT_HELD.into());
        }
        if !(announce || slow_mode_secs > 0) || self.may_manage(session_id, created_by) {
            return Ok(());
        }
        if announce {
            return Err(format!("only moderators can post in #{name}"));
        }
        if stamp == PostStamp::Keys {
            return Ok(());
        }
        // A hide is a post the relay cannot tell from any other, and slow mode
        // must not hold back taking something down
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|s| crate::accounts::holds_hide(&s))
        {
            return Ok(());
        }
        let poster = match self.sessions.get(&session_id).and_then(|s| s.account_id()) {
            Some(a) => Poster::Account(a),
            None => Poster::Session(session_id),
        };
        let clock = match stamp {
            PostStamp::Check => PostStamp::Live,
            PostStamp::KeptCheck => PostStamp::Kept,
            other => other,
        };
        let key = (channel_id, poster, clock);
        let now = Instant::now();
        if let Some(wait) =
            slow_mode_wait(self.post_marks.get(&key).map(|t| *t), now, slow_mode_secs)
        {
            return Err(format!("slow mode in #{name}: wait {wait} s"));
        }
        if matches!(stamp, PostStamp::Check | PostStamp::KeptCheck) {
            return Ok(());
        }
        // Nothing older than the longest slow mode can still hold anybody back.
        let longest = std::time::Duration::from_secs(MAX_SLOW_MODE_SECS.into());
        self.post_marks
            .retain(|_, t| now.saturating_duration_since(*t) < longest);
        self.post_marks.insert(key, now);
        Ok(())
    }

    /// Whether a channel exists and is a text channel.
    pub async fn is_text_channel(&self, channel_id: ChannelId) -> bool {
        let channels = self.channels.read().await;
        channels.get(&channel_id).is_some_and(|ch| ch.info.text)
    }

    /// Subscribe a user to a text channel.
    ///
    /// Unlike `join_channel` this adds rather than moves: `session.channel_id`
    /// keeps naming the voice channel the user stands in, and the routing
    /// filter — which is about voice — is left alone. Joining twice is a
    /// no-op, so a client re-sending an auto-join costs nothing.
    ///
    /// There is no per-user limit on how many of these one session holds.
    /// There was one until 0.9.0 — sixteen — to stop a connection creating
    /// channels and subscribing to every one so that none of them ever emptied
    /// and expired. That is now answered where the problem is: a channel starts
    /// its delete timer when it is created, so an unjoined one goes away on its
    /// own. A cap here only ever cost the user, who cannot know how many
    /// conversations a server means them to follow.
    ///
    /// Returns `true` if this was a new membership.
    pub async fn join_text_channel(
        &self,
        user_id: UserId,
        channel_id: ChannelId,
        password: Option<&str>,
    ) -> anyhow::Result<bool> {
        let mut channels = self.channels.write().await;

        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel {} does not exist", channel_id))?;

        if !channel.info.text {
            anyhow::bail!("channel {} is not a text channel", channel_id);
        }

        if channel.members.contains(&user_id) {
            return Ok(false);
        }

        let passes = self.passes(user_id, &channel.gate.groups);
        if check_admission(channel, user_id, password, passes, self.media.voice_room)? {
            channel.end_invite(user_id);
        }
        if let Some(mut session) = self.sessions.get_mut(&user_id) {
            let listen = !crate::gates::passes(&session, &channel.gate.speakers);
            crate::gates::mark(&mut session.listen_only, channel_id, listen);
        }

        if let Some(timer) = channel.delete_timer.take() {
            timer.abort();
        }

        channel.members.insert(user_id);
        channel.info.user_count = channel.members.len() as u32;
        // No pseudonym to mint: a text channel cannot be anonymous, because
        // its members are in other channels at the same time where the same
        // user id carries their real name (see `create_channel`).

        Ok(true)
    }

    /// Follows these text channels, whole or quiet, in one write of the channel map, and
    /// answers under it, so nothing about them overtakes the answer. It tells nobody else.
    /// Each passes the admission a join does, with no password; an id it fails, a voice room
    /// or nothing at all is `refused`, in the same words. Past a gate only `*` opens, it is
    /// refused too: a person walks into that by a click, never their app.
    pub async fn follow_text_channels(
        &self,
        user_id: UserId,
        whole: &[ChannelId],
        quiet: &[ChannelId],
        tx: &ControlTx,
    ) {
        // Every room's voice queues behind the write lock, and one frame names some 60,000
        // ids. Only text channels there are get that far, each once, so it holds for no more
        // than the server has. No count cuts the rest off, which would tell a guest how many
        // channels there are, hidden ones too: they go back as refused, about as long as asked.
        let quiet = each_once(quiet);
        let mut whole = each_once(whole);
        whole.retain(|id| quiet.binary_search(id).is_err());
        let mut refused = Vec::new();
        let (whole, quiet) = {
            let channels = self.channels.read().await;
            let mut real = |ids: Vec<ChannelId>| -> Vec<ChannelId> {
                let (real, rest) = ids
                    .into_iter()
                    .partition(|id| channels.get(id).is_some_and(|c| c.info.text));
                refused.extend::<Vec<ChannelId>>(rest);
                real
            };
            (real(whole), real(quiet))
        };
        if whole.is_empty() && quiet.is_empty() {
            send_text_joined(tx, Vec::new(), refused);
            return;
        }
        let mut channels = self.channels.write().await;
        let Some(mut session) = self.sessions.get_mut(&user_id) else {
            return;
        };
        let mut joined = Vec::new();
        let asked = whole
            .iter()
            .map(|id| (*id, false))
            .chain(quiet.iter().map(|id| (*id, true)));
        for (channel_id, go_quiet) in asked {
            let Some(channel) = channels.get_mut(&channel_id).filter(|c| c.info.text) else {
                refused.push(channel_id);
                continue;
            };
            if !channel.members.contains(&user_id) {
                let passes = crate::gates::passes_without_star(&session, &channel.gate.groups);
                match check_admission(channel, user_id, None, passes, self.media.voice_room) {
                    Ok(invited) => {
                        if invited {
                            channel.end_invite(user_id);
                        }
                    }
                    Err(_) => {
                        refused.push(channel_id);
                        continue;
                    }
                }
                if let Some(timer) = channel.delete_timer.take() {
                    timer.abort();
                }
                channel.members.insert(user_id);
                channel.info.user_count = channel.members.len() as u32;
            }
            channel.follow.set(user_id, go_quiet);
            let listen = !crate::gates::passes(&session, &channel.gate.speakers);
            crate::gates::mark(&mut session.listen_only, channel_id, listen);
            joined.push(channel.seat_row(listen));
            self.gk_follow(channel, user_id, session.account_id());
        }
        drop(session);
        send_text_joined(tx, joined, refused);
    }

    /// Takes followed channels whole or quiet. Going quiet is no exit: nobody rotates, and
    /// the first stamp stays. Going whole is a new stamp, so writers name them at their next
    /// post, and is answered. An id this session does not follow changes nothing.
    pub async fn set_quiet(&self, user_id: UserId, ids: &[ChannelId], quiet: bool, tx: &ControlTx) {
        // As `follow_text_channels`: only what they follow reaches the write lock, each once
        let (ids, mut refused): (Vec<ChannelId>, Vec<ChannelId>) = {
            let channels = self.channels.read().await;
            each_once(ids)
                .into_iter()
                .partition(|id| channels.get(id).is_some_and(|c| c.follow.holds(user_id)))
        };
        if ids.is_empty() {
            if !quiet {
                send_text_joined(tx, Vec::new(), refused);
            }
            return;
        }
        let mut channels = self.channels.write().await;
        let mut joined = Vec::new();
        for channel_id in ids {
            match channels
                .get_mut(&channel_id)
                .filter(|c| c.follow.holds(user_id))
            {
                Some(channel) => {
                    channel.follow.set(user_id, quiet);
                    let listen = self
                        .sessions
                        .get(&user_id)
                        .is_some_and(|s| s.listen_only.contains(&channel_id));
                    joined.push(channel.seat_row(listen));
                }
                None => refused.push(channel_id),
            }
        }
        if !quiet {
            send_text_joined(tx, joined, refused);
        }
    }

    /// Who `writer` owes a key in `channel_id`, as `KeysOwed` frames carry them: `(ids,
    /// rows)`. From here on their posts reach everyone named. `None`: not a text channel.
    pub async fn keys_owed(
        &self,
        channel_id: ChannelId,
        writer: UserId,
        restart: bool,
    ) -> Option<Vec<(Vec<UserId>, Vec<UserInfo>)>> {
        // Walked under the read lock, which voice shares; the map is written after, and a
        // join in between has a later stamp, so it is owed next time.
        let (frames, upto, known) = {
            let channels = self.channels.read().await;
            let channel = channels.get(&channel_id).filter(|c| c.info.text)?;
            let (ids, upto) = channel.follow.owed(writer, restart);
            let known = channel
                .follow
                .keyed
                .get(&writer)
                .is_some_and(|k| *k >= upto);
            let mut frames = Vec::new();
            let mut left = ids.as_slice();
            while !left.is_empty() {
                let (bare, rows, used) = self.member_frame(&channels, channel_id, left);
                frames.push((bare, rows));
                left = &left[used..];
            }
            (frames, upto, known)
        };
        if !known {
            if let Some(channel) = self.channels.write().await.get_mut(&channel_id) {
                if channel.members.contains(&writer) {
                    let keyed = channel.follow.keyed.entry(writer).or_insert(0);
                    *keyed = upto.max(*keyed);
                }
            }
        }
        Some(frames)
    }

    /// Puts an exit from `channel_id` on the next tick for the writers who keyed that
    /// follower (`session::send_exits`). The channel lock is what keeps it in step.
    pub(super) fn exit_due(&self, channel_id: ChannelId, follow: &Follow, first: u64) {
        for writer in follow.who_keyed(first) {
            self.exits_due.entry(writer).or_default().insert(channel_id);
        }
    }

    /// Unsubscribe a user from a text channel. Returns the remaining member
    /// count, or `None` if they were not in it (or it is not a text channel).
    pub async fn leave_text_channel(
        &self,
        user_id: UserId,
        channel_id: ChannelId,
    ) -> Option<usize> {
        let mut channels = self.channels.write().await;
        let channel = channels.get_mut(&channel_id)?;
        if !channel.info.text || !channel.members.remove(&user_id) {
            return None;
        }
        channel.info.user_count = channel.members.len() as u32;
        channel.pseudonyms.remove(&user_id);
        if let Some(first) = channel.follow.remove(user_id) {
            self.exit_due(channel_id, &channel.follow, first);
        }
        self.gk.on_unfollow(channel_id, user_id);
        Some(channel.members.len())
    }

    /// Drop every text subscription a user holds (on disconnect).
    /// Returns each channel left and how many members it has left.
    pub async fn leave_all_text_channels(&self, user_id: UserId) -> Vec<(ChannelId, usize)> {
        // Going offline tells no one: a chain's age covers it. Being put out does.
        let ejected = self.sessions.get(&user_id).is_some_and(|s| s.ejected);
        let mut channels = self.channels.write().await;
        let mut left = Vec::new();
        for channel in channels.values_mut() {
            if !channel.info.text || !channel.members.remove(&user_id) {
                continue;
            }
            channel.info.user_count = channel.members.len() as u32;
            channel.pseudonyms.remove(&user_id);
            if let Some(first) = channel.follow.remove(user_id) {
                if ejected {
                    self.exit_due(channel.info.channel_id, &channel.follow, first);
                }
            }
            // Put out, their seat exits at once; going offline is the group's to judge
            // (`on_session_end`: an account's text seat stays)
            if ejected {
                self.gk
                    .on_kick(channel.info.channel_id, user_id, gk_cause::KICK);
            }
            left.push((channel.info.channel_id, channel.members.len()));
        }
        left
    }
}

/// A follower's place in a text channel's count (`Follow`).
#[derive(Clone, Copy)]
pub struct Seat {
    /// A writer whose `keyed` has not reached this owes them a key, and sends them no post.
    pub at: u64,
    /// Their first stamp since coming in. A writer who keyed them holds on to that through
    /// quiet and back, so an exit goes by this one.
    pub first: u64,
}

/// A quiet follower nobody ever keyed: no writer's `keyed` reaches this.
pub(super) const NEVER_WHOLE: u64 = u64::MAX;

/// Who follows a text channel on the live path (protocol v21), and how far each writer has
/// named them. In memory only. Everyone here is in `Channel::members` too, which gates,
/// post rules and files go by.
#[derive(Default)]
pub struct Follow {
    /// Taking posts.
    pub joined: HashMap<UserId, Seat>,
    /// Holding a seat and a mark, with no post and no key: their first stamp.
    pub quiet: HashMap<UserId, u64>,
    /// Writer -> the last stamp they have been told of. A post goes up to here.
    pub keyed: HashMap<UserId, u64>,
    /// The last stamp given.
    pub last_join: u64,
    /// When the last post passed, for marks. Set without a write lock, 0 since a restart.
    pub last_post_ms: AtomicU64,
}

impl Follow {
    /// Takes `user` whole or quiet. Nothing changes for someone already that, so a repeated
    /// join owes nobody anything.
    pub fn set(&mut self, user: UserId, quiet: bool) {
        let first = self
            .joined
            .get(&user)
            .map(|s| s.first)
            .or_else(|| self.quiet.get(&user).copied());
        if quiet {
            self.joined.remove(&user);
            self.quiet.insert(user, first.unwrap_or(NEVER_WHOLE));
        } else if !self.joined.contains_key(&user) {
            self.quiet.remove(&user);
            self.last_join += 1;
            let at = self.last_join;
            let first = first.unwrap_or(at).min(at);
            self.joined.insert(user, Seat { at, first });
        }
    }

    pub fn holds(&self, user: UserId) -> bool {
        self.joined.contains_key(&user) || self.quiet.contains_key(&user)
    }

    /// Out, as a follower and as a writer: the stamp their exit goes by.
    pub(super) fn remove(&mut self, user: UserId) -> Option<u64> {
        self.keyed.remove(&user);
        self.joined
            .remove(&user)
            .map(|s| s.first)
            .or_else(|| self.quiet.remove(&user))
    }

    /// Whom `writer` owes a key, in id order, and the stamp that takes them to.
    pub fn owed(&self, writer: UserId, restart: bool) -> (Vec<UserId>, u64) {
        let upto = self.last_join;
        let from = if restart {
            0
        } else {
            self.keyed.get(&writer).copied().unwrap_or(0)
        };
        if from >= upto {
            return (Vec::new(), upto);
        }
        let mut ids: Vec<UserId> = self
            .joined
            .iter()
            .filter(|(u, s)| **u != writer && s.at > from)
            .map(|(u, _)| *u)
            .collect();
        ids.sort_unstable();
        (ids, upto)
    }

    /// Who reads a post by `writer`.
    pub fn readers_of(&self, writer: UserId) -> Vec<UserId> {
        let Some(&upto) = self.keyed.get(&writer) else {
            return Vec::new();
        };
        self.joined
            .iter()
            .filter(|(u, s)| **u != writer && s.at <= upto)
            .map(|(u, _)| *u)
            .collect()
    }

    /// The writers an exit by a follower with this first stamp reaches.
    pub(super) fn who_keyed(&self, first: u64) -> impl Iterator<Item = UserId> + '_ {
        self.keyed
            .iter()
            .filter(move |(_, upto)| **upto >= first)
            .map(|(w, _)| *w)
    }
}

/// Which of a member's posts slow mode counts: the live message, or its copy
/// in the channel's stored log. Each has its own clock, so a post and its
/// copy do not hold each other back.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PostStamp {
    Live,
    Kept,
    /// Would a live post pass now? Starts no clock (`KeyCheck`).
    Check,
    /// Would a kept copy pass now? Starts no clock: what it comes to is up to the log.
    KeptCheck,
    /// May they hand out a key here? A check without slow mode: keys go out behind a post
    /// that has just started its clock (`OpenSessions`).
    Keys,
}

/// Who slow mode holds back: an account across every connection it makes (a
/// reconnect does not reset the clock), a guest per connection.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Poster {
    Account([u8; 16]),
    Session(SessionId),
}

/// `TextJoined`, in as many frames as it takes, and at least one: the answer is also how an
/// app knows it was heard.
/// A client's list of channels in order, each once.
pub(super) fn each_once(ids: &[ChannelId]) -> Vec<ChannelId> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    ids
}

pub(super) fn send_text_joined(
    tx: &ControlTx,
    joined: Vec<(ChannelId, bool, bool, u64)>,
    mut refused: Vec<ChannelId>,
) {
    // In one order: what no gate was asked about comes first otherwise, and that says which
    // of them are channels someone cannot see
    refused.sort_unstable();
    // A row is at most 17 bytes, an id 5, and a frame holds 64 KiB
    let mut rows = joined.chunks(3000);
    let mut out = refused.chunks(10_000);
    loop {
        let _ = voipc_relay_control::send_msg(
            tx,
            &ServerMessage::TextJoined {
                joined: rows.next().unwrap_or_default().to_vec(),
                refused: out.next().unwrap_or_default().to_vec(),
            },
        );
        if rows.len() == 0 && out.len() == 0 {
            return;
        }
    }
}
