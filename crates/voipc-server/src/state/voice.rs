//! Voice seats: joining a voice channel, its password, and leaving it.

use super::*;

impl ServerState {
    /// Check if a join would succeed (password, capacity) without modifying state.
    /// Invited users bypass the password check.
    /// For a channel from channels.json, which keeps a hash: the hash itself
    /// when `attempt` is its password, else an empty string, which matches
    /// nothing. Run before the channel lock is taken, since Argon2 takes tens
    /// of milliseconds; `check_admission` then compares what it is given.
    /// Other channels get the attempt as typed.
    pub async fn channel_password_attempt(
        &self,
        channel_id: ChannelId,
        user_id: UserId,
        attempt: Option<&str>,
    ) -> Option<Zeroizing<String>> {
        let attempt = Zeroizing::new(attempt?.to_string());
        let stored = match self.channels.read().await.get(&channel_id) {
            // Outside its gate it is not there: nothing to hash, and nothing that could match
            Some(c) if c.persistent && !self.passes(user_id, &c.gate.groups) => {
                return Some(Zeroizing::new(String::new()));
            }
            Some(c) if c.persistent => c.password.clone(),
            _ => None,
        };
        let Some(stored) = stored else {
            return Some(attempt);
        };
        let Some(_turn) = self.password_turn(user_id).await else {
            return Some(Zeroizing::new(String::new()));
        };
        let hash = stored.clone();
        let ok =
            tokio::task::spawn_blocking(move || crate::channels::verify_password(&attempt, &hash))
                .await
                .unwrap_or(false);
        Some(if ok {
            stored
        } else {
            Zeroizing::new(String::new())
        })
    }

    /// `user_id`'s turn at hashing a channel password (`PasswordTurns`), once it comes; none
    /// for someone who is gone.
    pub(super) async fn password_turn(&self, user_id: UserId) -> Option<password_turns::Turn<'_>> {
        let address = self.sessions.get(&user_id).map(|s| s.peer_ip)?;
        self.password_turns.take(address).await
    }

    pub async fn validate_join(
        &self,
        channel_id: ChannelId,
        password: Option<&str>,
        user_id: UserId,
    ) -> anyhow::Result<()> {
        let channels = self.channels.read().await;
        let channel = channels
            .get(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        // The invite is left where it is: this decides nothing, so it must
        // not spend anything either.
        check_admission(
            channel,
            user_id,
            password,
            self.passes(user_id, &channel.gate.groups),
            self.media.voice_room,
        )?;

        Ok(())
    }

    /// Add a user to a channel with optional password.
    /// Invited users bypass the password check automatically.
    /// Returns the list of other members' session_ids for notification.
    pub async fn join_channel(
        &self,
        user_id: UserId,
        session_id: SessionId,
        channel_id: ChannelId,
        password: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut channels = self.channels.write().await;

        // Read under the lock, which is the only place `channel_id` changes.
        // A session that has gone is refused: its cleanup has run, or runs
        // next, against the channel it names, so a join now would leave an id
        // behind that nothing removes (S-002).
        let previous = self
            .sessions
            .get(&session_id)
            .map(|s| s.channel_id)
            .ok_or_else(|| anyhow::anyhow!("session {} has gone", session_id))?;

        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        // An invite is spent by the join it paid for, not by a join that was
        // refused for some other reason — so it is consumed only here, once
        // the admission has been granted in full.
        let passes = self.passes(user_id, &channel.gate.groups);
        if check_admission(channel, user_id, password, passes, self.media.voice_room)? {
            channel.end_invite(user_id);
        }
        let speakers = channel.gate.speakers.clone();

        // Cancel any pending delete timer
        if let Some(timer) = channel.delete_timer.take() {
            timer.abort();
        }

        channel.members.insert(user_id);
        channel.info.user_count = channel.members.len() as u32;

        // In an anonymous channel this is the only name the other members
        // ever learn; it lasts as long as this visit.
        if channel.info.anonymous {
            let name = mint_pseudonym(&channel.pseudonyms);
            channel.pseudonyms.insert(user_id, name);
        }

        // Update the session's channel_id, and whether they may speak in it:
        // under this lock, so no voice gets past before it is known
        let mut account = None;
        if let Some(mut session) = self.sessions.get_mut(&session_id) {
            session.channel_id = channel_id;
            session.voice_link.new_channel();
            let listen = !crate::gates::passes(&session, &speakers);
            crate::gates::mark(&mut session.listen_only, channel_id, listen);
            account = session.account_id();
        }
        self.gk_room_join(channel, user_id, account);
        // A voice room is one at a time. The caller leaves the old one first
        // (and tells its members); this is for a move that landed in between,
        // a kick's to General, which would otherwise leave them in both.
        if previous != channel_id {
            if let Some(old) = channels.get_mut(&previous).filter(|c| !c.info.text) {
                if old.members.remove(&user_id) {
                    old.info.user_count = old.members.len() as u32;
                    old.pseudonyms.remove(&user_id);
                    self.gk_room_leave(old, user_id, gk_cause::LEAVE);
                }
            }
        }
        // Whatever they asked to hear belonged to the channel they were in.
        // Carrying it over would cull the new one by a list that means nothing
        // there — and we would be holding a stale answer about somebody who
        // has left, which is exactly what this server should not be keeping.
        self.routing.clear_session(session_id);

        Ok(())
    }

    /// Whether the session stands in voice room `channel_id` now: its own `channel_id` names
    /// the room and the room lists it. Read under the channel lock, where both change.
    pub async fn stands_in(
        &self,
        user_id: UserId,
        session_id: SessionId,
        channel_id: ChannelId,
    ) -> bool {
        let channels = self.channels.read().await;
        let here = self
            .sessions
            .get(&session_id)
            .is_some_and(|s| s.channel_id == channel_id);
        here && channels
            .get(&channel_id)
            .is_some_and(|c| !c.info.text && c.members.contains(&user_id))
    }

    /// Remove a user from their current channel.
    /// Returns (channel_id, remaining_session_ids, remaining_member_count).
    pub async fn leave_current_channel(
        &self,
        user_id: UserId,
        session_id: SessionId,
    ) -> Option<(ChannelId, usize)> {
        let mut channels = self.channels.write().await;
        // Under the lock: a kick moves the session to General under it, and a
        // `channel_id` read before would leave the wrong room (S-002).
        let channel_id = self.sessions.get(&session_id)?.channel_id;
        let channel = channels.get_mut(&channel_id)?;

        // If the user isn't actually in this channel's member set, nothing to leave
        if !channel.members.remove(&user_id) {
            return None;
        }
        channel.info.user_count = channel.members.len() as u32;
        self.gk_room_leave(channel, user_id, gk_cause::LEAVE);
        // Coming back means a new pseudonym, which is the point
        channel.pseudonyms.remove(&user_id);
        // Whatever they asked to hear belonged to this channel. `join_channel`
        // clears it on the way in; this is the way out that does not go through
        // one — stepping back into the lobby — and a stale answer about people
        // somebody has left is exactly what this server should not be keeping.
        self.routing.clear_session(session_id);
        Some((channel_id, channel.members.len()))
    }
}
