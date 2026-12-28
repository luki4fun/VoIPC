//! Who may see, reach, enter or manage what: the checks every handler asks before it acts.

use super::*;

impl ServerState {
    /// The session holds the privilege (or is an admin).
    pub fn can(&self, session_id: SessionId, p: crate::accounts::Powers) -> bool {
        self.sessions.get(&session_id).is_some_and(|s| s.can(p))
    }

    /// Whoever may change a channel's settings: its creator (`created_by`), or
    /// someone with `voipc:channels`. They are also the ones an announcement
    /// channel lets post and slow mode does not hold back.
    pub fn may_manage(&self, session_id: SessionId, created_by: Option<UserId>) -> bool {
        self.sessions.get(&session_id).is_some_and(|s| {
            s.can(crate::accounts::Powers::CHANNELS) || created_by == Some(s.user_id)
        })
    }

    /// Whether the session is logged in as admin.
    pub fn is_admin(&self, session_id: SessionId) -> bool {
        self.sessions
            .get(&session_id)
            .map(|s| s.is_admin)
            .unwrap_or(false)
    }

    /// A channel as `viewer` is told of it. An anonymous room names its creator only to them
    /// and to admins: the crown on the first pseudonym, and the creator's join right after
    /// `ChannelCreated`, tied it to a name for every honest app (G1).
    pub fn channel_seen_by(&self, info: &ChannelInfo, viewer: SessionId) -> ChannelInfo {
        let (user_id, admin) = self
            .sessions
            .get(&viewer)
            .map_or((0, false), |s| (s.user_id, s.is_admin));
        channel_seen_as(info, user_id, admin)
    }

    /// Whether the member passes these groups (`gates::passes`); someone
    /// who has gone passes only an open gate.
    pub fn passes(&self, user_id: UserId, groups: &[String]) -> bool {
        groups.is_empty()
            || self
                .sessions
                .get(&user_id)
                .is_some_and(|s| crate::gates::passes(&s, groups))
    }

    /// False for a channel whose gate this session is outside, and for none at all:
    /// one answer for both, or the answer says which channels exist.
    pub async fn may_reach(&self, session_id: SessionId, channel_id: ChannelId) -> bool {
        self.channels
            .read()
            .await
            .get(&channel_id)
            .is_some_and(|c| self.passes(session_id, &c.gate.groups))
    }

    /// Whether a channel shows its members under pseudonyms.
    pub async fn is_anonymous_channel(&self, channel_id: ChannelId) -> bool {
        let channels = self.channels.read().await;
        channels
            .get(&channel_id)
            .is_some_and(|ch| ch.info.anonymous)
    }

    /// Whether a user is in a channel — the one question that means the same
    /// thing for a voice room and a text channel's subscribers.
    pub async fn is_member(&self, channel_id: ChannelId, user_id: UserId) -> bool {
        let channels = self.channels.read().await;
        channels
            .get(&channel_id)
            .is_some_and(|ch| ch.members.contains(&user_id))
    }

    /// Whether a user may read who is in a channel: its members, and anyone where it is public
    /// (no password, no hidden members, not anonymous).
    pub async fn is_channel_public_or_member(
        &self,
        channel_id: ChannelId,
        user_id: UserId,
    ) -> bool {
        let channels = self.channels.read().await;
        match channels.get(&channel_id) {
            Some(channel) => {
                // A gated channel is not there for whoever is outside its groups
                if !self.passes(user_id, &channel.gate.groups) {
                    return false;
                }
                // A channel that hides its members shows them to nobody who is
                // not in it, password or not; an anonymous one neither, since a row
                // carries the user id beside the pseudonym
                channel.members.contains(&user_id)
                    || !(channel.info.hide_members
                        || channel.info.anonymous
                        || channel.password.is_some())
            }
            None => false,
        }
    }

    /// Whether `session_id` was told to go (or is gone): nothing more is done for it.
    pub fn is_closing(&self, session_id: SessionId) -> bool {
        self.sessions.get(&session_id).is_none_or(|s| s.closing)
    }

    /// The scopes of the account signed in on `session_id`: none for a guest, or a session gone.
    pub fn scopes_of(&self, session_id: SessionId) -> Vec<String> {
        self.sessions
            .get(&session_id)
            .and_then(|s| s.account.as_ref().map(|a| a.scopes.clone()))
            .unwrap_or_default()
    }

    /// Whether the account on `session_id` gave a fresh code (a step-up) less than `within` ago.
    pub fn stepped_up_within(&self, session_id: SessionId, within: std::time::Duration) -> bool {
        self.sessions.get(&session_id).is_some_and(|s| {
            s.account
                .as_ref()
                .and_then(|a| a.step_up_at)
                .is_some_and(|t| t.elapsed() < within)
        })
    }

    /// The account on `session_id` gave a fresh code now.
    pub fn mark_stepped_up(&self, session_id: SessionId) {
        if let Some(mut s) = self.sessions.get_mut(&session_id) {
            if let Some(a) = s.account.as_mut() {
                a.step_up_at = Some(std::time::Instant::now());
            }
        }
    }
}

/// The one admission decision. Returns whether an invite is what let them in —
/// the caller consumes it, which is the only difference between checking a
/// join and performing one.
///
/// Written once deliberately: this was three copies (`validate_join`,
/// `join_channel`, `join_text_channel`), which meant the channel password was
/// compared in three places and each of them had to keep agreeing about
/// hashed-vs-plaintext, about who bypasses it and about what "full" means.
pub(super) fn check_admission(
    channel: &Channel,
    user_id: UserId,
    password: Option<&str>,
    passes_gate: bool,
    room_cap: u32,
) -> anyhow::Result<bool> {
    // Worded as for a channel that is not there: to someone outside its
    // groups, it is not (`gates`). No invite opens it either.
    if !passes_gate {
        anyhow::bail!("channel does not exist");
    }
    let is_invited = channel.invited_users.contains(&user_id);

    if !is_invited {
        if let Some(ref channel_pw) = channel.password {
            // A channel from channels.json keeps a hash, which the attempt
            // was checked against before the lock: what arrives here is that
            // hash, or nothing that matches (`channel_password_attempt`).
            // Channels people make keep the password as typed.
            let matches: bool = match password {
                Some(pw) => pw.as_bytes().ct_eq(channel_pw.as_bytes()).into(),
                None => false,
            };
            if !matches {
                anyhow::bail!("incorrect channel password");
            }
        }
    }

    // A voice room with no cap of its own takes `[media] voice_room`: each joiner there trades
    // keys with every member, and each voice packet is sent to each. A routed room sends each
    // only to who is near, and keeps no cap it was not given.
    let cap = match channel.info.max_users {
        0 if !channel.info.text && !channel.info.routed && channel.info.channel_id != 0 => room_cap,
        own => own,
    };
    if cap > 0 && channel.members.len() >= cap as usize {
        anyhow::bail!("channel is full");
    }

    Ok(is_invited)
}
