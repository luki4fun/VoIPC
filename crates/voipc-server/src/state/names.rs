//! The names people go by: picked names, pseudonyms in anonymous channels, and what each
//! viewer is shown.

use super::*;

impl ServerState {
    /// The real name of `subject`, and the pseudonym they currently go by if
    /// they are in an anonymous channel.
    ///
    /// Broadcast loops resolve this once and then pick per recipient with
    /// [`pick_name`] — the alternative, calling [`Self::display_name`] inside
    /// the loop, would take the channels lock while holding a session shard.
    pub async fn names_of(&self, subject: UserId) -> (String, Option<String>) {
        let real = self.real_name_of(subject);
        let alias = alias_anywhere(&*self.channels.read().await, subject);
        (real, alias)
    }

    /// The same, for one named channel.
    ///
    /// A user can be in several channels at once now — a voice room and any
    /// number of text channels — so "the pseudonym they go by" is only a
    /// question with an answer once you say where. Anywhere a channel is
    /// known, this is the one to ask: `names_of` would hand an anonymous text
    /// channel's pseudonym to the ordinary voice room next door.
    pub async fn names_of_in(
        &self,
        channel_id: ChannelId,
        subject: UserId,
    ) -> (String, Option<String>) {
        let real = self.real_name_of(subject);
        let channels = self.channels.read().await;
        let alias = channels.get(&channel_id).and_then(|ch| {
            ch.info
                .anonymous
                .then(|| ch.pseudonyms.get(&subject).cloned())
                .flatten()
        });
        (real, alias)
    }

    pub(super) fn real_name_of(&self, subject: UserId) -> String {
        self.sessions
            .get(&subject)
            .map(|s| s.username.clone())
            .unwrap_or_default()
    }

    /// The name `subject` goes by as far as `viewer` is concerned.
    ///
    /// In an anonymous channel every member — including the subject, so they
    /// know what the others see — is shown a pseudonym. Admins are shown the
    /// real name, which is what makes moderating such a channel possible.
    pub async fn display_name(&self, subject: UserId, viewer_session: SessionId) -> String {
        let (real, alias) = self.names_of(subject).await;
        pick_name(&real, &alias, self.is_admin(viewer_session))
    }
}

/// The pseudonym `subject` goes by in whichever anonymous channel they stand in.
/// `ServerState::channel_seen_by` for a viewer already in hand: inside `sessions.iter()`, no
/// second `sessions.get` into the map the loop holds (DashMap's re-entry hazard).
pub(crate) fn channel_seen_as(info: &ChannelInfo, user_id: UserId, admin: bool) -> ChannelInfo {
    let mut info = info.clone();
    if info.anonymous && !admin && info.created_by.is_some() && info.created_by != Some(user_id) {
        info.created_by = None;
    }
    info
}

pub(super) fn alias_anywhere(
    channels: &HashMap<ChannelId, Channel>,
    subject: UserId,
) -> Option<String> {
    channels.values().find_map(|ch| {
        (ch.info.anonymous && ch.members.contains(&subject))
            .then(|| ch.pseudonyms.get(&subject).cloned())
            .flatten()
    })
}

/// The account behind a member, for one viewer: only where that viewer is
/// shown the real name, or to an admin. An account id is as good as the name
/// (any account can look its name up), so it may go no further than the name:
/// not behind a pseudonym, and not to the outsiders of a channel.
pub fn account_shown(
    account: Option<[u8; 16]>,
    sees_real_name: bool,
    viewer_is_admin: bool,
) -> Option<[u8; 16]> {
    if sees_real_name || viewer_is_admin {
        account
    } else {
        None
    }
}

/// The name one recipient may see: the pseudonym unless they are an admin.
pub fn pick_name(real: &str, alias: &Option<String>, viewer_is_admin: bool) -> String {
    match alias {
        Some(alias) if !viewer_is_admin => alias.clone(),
        _ => real.to_string(),
    }
}

/// A pseudonym for an anonymous channel, unique among the ones in use. Long enough
/// not to come round again: a removal goes by this name, and hides the copies of
/// whoever else once held it.
pub(super) fn mint_pseudonym(taken: &HashMap<UserId, String>) -> String {
    for _ in 0..64 {
        let name = format!("Guest-{:08}", rand::random::<u32>() % 100_000_000);
        if !taken.values().any(|n| n == &name) {
            return name;
        }
    }
    // 64 collisions in a row means the channel is impossibly full; fall back
    // to something unique rather than looping.
    format!("Guest-{}", rand::random::<u32>())
}

/// Whether `name` has the shape `mint_pseudonym` gives. An account may be called
/// `guest-1234`, but stored in lower case: this capital is never an account's.
pub fn is_pseudonym(name: &str) -> bool {
    name.strip_prefix("Guest-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
