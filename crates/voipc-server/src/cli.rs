//! The relay's command line: its arguments and subcommands, and the commands that run once
//! and exit (the ban file, the admin shell).

use super::*;
use clap::Parser;

#[derive(Parser)]
#[command(
    name = "voipc-server",
    version,
    about = "VoIPC voice communication server"
)]
pub(super) struct Args {
    /// Path to configuration file (TOML)
    #[arg(short, long)]
    pub(super) config: Option<String>,

    /// Path to TLS certificate file (PEM), overrides config
    #[arg(long)]
    pub(super) cert: Option<String>,

    /// Path to TLS private key file (PEM), overrides config
    #[arg(long)]
    pub(super) key: Option<String>,

    /// TCP port (browser page), overrides config
    #[arg(long)]
    pub(super) tcp_port: Option<u16>,

    /// UDP port (QUIC endpoint for all clients), overrides config
    #[arg(long)]
    pub(super) udp_port: Option<u16>,

    /// Bind address (IP), overrides config
    #[arg(long)]
    pub(super) host: Option<String>,

    /// Path to server settings file (JSON)
    #[arg(long)]
    pub(super) settings: Option<String>,

    /// Path to persistent channels file (JSON)
    #[arg(long)]
    pub(super) channels: Option<String>,

    /// Admin token (overrides config and VOIPC_ADMIN_TOKEN); unset = generated per start
    #[arg(long)]
    pub(super) admin_token: Option<String>,

    /// Turn on the TCP fallback for clients that cannot reach UDP (tcp_fallback)
    #[arg(long)]
    pub(super) tcp_fallback: bool,

    /// Accounts: off, optional or required (overrides `[accounts] mode`)
    #[arg(long, value_enum)]
    pub(super) accounts: Option<config::AccountsMode>,

    /// Accounts database, sqlite://… or postgres://… (overrides `[accounts] database`)
    #[arg(long)]
    pub(super) database: Option<String>,

    #[command(subcommand)]
    pub(super) command: Option<Command>,
}

/// Jobs instead of serving.
#[derive(clap::Subcommand)]
pub(super) enum Command {
    /// Channel presets: list them, or write channels.json from one.
    #[command(subcommand)]
    Channels(presets::ChannelsCommand),
    /// Account administration from the server's own shell.
    #[command(subcommand)]
    Admin(AdminCommand),
    /// The accounts database.
    #[command(subcommand)]
    Db(DbCommand),
    /// The TLS certificate.
    #[command(subcommand)]
    Cert(CertCommand),
    /// Bans that outlive a restart: in the accounts database, or bans.json
    /// without accounts. A running server reads them again within
    /// REVALIDATE_MINUTES.
    #[command(subcommand)]
    Ban(BanCommand),
    /// Exit 0 when this server answers on its TCP port (for container and
    /// service health checks).
    Health,
    /// Run as a media edge of a relay: forward its big screen shares to the
    /// viewers it sends here. Reads edge.toml, named before the command:
    /// `voipc-server -c edge.toml edge`.
    Edge,
}

#[derive(clap::Subcommand)]
pub(super) enum BanCommand {
    /// The bans in force.
    List,
    /// Ban an account by name, or an address (an IPv4 address, or the IPv6 /64
    /// it is in).
    Add {
        #[arg(long, required_unless_present = "ip", conflicts_with = "ip")]
        account: Option<String>,
        #[arg(long)]
        ip: Option<std::net::IpAddr>,
        #[arg(long, default_value = "")]
        reason: String,
        /// Days it lasts; 0 = permanent.
        #[arg(long, default_value_t = 0)]
        days: u32,
    },
    /// Lift a ban by the id `ban list` shows.
    Remove { id: u64 },
}

/// Where a relay without accounts keeps its bans (next to channels.json).
pub(super) const BANS_FILE: &str = "bans.json";

/// Who a ban and a moderation log row say acted, from the command line.
pub(super) const SHELL: &str = "server shell";

pub(super) async fn run_ban(config: &ServerConfig, command: BanCommand) -> Result<()> {
    let mut state = ServerState::new(
        config,
        settings::ServerSettings::default(),
        Vec::new(),
        String::new(),
    );
    if config.accounts.mode == config::AccountsMode::Off {
        state.bans_file = Some(std::path::PathBuf::from(BANS_FILE));
    } else {
        state.accounts = Some(Arc::new(
            accounts::Relay::open(&config.accounts)
                .await
                .context("opening the accounts database")?,
        ));
    }
    bans::load(&state).await.context("reading the bans")?;
    match command {
        BanCommand::List => {
            let plain: std::collections::HashMap<u64, std::net::IpAddr> = state
                .bans
                .iter()
                .filter_map(|e| Some((e.value().id, e.value().addr?)))
                .collect();
            for b in bans::list(&state) {
                let what = match (b.account, plain.get(&b.id)) {
                    (true, _) => "account".to_string(),
                    (false, Some(ip)) => format!("address {ip}"),
                    (false, None) => "address".to_string(),
                };
                let left = b.expires_in_secs.map_or("permanent".to_string(), |s| {
                    format!("{} more hours", s.div_ceil(3600))
                });
                println!(
                    "{}	{what}	{}	{left}	by {}	{}",
                    b.id, b.label, b.by, b.reason
                );
            }
        }
        BanCommand::Add {
            account,
            ip,
            reason,
            days,
        } => {
            let secs = u64::from(days) * 86_400;
            let duration = (days > 0).then(|| Duration::from_secs(secs));
            let reason = if reason.trim().is_empty() {
                "no reason given".to_string()
            } else {
                reason
            };
            let ban = match (account, ip) {
                (Some(name), _) => {
                    let relay = state
                        .accounts
                        .clone()
                        .context("accounts are off: only addresses can be banned")?;
                    let name = name.trim().to_ascii_lowercase();
                    let user = relay
                        .store()
                        .user_by_username(&name)
                        .await?
                        .with_context(|| format!("no account named {name:?}"))?;
                    relay
                        .modlog_put(&accounts::db::modlog::Entry {
                            action: "ban",
                            actor_name: SHELL,
                            target: Some(user.id.0),
                            target_name: &user.username,
                            reason: &reason,
                            detail: &accounts::db::modlog::ban_detail("account", secs),
                            ..Default::default()
                        })
                        .await
                        .context("writing the moderation log")?;
                    bans::add(
                        &state,
                        bans::Target::Account(user.id.0),
                        &user.username,
                        &reason,
                        SHELL,
                        duration,
                    )
                    .await?
                }
                (None, Some(ip)) => {
                    let label = "(from the server shell)";
                    if let Some(relay) = &state.accounts {
                        relay
                            .modlog_put(&accounts::db::modlog::Entry {
                                action: "ban",
                                actor_name: SHELL,
                                target_name: label,
                                reason: &reason,
                                detail: &accounts::db::modlog::ban_detail("address", secs),
                                ..Default::default()
                            })
                            .await
                            .context("writing the moderation log")?;
                    }
                    bans::add(
                        &state,
                        bans::Target::Addr(ip),
                        label,
                        &reason,
                        SHELL,
                        duration,
                    )
                    .await?
                }
                (None, None) => unreachable!("clap requires one"),
            };
            println!(
                "ban {} kept; a running server applies it within {} minutes",
                ban.id,
                accounts::REVALIDATE_MINUTES
            );
        }
        BanCommand::Remove { id } => {
            let halves = bans::with_its_half(&state, id);
            let Some((_, ban)) = halves.first() else {
                anyhow::bail!("no ban {id}");
            };
            if let Some(relay) = &state.accounts {
                relay
                    .modlog_put(&accounts::db::modlog::Entry {
                        action: "unban",
                        actor_name: SHELL,
                        target_name: ban.log_name(),
                        detail: bans::covers(&halves),
                        ..Default::default()
                    })
                    .await
                    .context("writing the moderation log")?;
            }
            for (_, half) in &halves {
                bans::remove(&state, half.id).await?;
                println!("ban {} lifted", half.id);
            }
            println!(
                "a running server lets them in again within {} minutes",
                accounts::REVALIDATE_MINUTES
            );
        }
    }
    Ok(())
}

#[derive(clap::Subcommand)]
pub(super) enum CertCommand {
    /// Print the SHA-256 fingerprint of the certificate (`cert_path`): what an
    /// app shows when it first meets a self-signed server, for users to
    /// compare.
    Fingerprint,
}

#[derive(clap::Subcommand)]
pub(super) enum AdminCommand {
    /// Give an account a role (admin or moderator). It still needs
    /// two-factor codes before the role's rights apply.
    Grant { name: String, role: String },
    /// Take a role away again; the account is signed out everywhere. The last
    /// admin keeps the role.
    Revoke { name: String, role: String },
    /// Remove an account's two-factor and recovery codes, forget its devices
    /// and sign it out everywhere — the way back in for an admin who lost
    /// their phone.
    #[command(name = "reset-2fa")]
    Reset2fa { name: String },
    /// For someone without a password who lost every device and their recovery
    /// key: wipe the account's vault and identity, so its provider sign-in opens
    /// it anew. What it kept is gone, and everyone who knew it is warned.
    Reclaim { name: String },
    /// Print a single-use sign-up code (registration = "invite" or "closed").
    Invite {
        /// Only this account name can use it.
        #[arg(long = "for")]
        name: Option<String>,
        /// Days it stays valid (1 to 30).
        #[arg(long, default_value_t = 7)]
        days: i64,
    },
}

#[derive(clap::Subcommand)]
pub(super) enum DbCommand {
    /// Copy a SQLite accounts database while the server runs (VACUUM INTO).
    /// For Postgres use pg_dump. Keep the key file with the copy.
    Backup { path: String },
    /// After restoring the database, with the server stopped: every group with a key
    /// starts a new generation when it next starts (its exits since reached no keyholder),
    /// and new messages are numbered past those the restore lost, or devices that had read
    /// them would skip the new ones.
    NewIncarnation,
}

pub(super) async fn run_command(config: &ServerConfig, command: Command) -> Result<()> {
    if config.accounts.mode == config::AccountsMode::Off {
        anyhow::bail!("accounts are off: set [accounts] mode, or pass --accounts optional");
    }
    if let Command::Db(DbCommand::Backup { path }) = &command {
        return backup(&config.accounts, std::path::Path::new(path)).await;
    }
    let relay = accounts::Relay::open(&config.accounts)
        .await
        .context("opening the accounts database")?;
    let store = relay.store();
    // The server's own shell: no signed-in admin acts, the audit rows say so.
    let ctx = relay.ctx(
        std::net::IpAddr::from([127, 0, 0, 1]),
        voipc_protocol::codec::APP_VERSION,
    );
    let l4f = |e: l4f_accounts::service::Error| anyhow::anyhow!(e.message());
    let user_named = |name: String| async move {
        let name = name.trim().to_ascii_lowercase();
        store
            .user_by_username(&name)
            .await?
            .with_context(|| format!("no account named {name:?}"))
    };
    match command {
        Command::Admin(AdminCommand::Grant { name, role }) => {
            let user = user_named(name).await?;
            if relay
                .accounts
                .grant_role_as_host(&ctx, user.id, &role)
                .await
                .map_err(l4f)?
            {
                println!(
                    "{} now holds {role}; its rights apply once the account has two-factor codes.",
                    user.username
                );
                let name = role.trim().to_ascii_lowercase();
                if relay.power_would_wait(user.id).await?
                    && store
                        .role_by_name(&name)
                        .await?
                        .is_some_and(|r| !r.scopes.is_empty())
                {
                    println!("It waits for an admin's OK once the account is opened.");
                }
            } else {
                println!("{} already holds {role}.", user.username);
            }
        }
        Command::Admin(AdminCommand::Revoke { name, role }) => {
            let user = user_named(name).await?;
            if relay
                .accounts
                .revoke_role_as_host(&ctx, user.id, &role)
                .await
                .map_err(l4f)?
            {
                println!("{} no longer holds {role} and is signed out everywhere (a running server ends its connection within {} minutes).", user.username, accounts::REVALIDATE_MINUTES);
            } else {
                println!("{} does not hold {role}.", user.username);
            }
        }
        Command::Admin(AdminCommand::Reset2fa { name }) => {
            let user = user_named(name).await?;
            if relay
                .accounts
                .reset_2fa_as_host(&ctx, user.id)
                .await
                .map_err(l4f)?
            {
                println!(
                    "{}: second factors and recovery codes removed, devices forgotten, signed out everywhere (a running server ends its connection within {} minutes).",
                    user.username,
                    accounts::REVALIDATE_MINUTES
                );
            } else {
                println!(
                    "{} has no second factor, remembered device or session; nothing changed.",
                    user.username
                );
            }
        }
        Command::Admin(AdminCommand::Reclaim { name }) => {
            let user = user_named(name).await?;
            relay
                .reclaim(&ctx, &user)
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            println!(
                "{}: vault and identity wiped, signed out everywhere. The next sign-in through a provider opens it anew, and whoever knew this account is warned.",
                user.username
            );
            if relay.power_would_wait(user.id).await? {
                println!("Groups with privileges wait for an admin's OK.");
            }
        }
        Command::Admin(AdminCommand::Invite { name, days }) => {
            // Closed: only an admin makes accounts, each for a name it picked.
            if config.accounts.registration == config::RegistrationMode::Closed
                && name.as_deref().is_none_or(|n| n.trim().is_empty())
            {
                anyhow::bail!("registration is \"closed\": name the account the code is for with --for <name>");
            }
            let code = relay
                .accounts
                .invite_create_as_host(&ctx, name.as_deref(), days)
                .await
                .map_err(l4f)?;
            // The code alone on stdout, for scripts; the rest is for whoever reads it.
            println!("{code}");
            let bound = name
                .map(|n| format!(", only for the name {n:?}"))
                .unwrap_or_default();
            eprintln!(
                "One sign-up, valid {} days{bound}: Create account, then this as the invite code.",
                days.clamp(1, 30)
            );
        }
        Command::Channels(_)
        | Command::Cert(_)
        | Command::Health
        | Command::Ban(_)
        | Command::Db(DbCommand::Backup { .. })
        | Command::Edge => {
            unreachable!("handled before the database is opened")
        }
        Command::Db(DbCommand::NewIncarnation) => {
            crate::gk::tables::new_incarnation(store).await?;
            accounts::log::number_past_restore(store).await?;
            println!("every group with a key starts anew at its next start, and new messages are numbered past the lost ones");
        }
    }
    Ok(())
}

/// `db backup`: the database as it is. A newer binary than the relay that runs must not migrate
/// it on the way: the copy is what an older one goes back to. Under its name only once whole.
async fn backup(config: &config::AccountsConfig, to: &std::path::Path) -> Result<()> {
    let store = accounts::connect(config).await?;
    if accounts::relay_migrations(&store).await.is_err() {
        anyhow::bail!("there is no relay's database there yet");
    }
    if to.exists() {
        anyhow::bail!("{} is there already", to.display());
    }
    let mut part = to.as_os_str().to_owned();
    part.push(".part");
    let part = std::path::PathBuf::from(part);
    let _ = std::fs::remove_file(&part);
    let copied = accounts::sqlite_backup(&store, &part).await;
    store.close().await;
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, to).with_context(|| format!("naming the copy {}", to.display()))?;
    println!(
        "copied to {}; keep {} with it",
        to.display(),
        config.key_file
    );
    Ok(())
}

/// `health`, a shortcut: a TCP connect proves the listener is up, not that a whole
/// request is served; a TLS h2 request if a hung server ever passes it
pub(super) async fn health(config: &ServerConfig) -> Result<()> {
    let port = config.tcp_port;
    let host = if config.host == "::" || config.host == "0.0.0.0" {
        "127.0.0.1"
    } else {
        config.host.as_str()
    };
    let up = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await;
    if !matches!(up, Ok(Ok(_))) {
        anyhow::bail!("nothing answers on TCP port {port}");
    }
    Ok(())
}
