//! Kicking someone out of a channel, and who may.

use super::*;

/// Why a moderator's kick, ban or mute of someone who goes by a pseudonym is refused: not
/// that they are staff, which would say something of who is behind it.
pub(crate) const SPARED_UNNAMED: &str = "you cannot do that to this person";

impl ServerState {
    /// Why `kick_user` would refuse, with nothing done: a moderator's kick is
    /// written down first, and only one that goes through.
    pub async fn may_kick(
        &self,
        channel_id: ChannelId,
        requester_id: UserId,
        target_id: UserId,
        requester_moderates: bool,
        target_spared: bool,
    ) -> anyhow::Result<()> {
        Self::check_kick(
            &*self.channels.read().await,
            channel_id,
            requester_id,
            target_id,
            requester_moderates,
            target_spared,
        )
    }

    pub(super) fn check_kick(
        channels: &HashMap<ChannelId, Channel>,
        channel_id: ChannelId,
        requester_id: UserId,
        target_id: UserId,
        requester_moderates: bool,
        target_spared: bool,
    ) -> anyhow::Result<()> {
        if channel_id == 0 {
            anyhow::bail!("cannot kick users from the General channel");
        }

        if requester_id == target_id {
            anyhow::bail!("you cannot kick yourself");
        }

        let channel = channels
            .get(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        let creator = channel.info.created_by == Some(requester_id);
        if !requester_moderates && !creator {
            anyhow::bail!("only the channel creator can kick users");
        }
        if target_spared && !creator {
            if channel.info.anonymous {
                anyhow::bail!(SPARED_UNNAMED);
            }
            anyhow::bail!("only an admin can kick an admin or someone with privileges");
        }

        if !channel.members.contains(&target_id) {
            anyhow::bail!("user is not in this channel");
        }
        Ok(())
    }

    /// Remove a user from a channel (creator or admin kicks them).
    /// Returns the kicked user's session_id, the channel's remaining member
    /// count, and whether they were moved to General (a voice room's kick).
    pub async fn kick_user(
        &self,
        channel_id: ChannelId,
        requester_id: UserId,
        target_id: UserId,
        requester_moderates: bool,
        target_spared: bool,
    ) -> anyhow::Result<(SessionId, usize, bool)> {
        let mut channels = self.channels.write().await;
        Self::check_kick(
            &channels,
            channel_id,
            requester_id,
            target_id,
            requester_moderates,
            target_spared,
        )?;
        let channel = channels
            .get_mut(&channel_id)
            .ok_or_else(|| anyhow::anyhow!("channel does not exist"))?;

        channel.members.remove(&target_id);
        channel.info.user_count = channel.members.len() as u32;
        channel.pseudonyms.remove(&target_id);
        if let Some(first) = channel.follow.remove(target_id) {
            self.exit_due(channel_id, &channel.follow, first);
        }
        // Requester 0 is the relay putting out who lost the gate (`session::evict`)
        let cause = if requester_id == 0 {
            gk_cause::GATE
        } else {
            gk_cause::KICK
        };
        if channel.info.text {
            self.gk.on_kick(channel_id, target_id, cause);
        } else {
            // A voice kick to the lobby: out of the room, into no group
            self.gk_room_leave(channel, target_id, cause);
        }

        let target_session_id = self
            .sessions
            .contains_key(&target_id)
            .then_some(target_id)
            .ok_or_else(|| anyhow::anyhow!("user session not found"))?;

        let remaining = channel.members.len();
        // Into General under the same lock, and only while the session still
        // names this room. Done later by the handler, the target's own join
        // could land in between and leave them in two voice rooms (S-002).
        // Out of a text channel they lose the subscription and nothing else.
        let moved = !channel.info.text
            && self
                .sessions
                .get_mut(&target_session_id)
                .is_some_and(|mut s| {
                    let here = s.channel_id == channel_id;
                    if here {
                        s.channel_id = 0;
                        s.voice_link.new_channel();
                    }
                    here
                });
        if moved {
            if let Some(general) = channels.get_mut(&0) {
                general.members.insert(target_id);
                general.info.user_count = general.members.len() as u32;
            }
            self.routing.clear_session(target_session_id);
        }
        Ok((target_session_id, remaining, moved))
    }
}
