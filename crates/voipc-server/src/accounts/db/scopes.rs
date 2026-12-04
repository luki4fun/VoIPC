//! The privileges this relay checks: the scopes a group can hand out, and what
//! holding them lets a session do (`Powers`) and count in (`Standing`).

use l4f_accounts::scope::{self, ScopeDef};

/// The privileges this relay checks (1.7). Each is a scope a group (an l4f
/// role) can hand out; `*` holds them all and alone sees behind anonymity.
pub const KICK: &str = "voipc:kick";
pub const BAN: &str = "voipc:ban";
pub const BANS: &str = "voipc:bans";
pub const RESTRICT: &str = "voipc:restrict";
pub const HIDE: &str = "voipc:hide";
pub const REPORTS: &str = "voipc:reports";
pub const MODLOG: &str = "voipc:modlog";
pub const CHANNELS: &str = "voipc:channels";
pub const PROFILES: &str = "voipc:profiles";
pub const MENTION_ALL: &str = "voipc:mention_all";
pub const EMOTES: &str = "voipc:emotes";
pub use voipc_protocol::types::SHARE_HISTORY;
pub(crate) const APP_SCOPES: &[ScopeDef] = &[
    ScopeDef {
        name: MENTION_ALL,
        description: "Call on everybody with @everyone, @here and a group's @&badge",
    },
    ScopeDef {
        name: PROFILES,
        description: "Clear display names and profile pictures of accounts holding no more",
    },
    ScopeDef {
        name: KICK,
        description: "Kick people from the server and from any channel",
    },
    ScopeDef {
        name: BAN,
        description: "Ban people, by address and account, and remove the posts of someone banned",
    },
    ScopeDef {
        name: BANS,
        description:
            "See the ban list, lift bans, ban an account by name, and remove the posts of someone banned",
    },
    ScopeDef {
        name: RESTRICT,
        description: "Mute someone's voice or stop their channel posts for a while",
    },
    ScopeDef {
        name: HIDE,
        description: "Hide a message from its readers, who can still open it",
    },
    ScopeDef {
        name: REPORTS,
        description: "Receive what people report",
    },
    ScopeDef {
        name: MODLOG,
        description: "Read the moderation log",
    },
    ScopeDef {
        name: CHANNELS,
        description: "Change the settings and gates of the channels you can see, and invite people to the one you stand in",
    },
    ScopeDef {
        name: EMOTES,
        description: "Add, rename and remove the server's emotes and stickers",
    },
    ScopeDef {
        name: SHARE_HISTORY,
        description: "Share your own history with newcomers, once you turn that on",
    },
];
/// Before 1.7, the moderator's one scope: what it became. Frozen: a group from
/// then keeps what it granted, and never gains what it did not.
pub(crate) const MODERATE_WAS: &str = "voipc:moderate";
pub(crate) const MODERATE_BECAME: [&str; 3] = [BAN, CHANNELS, KICK];
/// The moderator group of a database made now, sorted as a role keeps them.
pub(crate) const MODERATOR: [&str; 7] = [BAN, CHANNELS, HIDE, KICK, MODLOG, REPORTS, RESTRICT];
pub(crate) const MODERATOR_SAYS: &str =
    "Kick, ban, restrict, hide messages, read the moderation log, take reports and change the channels' settings";
/// What the group said before 1.10.
pub(crate) const MODERATOR_SAID: &str = "Kick, ban and change the channels' settings";

/// What a session may do, one bit per privilege (`UserSession::can`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Powers(u16);

impl Powers {
    pub const KICK: Powers = Powers(1);
    pub const BAN: Powers = Powers(1 << 1);
    pub const BANS: Powers = Powers(1 << 2);
    pub const CHANNELS: Powers = Powers(1 << 3);
    pub const EMOTES: Powers = Powers(1 << 4);
    pub const USERS_READ: Powers = Powers(1 << 5);
    pub const USERS_ADMIN: Powers = Powers(1 << 6);
    pub const ROLES_ADMIN: Powers = Powers(1 << 7);
    pub const RESTRICT: Powers = Powers(1 << 8);

    pub fn of(scopes: &[String]) -> Powers {
        [
            (KICK, Powers::KICK),
            (BAN, Powers::BAN),
            (BANS, Powers::BANS),
            (RESTRICT, Powers::RESTRICT),
            (CHANNELS, Powers::CHANNELS),
            (EMOTES, Powers::EMOTES),
            ("users:read", Powers::USERS_READ),
            ("users:admin", Powers::USERS_ADMIN),
            ("roles:admin", Powers::ROLES_ADMIN),
        ]
        .into_iter()
        .filter(|(s, _)| scope::allowed(scopes, s))
        .fold(Powers::default(), |a, (_, p)| Powers(a.0 | p.0))
    }

    pub fn has(self, p: Powers) -> bool {
        self.0 & p.0 == p.0
    }
}

/// The groups an account counts in, and the badges they show (1.7). A group
/// counts only once its privileges apply (`scope::covers` by the effective
/// scopes), so one waiting for codes neither opens a gated channel nor shows
/// its badge; a group with no privileges always counts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Standing {
    pub groups: Vec<String>,
    pub badges: Vec<String>,
    /// All of them; `badges` is what a row shows. Told only to the account.
    pub my_badges: Vec<String>,
}

/// `*`: every privilege. `allowed` never answers for it (a wildcard is no
/// requirement); `covers` does.
pub fn is_star(scopes: &[String]) -> bool {
    scope::covers(scopes, &["*".to_string()])
}

/// Holds power over others, which spares it from a kick and an address ban.
/// Calling on everybody, taking reports, reading the log and sharing history act
/// on nobody: a helper holding only those can still be kicked.
pub fn holds_power(scopes: &[String]) -> bool {
    scopes
        .iter()
        .any(|s| ![MENTION_ALL, REPORTS, MODLOG, SHARE_HISTORY].contains(&s.as_str()))
}

/// What counts when asking "holds no more than I do": someone who shares is no harder
/// to act on for it.
pub(crate) fn without_share(scopes: &[String]) -> Vec<String> {
    scopes
        .iter()
        .filter(|s| s.as_str() != SHARE_HISTORY)
        .cloned()
        .collect()
}

/// A group that gives nobody power over anyone: nothing, or only sharing what its
/// holder already holds. May start a link, and sit on what the move made.
pub(crate) fn no_power_over_anyone(scopes: &[String]) -> bool {
    scopes.iter().all(|s| s == SHARE_HISTORY)
}

/// The groups of `roles` that count: those whose scopes `scopes` (the account's effective
/// ones) cover. A group a missing second factor withholds counts for nothing, a gate included.
pub(crate) fn counted<'a>(
    roles: &'a [l4f_accounts::model::Role],
    scopes: &[String],
) -> Vec<&'a l4f_accounts::model::Role> {
    roles
        .iter()
        .filter(|r| scope::covers(scopes, &r.scopes))
        .collect()
}
