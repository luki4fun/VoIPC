//! `[accounts]` in server.toml: what the relay's accounts run with (the database, sign-up,
//! the kept log's window, the sweeps' days).

use serde::Deserialize;

/// Whether guests may stay when the relay has accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
#[serde(rename_all = "lowercase")]
pub enum AccountsMode {
    /// No accounts, no database: the relay as it always was.
    #[default]
    Off,
    /// Accounts for whoever wants one; guests (with a #tag) still welcome.
    Optional,
    /// Everybody signs in.
    Required,
}

/// Who may make an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
#[serde(rename_all = "lowercase")]
pub enum RegistrationMode {
    /// Anyone, behind a proof of work their client solves.
    Open,
    /// With an admin's invite code.
    #[default]
    Invite,
    /// Only with a code an admin made for that one name.
    Closed,
}

/// `[accounts]`. Unknown keys are refused, so a typo fails the start instead
/// of quietly keeping a default.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(any(test, feature = "test-support"), derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
pub struct AccountsConfig {
    pub mode: AccountsMode,
    /// `sqlite://voipc.db` (a file next to the server) or `postgres://…`.
    pub database: String,
    pub registration: RegistrationMode,
    /// Members may keep an encrypted copy of their messages on the relay.
    pub cloud: bool,
    /// How long a stored message stays at most.
    pub retention_days: u32,
    /// How long the moderation log keeps a row, whatever happened to the
    /// accounts it names.
    pub modlog_days: u32,
    /// Per account: the vault and stored messages together.
    pub quota_mb: u32,
    /// How many messages a channel keeps: a copy goes for good once this many newer ones
    /// have stood there three days and have three days left, so a flood cleaned up in time
    /// takes nothing. Direct conversations have no such limit. Lower it on a big server: keys
    /// grow with this, and lowering it later only takes more.
    pub kept_window: u32,
    /// How many accounts a channel keeps messages for: 0 for no limit. Half of them take a
    /// seat by following; the rest by asking, or by a first post there.
    pub kept_seats: u32,
    /// The master key (seals second-factor secrets). Made on first start,
    /// readable by the server's user only; `VOIPC_ACCOUNTS_KEY` wins over it.
    /// Back it up: without it nobody's two-factor codes work.
    pub key_file: String,
    /// This relay's web address (`https://voice.example.org:9987`), with a
    /// certificate browsers accept: where a provider (Discord, Google) sends a
    /// sign-in back. Empty: no sign-in with a provider. Each provider also needs
    /// its application's `VOIPC_OAUTH_<PROVIDER>_ID` and `_SECRET` in the environment.
    pub public_url: String,
    /// Connections to the database at most. Each sign-in is a few writes, and a write waits
    /// for the database's disk: a relay of tens of thousands coming back after a restart
    /// signs in as fast as this many writes at once go. Postgres' own `max_connections` (100
    /// by default) has to hold it, and everything else that uses that database.
    pub db_connections: u32,
    /// Sign-ins with a password, everyone together, per 15 minutes: how a new device signs in
    /// (a remembered one signs with its key and is not counted). It holds off guessing spread
    /// over many addresses; once spent, nobody signs in a new device until the window ends.
    /// Raise it for a move or a big first evening.
    pub password_sign_ins_per_15min: u32,
    /// New accounts an hour at most. A move from another service can want more.
    pub signups_per_hour: u32,
    /// How long an account a move from Discord made waits for someone to open it. 0: for
    /// good, so a mistyped 0 cannot wipe an import.
    pub unclaimed_days: u32,
    /// How long what came from Discord is kept, by when it was written. 0: until someone
    /// removes it, since an owner moved for the history and an expiry cannot be undone.
    pub archive_days: u32,
}

/// `[accounts] db_connections`, unless set.
pub const DB_CONNECTIONS: u32 = 32;

impl Default for AccountsConfig {
    fn default() -> Self {
        Self {
            mode: AccountsMode::Off,
            database: "sqlite://voipc.db".into(),
            registration: RegistrationMode::Invite,
            cloud: true,
            retention_days: 365,
            modlog_days: 180,
            quota_mb: 50,
            kept_window: 10_000,
            kept_seats: 5000,
            key_file: "voipc-accounts.key".into(),
            public_url: String::new(),
            db_connections: DB_CONNECTIONS,
            password_sign_ins_per_15min: 1000,
            signups_per_hour: 60,
            unclaimed_days: 90,
            archive_days: 0,
        }
    }
}
