//! Invites into a channel, and who may send one.

use super::*;

impl ServerState {
    /// Why `add_invite` would refuse, with nothing done. `Ok(true)`: this one takes
    /// a row in the moderation log, written before it goes out.
    pub async fn may_invite(
        &self,
        channel_id: ChannelId,
        requester_id: UserId,
        target_id: UserId,
        manages: bool,
    ) -> anyhow::Result<bool> {
        self.check_invite(
            &*self.channels.read().await,
            channel_id,
            requester_id,
            target_id,
            manages,
        )
    }

    /// `manages`: the requester holds `voipc:channels`, which lets someone who is
    /// not the creator invite too. Only into a room they stand in, whose password
    /// they could change anyway, and by their own name: an invite says who sent it,
    /// and from behind a pseudonym it would say who that is.
    pub(super) fn check_invite(
        &self,
        channels: &HashMap<ChannelId, Channel>,
        channel_id: ChannelId,
        requester_id: UserId,
        target_id: UserId,
        manages: bool,
    ) -> anyhow::Result<bool> {
        if channel_id == 0 {
            anyhow::bail!("cannot invite to the General channel");
        }

        let channel = channels
            .get(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        let summon = channel.info.created_by != Some(requester_id);
        if summon {
            if !manages {
                anyhow::bail!("only the channel creator can invite users");
            }
            if !channel.members.contains(&requester_id) {
                anyhow::bail!("you can only invite people to a channel you are in");
            }
            if alias_anywhere(channels, requester_id).is_some() {
                anyhow::bail!("you cannot invite people while you go by a pseudonym");
            }
            // Nobody will ever come to spend it, and ids are not reused, so it would
            // hold a place on the list until the relay restarts
            if !self.sessions.contains_key(&target_id) {
                anyhow::bail!("they cannot join this channel");
            }
        }

        if channel.members.contains(&target_id) {
            anyhow::bail!("user is already in this channel");
        }

        if channel.invited_users.len() >= 50 {
            anyhow::bail!("invite list is full (max 50)");
        }
        // The invite would name the channel to someone it is hidden from
        if !self.passes(target_id, &channel.gate.groups) {
            anyhow::bail!("they cannot join this channel");
        }

        // A re-send only raises the same popup again: one row for one invite
        Ok(summon && channel.summons.get(&target_id) != Some(&requester_id))
    }

    /// Add a user to a channel's invite list, by its creator or, `manages`, by
    /// someone `check_invite` lets. Whoever asked last hears the answer.
    /// Returns (channel_name, inviter_username) for the notification.
    pub async fn add_invite(
        &self,
        channel_id: ChannelId,
        requester_id: UserId,
        target_id: UserId,
        manages: bool,
    ) -> anyhow::Result<(String, String)> {
        let mut channels = self.channels.write().await;
        self.check_invite(&channels, channel_id, requester_id, target_id, manages)?;
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        if channel.info.created_by == Some(requester_id) {
            channel.summons.remove(&target_id);
        } else {
            channel.summons.insert(target_id, requester_id);
        }

        let channel_name = channel.info.name.clone();
        channel.invited_users.insert(target_id);

        // Look up inviter's username
        let inviter_name = self
            .sessions
            .get(&requester_id)
            .map(|s| s.username.clone())
            .unwrap_or_else(|| "Unknown".into());

        Ok((channel_name, inviter_name))
    }

    /// Remove a user from a channel's invite list. Returns whether there was
    /// one — declining an invitation nobody sent must not reach anybody: the
    /// message names a channel of the sender's choosing and the reply goes to
    /// that channel's creator, or whoever asked.
    pub async fn remove_invite(&self, channel_id: ChannelId, user_id: UserId) -> bool {
        let mut channels = self.channels.write().await;
        channels
            .get_mut(&channel_id)
            .is_some_and(|channel| channel.end_invite(user_id))
    }
}
