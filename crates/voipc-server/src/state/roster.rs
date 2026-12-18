//! What a member is shown of channels and the people in them: masking in anonymous
//! channels, and pages that fit a frame.

use super::*;

impl ServerState {
    /// The channels `session_id` may see: every one whose gate they pass.
    pub async fn channel_list_for(&self, session_id: SessionId) -> Vec<ChannelInfo> {
        let channels = self.channels.read().await;
        let mut list: Vec<ChannelInfo> = channels
            .values()
            .filter(|ch| self.passes(session_id, &ch.gate.groups))
            .map(|ch| self.channel_seen_by(&ch.info, session_id))
            .collect();
        list.sort_by_key(|ch| ch.channel_id);
        list
    }

    /// Get a snapshot of all channel info (for sending to clients).
    pub async fn channel_list(&self) -> Vec<ChannelInfo> {
        let channels = self.channels.read().await;
        let mut list: Vec<ChannelInfo> = channels.values().map(|ch| ch.info.clone()).collect();
        list.sort_by_key(|ch| ch.channel_id);
        list
    }

    /// Get users in a specific channel, as `viewer` may see them: in an
    /// anonymous channel a non-admin viewer gets the members' pseudonyms.
    pub async fn users_in_channel_for(
        &self,
        channel_id: ChannelId,
        viewer_session: SessionId,
    ) -> Vec<UserInfo> {
        let channels = self.channels.read().await;
        let Some(channel) = channels.get(&channel_id) else {
            return Vec::new();
        };
        let anonymous = channel.info.anonymous && !self.is_admin(viewer_session);
        let viewer = self.sessions.get(&viewer_session).map(|s| s.user_id);

        channel
            .members
            .iter()
            .filter_map(|&uid| {
                let session = self.sessions.get(&uid)?;
                let username = match anonymous.then(|| channel.pseudonyms.get(&uid)).flatten() {
                    Some(alias) => alias.clone(),
                    None => session.username.clone(),
                };
                // Never under a pseudonym: it would name the account.
                let account = account_shown(session.account_id(), !anonymous, false);
                let mut row = session.row_in(channel_id, username, account);
                // Their own row as it is: their app reads its own switches off it
                if anonymous && Some(uid) != viewer {
                    masked(&mut row);
                }
                Some(row)
            })
            .collect()
    }

    /// As much of `ids` as a frame holds: a bare id for someone a public list names, a row
    /// for anyone else. How many of `ids` that used up.
    pub(super) fn member_frame(
        &self,
        channels: &HashMap<ChannelId, Channel>,
        channel_id: ChannelId,
        ids: &[UserId],
    ) -> (Vec<UserId>, Vec<UserInfo>, usize) {
        let (mut bare, mut rows, mut bytes) = (Vec::new(), Vec::new(), 0);
        for (used, uid) in ids.iter().enumerate() {
            let Some(session) = self.sessions.get(uid) else {
                continue;
            };
            // Since 25 no app holds the lobby whole: someone standing there goes as a row
            let public = session.channel_id != 0
                && channels
                    .get(&session.channel_id)
                    .is_some_and(list_is_public);
            // Standing in an anonymous room: what it does there is not told under the name
            // here, or a mute or a share there and here at once ties the two (G1)
            let masked_room = channels
                .get(&session.channel_id)
                .is_some_and(|c| c.info.anonymous);
            let row = (!public).then(|| {
                // A text channel never has a pseudonym: this name is the one it has always
                // told its members.
                let account = account_shown(session.account_id(), true, false);
                let mut row = session.row_in(channel_id, session.username.clone(), account);
                if masked_room {
                    masked_flags(&mut row);
                }
                row
            });
            bytes += row.as_ref().map_or(ID_BYTES, row_bytes);
            if bytes > PAGE_BYTES && used > 0 {
                return (bare, rows, used);
            }
            match row {
                Some(row) => rows.push(row),
                None => bare.push(*uid),
            }
        }
        (bare, rows, ids.len())
    }

    /// One page of who is in a channel, from past `after`, for `viewer`, whose asking has been
    /// allowed: `(ids, rows, next, total)`.
    pub async fn channel_page(
        &self,
        channel_id: ChannelId,
        viewer: SessionId,
        after: UserId,
    ) -> (Vec<UserId>, Vec<UserInfo>, UserId, u32) {
        let text = {
            let channels = self.channels.read().await;
            match channels.get(&channel_id).filter(|c| c.info.text) {
                Some(channel) => {
                    let mut all: Vec<UserId> = channel
                        .members
                        .iter()
                        .copied()
                        .filter(|uid| self.sessions.contains_key(uid))
                        .collect();
                    all.sort_unstable();
                    let total = all.len() as u32;
                    let from = all.partition_point(|uid| *uid <= after);
                    let left = &all[from..];
                    let (ids, rows, used) = self.member_frame(&channels, channel_id, left);
                    let next = if used < left.len() { left[used - 1] } else { 0 };
                    Some((ids, rows, next, total))
                }
                None => None,
            }
        };
        if let Some(page) = text {
            return page;
        }
        let mut users = self.users_in_channel_for(channel_id, viewer).await;
        let total = users.len() as u32;
        users.retain(|u| u.user_id > after);
        users.sort_unstable_by_key(|u| u.user_id);
        let (rows, rest) = cut_rows(users);
        let next = if rest.is_empty() {
            0
        } else {
            rows.last().map_or(0, |u| u.user_id)
        };
        (Vec::new(), rows, next, total)
    }
}

/// Whether everyone with an app holds who stands in this room, as a list they asked for or
/// the joins since: so a bare id tells them who it is.
pub(crate) fn list_is_public(channel: &Channel) -> bool {
    !channel.info.text
        && !channel.info.anonymous
        && !channel.info.hide_members
        && channel.password.is_none()
        && !channel.gated()
}

/// What an anonymous room does is not told under the real name: a mute or a share there
/// and here at once ties the two (G1).
pub(crate) fn masked_flags(row: &mut UserInfo) {
    row.is_muted = false;
    row.is_deafened = false;
    row.is_screen_sharing = false;
}

/// What a page of people may fill: a frame, less what goes around it.
pub(crate) const PAGE_BYTES: usize = 60 * 1024;

/// What a bare id costs a page at most.
pub(super) const ID_BYTES: usize = 5;

/// What a row costs a page at most: its ids and flags, and its strings.
pub(crate) fn row_bytes(row: &UserInfo) -> usize {
    48 + row.username.len() + row.badges.iter().map(|b| b.len() + 5).sum::<usize>()
}

/// As many of `rows` as a page holds, and the rest.
pub fn cut_rows(mut rows: Vec<UserInfo>) -> (Vec<UserInfo>, Vec<UserInfo>) {
    let mut bytes = 0;
    let fit = rows
        .iter()
        .position(|r| {
            bytes += row_bytes(r);
            bytes > PAGE_BYTES
        })
        .unwrap_or(rows.len());
    let rest = rows.split_off(fit.max(1).min(rows.len()));
    (rows, rest)
}

/// A row under a pseudonym, for someone who is not an admin: no role, privilege or history
/// switch of the person behind it. The shield, the moderator's mark and the history icon on
/// it named staff, and so narrowed who it could be, for every honest app (G1).
pub(crate) fn masked(row: &mut UserInfo) {
    row.is_admin = false;
    row.is_moderator = false;
    row.shares_history = false;
    row.badges.clear();
}
