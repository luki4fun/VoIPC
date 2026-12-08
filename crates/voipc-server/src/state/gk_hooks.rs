//! Telling the group key engine about membership: a follower or a voice room member
//! joining, leaving or moving.

use super::*;

impl ServerState {
    /// A text channel's group id (spec §11.1): `c:` its offered log, else `r:`.
    pub(crate) fn gk_id(&self, channel: &Channel) -> String {
        let log = Some(channel.info.log.as_str()).filter(|l| !l.is_empty());
        self.gk.id_for(channel.info.channel_id, log)
    }

    /// A follower of a text channel, whole or quiet, follows its group (plan 2a). The
    /// channel's gate goes first where the group key does not hold it yet (a channel loaded
    /// or made with one): the group, whichever path started it, holds it before any due.
    pub(super) fn gk_follow(&self, channel: &Channel, user_id: UserId, account: Option<[u8; 16]>) {
        if !self.gk.on {
            return;
        }
        let (channel_id, id) = (channel.info.channel_id, self.gk_id(channel));
        if self.gk.gated(channel_id) != channel.gated() {
            self.gk.on_gate(channel_id, channel.gated());
        }
        self.gk
            .on_follow(channel_id, &id, GroupKind::Text, user_id, account);
    }

    /// A member of a voice room follows its group from its join on (plan part 5), the
    /// channel's gate told first as `gk_follow` tells it. The lobby carries no voice.
    pub(super) fn gk_room_join(
        &self,
        channel: &Channel,
        user_id: UserId,
        account: Option<[u8; 16]>,
    ) {
        let channel_id = channel.info.channel_id;
        if !self.gk.on || channel.info.text || channel_id == 0 {
            return;
        }
        if self.gk.gated(channel_id) != channel.gated() {
            self.gk.on_gate(channel_id, channel.gated());
        }
        self.gk
            .on_room_join(channel_id, user_id, account, channel.info.anonymous);
    }

    /// Out of a voice room, already taken out of its members: its seat exits, with `cause`,
    /// and the room's group goes once nobody is left in it.
    pub(super) fn gk_room_leave(&self, channel: &Channel, user_id: UserId, cause: u8) {
        if !self.gk.on || channel.info.text {
            return;
        }
        let empty = channel.members.is_empty();
        self.gk
            .on_room_leave(channel.info.channel_id, user_id, cause, empty);
    }

    /// A text channel's offered log came or went (`hide_members`, spec §5.12): its group id
    /// moved from `was`, and every follower follows the group under the new one. A voice
    /// room's id is `r:` either way.
    pub(super) fn gk_moved(&self, channel: &Channel, was: &str) {
        let now = self.gk_id(channel);
        if !self.gk.on || !channel.info.text || now == was {
            return;
        }
        self.gk.on_group_moved(channel.info.channel_id, was, &now);
        for uid in channel
            .follow
            .joined
            .keys()
            .chain(channel.follow.quiet.keys())
        {
            let account = self.sessions.get(uid).and_then(|s| s.account_id());
            self.gk_follow(channel, *uid, account);
        }
    }
}
