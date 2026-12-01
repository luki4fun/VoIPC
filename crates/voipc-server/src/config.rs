use std::net::{SocketAddr, ToSocketAddrs};

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use voipc_protocol::types::{
    ANIMATION_MB, ANIMATION_MB_DEFAULT, ANIMATION_SIDE, ANIMATION_SIDE_DEFAULT,
};

/// Server configuration, loaded from a TOML file. Unknown keys are refused, so
/// a typo (`tcp_fallbak`) stops the start instead of quietly keeping a default,
/// and an older server refuses a newer config rather than half-applying it.
/// 1.x only ever adds keys.
#[derive(Debug, Deserialize)]
// Serialize for the setup page's test only (site_config_tests.rs): the defaults it reads
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Gone since 0.5.0 (the page moved to `tcp_port`); still accepted so an
    /// old file starts.
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) web_port: Option<u16>,

    /// IP address to bind on (default "::", the dual-stack wildcard: one
    /// listener serves IPv6 and IPv4 clients). Use "0.0.0.0" for IPv4 only.
    /// Set this to the public/VPN IP that clients connect to so that QUIC
    /// packets are sent from the correct source address — but note that a
    /// concrete IPv4 address leaves a published AAAA record unanswered, and
    /// a browser fails on that where the native client still works.
    #[serde(default = "default_host")]
    pub host: String,

    /// TCP port serving the browser client's page (HTTPS, HTTP/2) and, with
    /// `tcp_fallback`, the tunnel for clients that cannot reach UDP.
    #[serde(default = "default_tcp_port")]
    pub tcp_port: u16,

    /// UDP port of the QUIC endpoint every client connects to (native
    /// clients directly, browsers via the page). Keep it equal to `tcp_port`
    /// so one `host:port` reaches both.
    #[serde(default = "default_udp_port")]
    pub udp_port: u16,

    /// Maximum concurrent users.
    #[serde(default = "default_max_users")]
    pub max_users: u32,

    /// How many connections one IP address may hold at once.
    ///
    /// Not the same as users: a browser client holds two (the page and its
    /// QUIC session or TCP tunnel), a native client one. The default allows sixteen browser
    /// users behind one address, because that is what a household, an office
    /// or a school looks like from here — and being refused for sharing a NAT
    /// with your friends is worse than the dial-and-drop loop this bounds,
    /// which `CONNECT_BURST` is the real answer to. Each 32 above the first also
    /// adds a share of handshakes and connects a second for that address
    /// (`ConnLimits::new`), for a relay many reach through one carrier's address.
    #[serde(default = "default_max_connections_per_ip")]
    pub max_connections_per_ip: u32,

    /// While the lobby holds at most this many, an app showing its list hears each
    /// join and leave there by name; past it, only how many (protocol v25). Each one told
    /// is a message to every watcher, so on a big relay the list comes in pages instead.
    #[serde(default = "default_live_lobby")]
    pub live_lobby: u32,

    /// Let clients that cannot reach the QUIC endpoint — because something
    /// between them and this server drops UDP — tunnel the whole session,
    /// control, voice and video, through a WebSocket on `tcp_port`
    /// (`GET /voipc` over TLS ALPN `http/1.1`, which the relay offers anyway
    /// for files; with this off, that path answers 403).
    /// Clients try QUIC first and fall back by themselves. Off by default:
    /// TCP stalls on every lost packet, so it is for hosts whose UDP is blocked.
    /// Native clients dial the port they were given over TCP as well, so
    /// they need `tcp_port == udp_port` (the default).
    #[serde(default)]
    pub tcp_fallback: bool,

    /// The group epoch key for text channels and voice rooms (docs/GROUP-KEY.md), read at
    /// start: on, the relay keys every group that way and refuses the old paths; off, it
    /// keeps them and refuses the key's messages, and still serves the history the key
    /// kept, read-only. On by default; `group_key = false` turns it off.
    #[serde(default = "default_group_key")]
    pub group_key: bool,

    /// Path to TLS certificate file (PEM).
    pub cert_path: String,

    /// Path to TLS private key file (PEM).
    pub key_path: String,

    /// Token that turns a session into a server admin (`AdminLogin`).
    /// Unset: a random token is generated at startup and written to the log.
    /// With accounts on, it only claims the first admin account (see
    /// `accounts.rs`).
    #[serde(default)]
    pub admin_token: Option<String>,

    /// Opt-in accounts (`[accounts]`). Off by default: no database is made.
    #[serde(default)]
    pub accounts: AccountsConfig,

    /// The encrypted file cache (`[files]`). On by default, with caps.
    #[serde(default)]
    pub files: FilesConfig,

    /// The server's emotes and stickers (`[emotes]`). On by default, empty
    /// until an admin adds some.
    #[serde(default)]
    pub emotes: EmotesConfig,

    /// The relay updating itself from the GitHub releases (`[update]`, 1.6).
    /// Off by default.
    #[serde(default)]
    pub update: UpdateConfig,

    /// What screen shares may cost this relay (`[media]`, 1.14).
    #[serde(default)]
    pub media: MediaConfig,

    /// The media edges this relay places viewers of big shares on (`[pool]`, 1.15). None
    /// by default.
    #[serde(default)]
    pub pool: PoolConfig,
}

/// `[pool]`: media edges, each a `voipc-server -c edge.toml edge` process that links to
/// this relay and carries viewers of a share, so a share with thousands of viewers costs
/// this relay one copy per edge instead of one per viewer. Off while `edges` is empty: the
/// edges' path is then not served at all.
#[derive(Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
pub struct PoolConfig {
    /// `name = "secret"`, the same pair as the edge's edge.toml. The name is what the
    /// admin's Load view shows; the secret proves the edge, and seals the tickets viewers
    /// show it.
    pub edges: std::collections::BTreeMap<String, String>,
    /// The first this many viewers of each share stay on this relay, which is no farther
    /// away than an edge.
    pub local_first: u32,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            edges: Default::default(),
            local_first: 8,
        }
    }
}

/// The names, never the secrets: a config printed into a log or a bug report gives no
/// edge away.
impl std::fmt::Debug for PoolConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolConfig")
            .field(
                "edges",
                &self
                    .edges
                    .keys()
                    .map(|name| (name, "<secret>"))
                    .collect::<std::collections::BTreeMap<_, _>>(),
            )
            .field("local_first", &self.local_first)
            .finish()
    }
}

/// The most characters an edge's name has: it is shown, logged and sent in every hello.
pub const MAX_EDGE_NAME: usize = 32;
/// The fewest characters an edge's secret has (`openssl rand -base64 32` gives 44).
pub const MIN_EDGE_SECRET: usize = 32;

/// An edge's name as `[pool] edges` takes it: 1 to `MAX_EDGE_NAME` of `a-z`, `0-9` and `-`.
pub fn edge_name_ok(name: &str) -> bool {
    (1..=MAX_EDGE_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `[media]`: what screen shares may cost this relay. One HD viewer is about 7.5 Mbit/s
/// out, so a 1 Gbit port carries about 130 of them, whichever shares they watch.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
pub struct MediaConfig {
    /// Viewers of one share: one more is told it is full.
    pub share_viewers: u32,
    /// Video this relay sends, all shares together (Mbit/s), counted at what each share's
    /// resolution may send, not at what it sends now: a still screen sends little until it moves.
    pub video_egress_mbit: u32,
    /// People in a voice room that names no limit of its own (0: none). Each joiner trades
    /// keys with every member, and every voice packet goes to each: 250 is a 15 s join.
    /// Routed (proximity) rooms send each packet only to who is near and keep no such cap.
    pub voice_room: u32,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            share_viewers: 100,
            video_egress_mbit: 1000,
            voice_room: 250,
        }
    }
}

/// Whether guests may stay when the relay has accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default, clap::ValueEnum)]
#[cfg_attr(test, derive(serde::Serialize))]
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
#[cfg_attr(test, derive(serde::Serialize))]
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
#[cfg_attr(test, derive(serde::Serialize))]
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

/// `[files]`: blobs of files posted in chat, which members' clients seal
/// before they upload them, so the relay holds ciphertext it has no key for.
/// A blob is kept while it is fetched, and never longer than `max_age_hours`
/// after it arrived; a member who has the file uploads it again when someone
/// asks after that. Everything here is wiped when the relay starts.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
pub struct FilesConfig {
    pub enabled: bool,
    /// Largest blob (MiB). A blob is the file, deflated where that helps,
    /// plus 32 bytes and 16 more per 64 KiB. Files go up to 64 MiB, so this
    /// goes up to 65, which carries every one of them.
    pub max_size_mb: u32,
    /// A blob nobody fetched for this long is deleted.
    pub cache_mins: u32,
    /// A blob is deleted this long after it arrived, however often it is
    /// fetched: otherwise anyone holding its id could keep it here for ever.
    pub max_age_hours: u32,
    /// All blobs together (MiB). When full, the least recently used goes.
    pub max_total_mb: u32,
    /// Per connection and per address (an IPv6 /64): a guest can reconnect
    /// for a fresh connection budget, not a fresh address.
    pub upload_mb_per_hour: u32,
    pub download_mb_per_hour: u32,
    /// Relative to the working directory (`/data` in the container). Only
    /// blob files are wiped from it at start, never anything else there.
    pub dir: String,
    /// How members' apps keep a moving picture posted here: fitted into this
    /// many pixels a side, and at most this many MiB of its frames (more:
    /// choppier). Sent to the apps, which hold them to the same ranges.
    pub animation_side: u32,
    pub animation_mb: u32,
}

impl Default for FilesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_size_mb: 10,
            cache_mins: 30,
            max_age_hours: 24,
            max_total_mb: 1024,
            upload_mb_per_hour: 200,
            download_mb_per_hour: 2000,
            dir: "files".into(),
            animation_side: ANIMATION_SIDE_DEFAULT,
            animation_mb: ANIMATION_MB_DEFAULT,
        }
    }
}

/// `[emotes]`: the server's emotes and stickers, which its admins add in the
/// app. Kept in `dir` across restarts as the files came; the relay never
/// decodes them (emotes.rs). Members' apps fetch every one, so the total is
/// what each member downloads once.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
pub struct EmotesConfig {
    pub enabled: bool,
    /// Largest emote file (KiB), and largest sticker file.
    pub max_emote_kb: u32,
    pub max_sticker_kb: u32,
    /// All of them together (MiB), held in memory.
    pub max_total_mb: u32,
    /// Relative to the working directory (`/data` in the container); never
    /// `[files] dir` or inside it, which is wiped at every start.
    pub dir: String,
}

impl Default for EmotesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_emote_kb: 256,
            max_sticker_kb: 512,
            max_total_mb: 32,
            dir: "emotes".into(),
        }
    }
}

/// `[update]`: the relay replaces its own binary with a newer signed release
/// of the same major version, and restarts into it (update.rs).
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    pub enabled: bool,
    /// Minutes between this relay first seeing a release and taking it.
    pub delay_minutes: u32,
    /// Follow the release candidates' feed, which carries the finals too.
    pub release_candidates: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            delay_minutes: 5,
            release_candidates: false,
        }
    }
}

/// Whether two directories are one, or one is inside the other, by their
/// names as given (`./a` is `a`).
fn nested(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        std::path::Path::new(s.trim())
            .components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect::<std::path::PathBuf>()
    };
    let (a, b) = (norm(a), norm(b));
    a.starts_with(&b) || b.starts_with(&a)
}

impl ServerConfig {
    /// Numbers that would make the server look up but not work: refused at
    /// the start, where the operator sees why (1.0 audit H1-06).
    pub fn validate(&self) -> Result<()> {
        if self.max_users == 0 {
            return Err(anyhow!("max_users must be at least 1"));
        }
        if self.max_connections_per_ip < 2 {
            return Err(anyhow!(
                "max_connections_per_ip must be at least 2 (a browser holds two connections)"
            ));
        }
        if self.accounts.mode != AccountsMode::Off {
            let url = &self.accounts.public_url;
            if !url.is_empty() {
                let host = url.strip_prefix("https://").unwrap_or_default();
                if host.is_empty() || host.contains('/') {
                    return Err(anyhow!(
                        "[accounts] public_url must be like https://voice.example.org:9987, with no path or trailing slash: {url}"
                    ));
                }
            }
            if self.accounts.password_sign_ins_per_15min == 0 {
                return Err(anyhow!(
                    "[accounts] password_sign_ins_per_15min must be at least 1: with 0, no new device signs in"
                ));
            }
            if self.accounts.signups_per_hour == 0 {
                return Err(anyhow!("[accounts] signups_per_hour must be at least 1"));
            }
            if self.accounts.quota_mb == 0 {
                return Err(anyhow!("[accounts] quota_mb must be at least 1: with 0, a new account's vault cannot be stored"));
            }
            if self.accounts.retention_days == 0 {
                return Err(anyhow!("[accounts] retention_days must be at least 1: with 0, a kept message expires as it arrives"));
            }
            if self.accounts.kept_window == 0 {
                return Err(anyhow!("[accounts] kept_window must be at least 1: with 0, a channel has nothing to read back"));
            }
            if self.accounts.modlog_days == 0 {
                return Err(anyhow!("[accounts] modlog_days must be at least 1: with 0, the sweep empties the moderation log"));
            }
        }
        let f = &self.files;
        if f.enabled {
            if !(1..=65).contains(&f.max_size_mb) {
                return Err(anyhow!(
                    "[files] max_size_mb must be 1 to 65: files go up to 64 MiB, a little more sealed"
                ));
            }
            if f.cache_mins == 0 {
                return Err(anyhow!("[files] cache_mins must be at least 1"));
            }
            if (f.max_age_hours as u64) * 60 < f.cache_mins as u64 {
                return Err(anyhow!(
                    "[files] max_age_hours must be at least cache_mins: a blob would go before it could be fetched again"
                ));
            }
            for (key, mb) in [
                ("max_total_mb", f.max_total_mb),
                ("upload_mb_per_hour", f.upload_mb_per_hour),
                ("download_mb_per_hour", f.download_mb_per_hour),
            ] {
                if mb < f.max_size_mb {
                    return Err(anyhow!(
                        "[files] {key} must be at least max_size_mb: a file of the largest size would never fit"
                    ));
                }
            }
            if f.dir.trim().is_empty() {
                return Err(anyhow!("[files] dir must name a directory"));
            }
            if !ANIMATION_SIDE.contains(&f.animation_side)
                || !ANIMATION_MB.contains(&f.animation_mb)
            {
                return Err(anyhow!(
                    "[files] animation_side must be {} to {}, and animation_mb {} to {}: the apps hold them to that",
                    ANIMATION_SIDE.start(),
                    ANIMATION_SIDE.end(),
                    ANIMATION_MB.start(),
                    ANIMATION_MB.end()
                ));
            }
        }
        let e = &self.emotes;
        if e.enabled {
            // The apps read an emote's file as one answer of at most 1 MiB
            if !(1..=1024).contains(&e.max_emote_kb) || !(1..=1024).contains(&e.max_sticker_kb) {
                return Err(anyhow!(
                    "[emotes] max_emote_kb and max_sticker_kb must be 1 to 1024"
                ));
            }
            if !(1..=1024).contains(&e.max_total_mb) {
                return Err(anyhow!(
                    "[emotes] max_total_mb must be 1 to 1024: they are held in memory"
                ));
            }
            if e.dir.trim().is_empty() {
                return Err(anyhow!("[emotes] dir must name a directory"));
            }
            if nested(&e.dir, &self.files.dir) {
                return Err(anyhow!(
                    "[emotes] dir must not be [files] dir, nor inside it or around it: that one is wiped at every start"
                ));
            }
        }
        let pool = &self.pool;
        if !pool.edges.is_empty() {
            let mut secrets = std::collections::HashSet::new();
            for (name, secret) in &pool.edges {
                if !edge_name_ok(name) {
                    return Err(anyhow!(
                        "[pool] edges: the name {name:?} must be 1 to {MAX_EDGE_NAME} of a-z, 0-9 and -"
                    ));
                }
                if secret.chars().count() < MIN_EDGE_SECRET {
                    return Err(anyhow!(
                        "[pool] edges: the secret of {name} must be at least {MIN_EDGE_SECRET} characters (openssl rand -base64 32)"
                    ));
                }
                if !secrets.insert(secret) {
                    return Err(anyhow!(
                        "[pool] edges: {name} has the secret of another edge; each edge needs its own"
                    ));
                }
            }
            if pool.local_first > self.media.share_viewers {
                return Err(anyhow!(
                    "[pool] local_first ({}) must be at most [media] share_viewers ({}): viewers this relay keeps would be refused",
                    pool.local_first,
                    self.media.share_viewers
                ));
            }
        }
        if self.update.enabled && !crate::update::SUPPORTED {
            return Err(anyhow!(
                "[update] enabled needs the linux-x86_64 build: there is no official build of this one to update to"
            ));
        }
        Ok(())
    }

    /// Bind address for `port`.
    ///
    /// `host` may be a bare IPv6 literal (`"::"`), which needs brackets
    /// before it parses as a `SocketAddr`, so go through `ToSocketAddrs`
    /// rather than formatting `host:port` into a string.
    pub fn bind_addr(&self, port: u16) -> Result<SocketAddr> {
        (self.host.as_str(), port)
            .to_socket_addrs()
            .with_context(|| format!("invalid bind address {}:{port}", self.host))?
            .next()
            .ok_or_else(|| anyhow!("{} resolves to no address", self.host))
    }
}

fn default_host() -> String {
    "::".into()
}

fn default_tcp_port() -> u16 {
    9987
}

fn default_udp_port() -> u16 {
    9987
}

fn default_max_users() -> u32 {
    64
}

fn default_max_connections_per_ip() -> u32 {
    32
}

fn default_live_lobby() -> u32 {
    2000
}

fn default_group_key() -> bool {
    true
}

/// `text` read as a TOML file of `T` (server.toml, edge.toml), or what is wrong with it:
/// where, and toml's word for why. Never the line itself, which toml's own message quotes:
/// a mistyped `secret` in edge.toml, or an `admin_token` or `[pool] edges` line here, would
/// print a secret, and under systemd into the journal.
pub fn parse<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    toml::from_str(text).map_err(|e| {
        let at = e
            .span()
            .and_then(|span| text.get(..span.start))
            .map(|before| {
                let line = before.matches('\n').count() + 1;
                let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
                format!("line {line}, column {column}: ")
            })
            .unwrap_or_default();
        anyhow!("{at}{}", e.message())
    })
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            web_port: None,
            host: default_host(),
            tcp_port: default_tcp_port(),
            udp_port: default_udp_port(),
            max_users: default_max_users(),
            max_connections_per_ip: default_max_connections_per_ip(),
            live_lobby: default_live_lobby(),
            tcp_fallback: false,
            group_key: default_group_key(),
            cert_path: "certs/server.crt".into(),
            key_path: "certs/server.key".into(),
            admin_token: None,
            accounts: AccountsConfig::default(),
            files: FilesConfig::default(),
            media: MediaConfig::default(),
            emotes: EmotesConfig::default(),
            update: UpdateConfig::default(),
            pool: PoolConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_pictures_are_kept_within_the_ranges_the_apps_hold_them_to() {
        let mut c = ServerConfig::default();
        assert!(c.validate().is_ok());
        c.files.animation_side = 100;
        assert!(c.validate().is_err());
        c.files.animation_side = 2560;
        c.files.animation_mb = 513;
        assert!(c.validate().is_err());
        // What an app does with a relay's numbers, whatever they are
        let sent = voipc_protocol::types::FileLimits {
            max_bytes: 0,
            animation_side: u32::MAX,
            animation_mb: 0,
        };
        assert_eq!(sent.animation(), (2560, 16));
    }

    #[test]
    fn the_emotes_dir_is_never_the_files_dir_nor_inside_or_around_it() {
        let with = |files: &str, emotes: &str| {
            let mut c = ServerConfig::default();
            c.files.dir = files.into();
            c.emotes.dir = emotes.into();
            c.validate()
        };
        assert!(with("files", "emotes").is_ok());
        assert!(with("files", "files2").is_ok());
        for (files, emotes) in [
            ("files", "files"),
            ("files", "files/emotes"),
            ("./files", "files"),
            ("data/files", "data"),
        ] {
            assert!(with(files, emotes).is_err(), "{files} / {emotes}");
        }
    }

    #[test]
    fn default_config_values() {
        let config = ServerConfig::default();
        assert_eq!(config.tcp_port, 9987);
        assert_eq!(config.udp_port, 9987);
        assert_eq!(config.max_users, 64);
        assert_eq!(config.max_connections_per_ip, 32);
        assert!(!config.tcp_fallback, "the TCP fallback is opt-in");
        assert!(config.group_key, "the group key is on by default");
    }

    #[test]
    fn config_toml_deserialization() {
        // web_port is gone since 0.5.0; a 0.4 config file must still load
        let toml = r#"
            tcp_port = 1234
            udp_port = 5678
            web_port = 0
            max_users = 128
            cert_path = "test.crt"
            key_path = "test.key"
        "#;
        let config: ServerConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.tcp_port, 1234);
        assert_eq!(config.udp_port, 5678);
        assert_eq!(config.max_users, 128);
        assert_eq!(config.cert_path, "test.crt");
        assert!(!config.tcp_fallback);

        let config: ServerConfig =
            toml::from_str("tcp_fallback = true\ncert_path = \"c\"\nkey_path = \"k\"").unwrap();
        assert!(config.tcp_fallback);
        assert!(
            config.group_key,
            "a file that does not name it gets the default"
        );

        let config: ServerConfig =
            toml::from_str("group_key = false\ncert_path = \"c\"\nkey_path = \"k\"").unwrap();
        assert!(!config.group_key, "the switch still turns it off");
    }

    #[test]
    fn accounts_are_off_by_default_and_refuse_typos() {
        let config = ServerConfig::default();
        assert_eq!(
            config.accounts.mode,
            AccountsMode::Off,
            "no database unless asked for"
        );
        let config: ServerConfig = toml::from_str(
            "cert_path = \"c\"\nkey_path = \"k\"\n[accounts]\nmode = \"optional\"\nregistration = \"open\"\ndatabase = \"postgres://x/y\"",
        )
        .unwrap();
        assert_eq!(config.accounts.mode, AccountsMode::Optional);
        assert_eq!(config.accounts.registration, RegistrationMode::Open);
        assert_eq!(config.accounts.database, "postgres://x/y");
        assert!(config.accounts.cloud, "the rest keep their defaults");
        let typo = toml::from_str::<ServerConfig>(
            "cert_path = \"c\"\nkey_path = \"k\"\n[accounts]\nmod = \"optional\"",
        );
        assert!(typo.is_err(), "an unknown key fails the start");
        let top = toml::from_str::<ServerConfig>(
            "cert_path = \"c\"\nkey_path = \"k\"\ntcp_fallbak = true",
        );
        assert!(
            top.unwrap_err().to_string().contains("tcp_fallbak"),
            "a top-level typo fails the start, by name"
        );
    }

    /// H1-06: numbers that would leave a server up but broken stop the start.
    #[test]
    fn numbers_that_would_break_the_server_are_refused() {
        assert!(ServerConfig::default().validate().is_ok());
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
                .unwrap()
        };
        let quota = parse("[accounts]\nmode = \"optional\"\nquota_mb = 0");
        assert!(quota
            .validate()
            .unwrap_err()
            .to_string()
            .contains("quota_mb"));
        let retention = parse("[accounts]\nmode = \"optional\"\nretention_days = 0");
        assert!(retention
            .validate()
            .unwrap_err()
            .to_string()
            .contains("retention_days"));
        let window = parse("[accounts]\nmode = \"optional\"\nkept_window = 0");
        assert!(window
            .validate()
            .unwrap_err()
            .to_string()
            .contains("kept_window"));
        let defaults = parse("[accounts]\nmode = \"optional\"");
        assert_eq!(defaults.accounts.kept_window, 10_000);
        assert_eq!(defaults.accounts.kept_seats, 5000);
        assert!(parse("[accounts]\nmode = \"optional\"\nkept_seats = 0")
            .validate()
            .is_ok());
        let off = parse("[accounts]\nquota_mb = 0");
        assert!(off.validate().is_ok(), "no accounts, no quota to mind");
        assert!(parse("max_users = 0").validate().is_err());
        assert!(parse("max_connections_per_ip = 1").validate().is_err());
    }

    #[test]
    fn unclaimed_days_defaults_to_90_and_an_old_config_parses() {
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
                .unwrap()
        };
        let old = parse("[accounts]\nmode = \"optional\"\ndatabase = \"sqlite://voipc.db\"");
        assert_eq!(old.accounts.unclaimed_days, 90);
        old.validate().unwrap();
        let never = parse("[accounts]\nmode = \"optional\"\nunclaimed_days = 0");
        assert_eq!(never.accounts.unclaimed_days, 0);
        never.validate().unwrap();
    }

    #[test]
    fn archive_days_defaults_to_keeping_and_a_mistyped_key_is_refused() {
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
        };
        let old = parse("[accounts]\nmode = \"optional\"").unwrap();
        assert_eq!(old.accounts.archive_days, 0);
        old.validate().unwrap();
        let days = parse("[accounts]\nmode = \"optional\"\narchive_days = 400").unwrap();
        assert_eq!(days.accounts.archive_days, 400);
        days.validate().unwrap();
        assert!(parse("[accounts]\nmode = \"optional\"\narchive_day = 400").is_err());
    }

    #[test]
    fn modlog_days_zero_is_refused() {
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
                .unwrap()
        };
        let zero = parse("[accounts]\nmode = \"optional\"\nmodlog_days = 0");
        assert!(zero
            .validate()
            .unwrap_err()
            .to_string()
            .contains("modlog_days"));
        // The rest of the same config is fine: it is the zero that stops the start
        let one = parse("[accounts]\nmode = \"optional\"\nmodlog_days = 1");
        assert!(one.validate().is_ok());
        assert_eq!(ServerConfig::default().accounts.modlog_days, 180);
    }

    #[test]
    fn password_sign_ins_are_a_setting_and_never_zero() {
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!(
                "cert_path = \"c\"\nkey_path = \"k\"\n[accounts]\nmode = \"optional\"\n{extra}"
            ))
            .unwrap()
        };
        assert_eq!(
            ServerConfig::default().accounts.password_sign_ins_per_15min,
            1000
        );
        let raised = parse("password_sign_ins_per_15min = 20000");
        raised.validate().unwrap();
        assert_eq!(
            crate::accounts::l4f_config(&raised.accounts, [0; 16]).login_per_15min_global,
            20000
        );
        let zero = parse("password_sign_ins_per_15min = 0");
        assert!(zero
            .validate()
            .unwrap_err()
            .to_string()
            .contains("password_sign_ins_per_15min"));
    }

    #[test]
    fn files_are_on_by_default_with_caps_and_refuse_typos() {
        let config = ServerConfig::default();
        assert!(config.files.enabled);
        assert_eq!(config.files.max_size_mb, 10);
        assert_eq!(config.files.cache_mins, 30);
        assert_eq!(config.files.max_age_hours, 24);
        assert_eq!(config.files.max_total_mb, 1024);
        assert_eq!(config.files.dir, "files");
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
        };
        let off = parse("[files]\nenabled = false").unwrap();
        assert!(!off.files.enabled);
        assert_eq!(off.files.max_size_mb, 10, "the rest keep their defaults");
        assert!(
            parse("[files]\nmax_size = 5").is_err(),
            "a typo fails the start"
        );

        let refused = |extra: &str| parse(extra).unwrap().validate().unwrap_err().to_string();
        assert!(refused("[files]\nmax_size_mb = 0").contains("max_size_mb"));
        assert!(refused("[files]\nmax_size_mb = 66").contains("max_size_mb"));
        assert!(parse("[files]\nmax_size_mb = 65\nmax_total_mb = 65")
            .unwrap()
            .validate()
            .is_ok());
        assert!(refused("[files]\ncache_mins = 0").contains("cache_mins"));
        assert!(refused("[files]\ncache_mins = 120\nmax_age_hours = 1").contains("max_age_hours"));
        assert!(refused("[files]\nmax_total_mb = 5").contains("max_total_mb"));
        assert!(refused("[files]\nupload_mb_per_hour = 5").contains("upload_mb_per_hour"));
        assert!(refused("[files]\ndownload_mb_per_hour = 5").contains("download_mb_per_hour"));
        assert!(refused("[files]\ndir = \" \"").contains("dir"));
        let off = parse("[files]\nenabled = false\nmax_size_mb = 0").unwrap();
        assert!(off.validate().is_ok(), "no cache, no caps to mind");
    }

    #[test]
    fn self_update_is_off_by_default_and_refuses_typos() {
        let config = ServerConfig::default();
        assert!(!config.update.enabled);
        assert_eq!(config.update.delay_minutes, 5);
        assert!(!config.update.release_candidates);
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
        };
        let on = parse("[update]\nenabled = true\ndelay_minutes = 30\nrelease_candidates = true")
            .unwrap();
        assert!(on.update.enabled && on.update.release_candidates);
        assert_eq!(on.update.delay_minutes, 30);
        assert!(
            parse("[update]\ndelay = 5").is_err(),
            "a typo fails the start"
        );
        assert_eq!(
            on.validate().is_ok(),
            crate::update::SUPPORTED,
            "only the linux-x86_64 build has an official build to update to"
        );
    }

    #[test]
    fn the_pool_is_off_by_default_and_refuses_typos() {
        let config = ServerConfig::default();
        assert!(config.pool.edges.is_empty(), "no edges unless named");
        assert_eq!(config.pool.local_first, 8);
        let parse = |extra: &str| {
            toml::from_str::<ServerConfig>(&format!("cert_path = \"c\"\nkey_path = \"k\"\n{extra}"))
        };
        let on = parse(&format!(
            "[pool]\nlocal_first = 4\n[pool.edges]\ne1 = \"{}\"\nedge-2 = \"{}\"",
            "a".repeat(32),
            "b".repeat(44)
        ))
        .unwrap();
        on.validate().unwrap();
        assert_eq!(on.pool.local_first, 4);
        assert_eq!(on.pool.edges.keys().collect::<Vec<_>>(), ["e1", "edge-2"]);
        let inline = parse(&format!(
            "[pool]\nedges = {{ e1 = \"{}\" }}",
            "a".repeat(32)
        ))
        .unwrap();
        assert_eq!(inline.pool.edges.len(), 1);
        assert_eq!(inline.pool.local_first, 8, "the rest keep their defaults");
        assert!(
            parse("[pool]\nlocal_frist = 4").is_err(),
            "a typo fails the start"
        );
    }

    #[test]
    fn an_edge_needs_a_plain_name_and_a_long_secret_of_its_own() {
        let with = |edges: &[(&str, String)], local_first: u32| {
            let mut c = ServerConfig::default();
            c.pool.edges = edges
                .iter()
                .map(|(n, s)| (n.to_string(), s.clone()))
                .collect();
            c.pool.local_first = local_first;
            c.validate()
        };
        let long = |c: char| c.to_string().repeat(32);
        assert!(with(&[("e1", long('a')), ("e-2", long('b'))], 8).is_ok());
        assert!(with(&[(&"e".repeat(32), long('a'))], 8).is_ok());
        for name in ["", "E1", "e_1", "e.1", "é1", &"e".repeat(33)] {
            let err = with(&[(name, long('a'))], 8).unwrap_err().to_string();
            assert!(err.contains("name"), "{name:?}: {err}");
        }
        let short = with(&[("e1", "a".repeat(31))], 8).unwrap_err().to_string();
        assert!(short.contains("at least 32"), "{short}");
        let shared = with(&[("e1", long('a')), ("e2", long('a'))], 8)
            .unwrap_err()
            .to_string();
        assert!(shared.contains("its own"), "{shared}");
        let beyond = with(&[("e1", long('a'))], 101).unwrap_err().to_string();
        assert!(beyond.contains("share_viewers"), "{beyond}");
        assert!(
            with(&[], 101).is_ok(),
            "without edges local_first means nothing"
        );
    }

    #[test]
    fn a_printed_config_shows_no_edge_secret() {
        let mut c = ServerConfig::default();
        c.pool
            .edges
            .insert("e1".into(), "the-secret-of-edge-one-0123456789".into());
        let printed = format!("{c:?}");
        assert!(printed.contains("e1"), "{printed}");
        assert!(printed.contains("<secret>"), "{printed}");
        assert!(!printed.contains("the-secret"), "{printed}");
    }

    /// toml's own message quotes the line it stopped on: a server.toml mistyped in a secret's
    /// line would print the secret, and under systemd into the journal.
    #[test]
    fn a_mistyped_server_toml_says_where_and_never_shows_a_secret() {
        let secret = "TOPSECRET-of-edge-one-0123456789";
        for text in [
            format!("cert_path = \"c\"\n[pool]\nedges = {{ e1 = \"{secret} }}\n"),
            format!("cert_path = \"c\"\n[pool]\nedges = {{ e1 = {secret} }}\n"),
            format!("cert_path = \"c\"\nadmin_token = \"{secret}\n"),
        ] {
            let error = format!("{:#}", parse::<ServerConfig>(&text).unwrap_err());
            assert!(!error.contains("TOPSECRET"), "{error}");
            assert!(error.contains("line "), "{error}");
        }
        // What is fine still reads
        let good = format!(
            "cert_path = \"c\"\nkey_path = \"k\"\n[pool]\nedges = {{ e1 = \"{secret}\" }}\n"
        );
        assert_eq!(
            parse::<ServerConfig>(&good).unwrap().pool.edges["e1"],
            secret
        );
    }

    #[test]
    fn bind_addr_handles_bare_ipv6_literals() {
        let mut config = ServerConfig::default();
        assert_eq!(config.host, "::");
        // "::9987" does not parse as a SocketAddr — the bracketless host must
        // still bind, or the dual-stack default refuses to start.
        assert_eq!(config.bind_addr(9987).unwrap().to_string(), "[::]:9987");

        config.host = "0.0.0.0".into();
        assert_eq!(config.bind_addr(9987).unwrap().to_string(), "0.0.0.0:9987");
    }
}
