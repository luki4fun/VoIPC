use std::fs;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use dashmap::DashMap;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, error, info, warn};

mod accounts;
mod bans;
mod channels;
mod config;
mod edge;
mod emotes;
mod files;
mod fsutil;
mod gates;
mod gk;
#[cfg(test)]
mod gk_d4_tests;
#[cfg(test)]
mod gk_e2e_c3c;
#[cfg(test)]
mod gk_e2e_d1;
#[cfg(test)]
mod gk_e2e_d2;
#[cfg(test)]
mod gk_e2e_d3;
#[cfg(test)]
mod gk_e2e_g1e;
#[cfg(test)]
mod gk_e2e_j10b;
#[cfg(test)]
mod gk_e2e_j7;
#[cfg(test)]
mod gk_e2e_j8f;
#[cfg(test)]
mod gk_e2e_j8h;
#[cfg(test)]
mod gk_e2e_j8k;
#[cfg(test)]
mod gk_e2e_j8r;
#[cfg(test)]
mod gk_e2e_j9m;
#[cfg(test)]
mod gk_e2e_j9n;
#[cfg(test)]
mod gk_e2e_j9s;
#[cfg(test)]
mod gk_e2e_j9x;
#[cfg(test)]
mod gk_e2e_k2;
#[cfg(test)]
mod gk_e2e_r2;
#[cfg(test)]
mod gk_e2e_t1;
#[cfg(test)]
mod gk_e2e_tests;
#[cfg(test)]
mod gk_e2e_v2;
#[cfg(test)]
mod gk_tests;
mod layout;
mod load;
mod lobby;
mod media;
mod pool;
mod pool_keys;
#[cfg(test)]
mod pool_tests;
mod presets;
mod report;
mod restrict;
mod routing;
mod session;
mod settings;
#[cfg(test)]
mod site_config_tests;
mod state;
mod tunnel;
mod update;
#[cfg(test)]
mod upgrade_fixtures;
mod voice_loss;
mod web;

use config::ServerConfig;
use state::ServerState;
use voipc_protocol::messages::ServerMessage;
use voipc_relay_rate::RateLimiter;

mod admission;
mod cli;
mod tls;
pub(crate) use self::admission::{ConnLimits, PreSlot};
#[cfg(test)]
use self::cli::BanCommand;
use self::cli::{run_ban, run_command, Args, CertCommand, Command, BANS_FILE};
use self::tls::{alpn_protocols, fingerprint, load_certs, load_key};

#[tokio::main]
async fn main() -> Result<()> {
    // Install the ring crypto provider for rustls
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("failed to install rustls crypto provider");

    // Initialize tracing. `accounts` is l4f-accounts' own target: its warnings and errors
    // (a provider sign-in that failed, a database error) carry hashed addresses and account
    // ids, never a name; its info lines can name the first admin, so they stay off.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "voipc_server=info,accounts=warn".into()),
        )
        .init();

    let args = Args::parse();

    // Files only, and none of them server.toml: a broken config must not stop
    // the tool that writes channels.json.
    if let Some(Command::Channels(command)) = args.command {
        return presets::run(command, args.channels.as_deref(), args.settings.as_deref());
    }
    // An edge has a file of its own and none of a relay's state, and is updated by hand
    if let Some(Command::Edge) = args.command {
        return edge::run(args.config).await;
    }
    // The first start after a self-update, or back from one that never got
    // ready: before the config, which a broken binary may fail to read
    if args.command.is_none() {
        update::after_restart();
    }

    // Load config
    let mut config = if let Some(config_path) = &args.config {
        let content = fs::read_to_string(config_path)
            .with_context(|| format!("failed to read config file: {}", config_path))?;
        config::parse(&content)
            .with_context(|| format!("{config_path} is not a valid server.toml"))?
    } else {
        ServerConfig::default()
    };

    // CLI overrides
    if let Some(cert) = args.cert {
        config.cert_path = cert;
    }
    if let Some(key) = args.key {
        config.key_path = key;
    }
    if let Some(port) = args.tcp_port {
        config.tcp_port = port;
    }
    if let Some(port) = args.udp_port {
        config.udp_port = port;
    }
    if let Some(host) = args.host {
        config.host = host;
    }
    if args.tcp_fallback {
        config.tcp_fallback = true;
    }
    if let Some(mode) = args.accounts {
        config.accounts.mode = mode;
    }
    config.validate()?;
    if let Some(url) = args.database {
        config.accounts.database = url;
    }
    match args.command {
        Some(Command::Cert(CertCommand::Fingerprint)) => {
            println!("{}", fingerprint(&load_certs(&config.cert_path)?[0]));
            return Ok(());
        }
        // shortcut: a TCP connect proves the listener is up, not that a whole
        // request is served; a TLS h2 request if a hung server ever passes it
        Some(Command::Health) => {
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
            return Ok(());
        }
        Some(Command::Ban(command)) => return run_ban(&config, command).await,
        Some(command) => return run_command(&config, command).await,
        None => {}
    }
    // The v6 wildcard is dual-stack (IPV6_V6ONLY off for the TCP listener,
    // Ipv6DualStackConfig::Allow for QUIC), so one bind serves both families.
    // A kernel with IPv6 switched off cannot bind it at all; fall back rather
    // than refuse to start.
    if config.host == "::" && std::net::UdpSocket::bind("[::]:0").is_err() {
        warn!("IPv6 is unavailable on this host — binding 0.0.0.0 instead of ::");
        config.host = "0.0.0.0".into();
    }
    if let Some(token) = args
        .admin_token
        .or_else(|| std::env::var("VOIPC_ADMIN_TOKEN").ok())
        .filter(|t| !t.is_empty())
    {
        config.admin_token = Some(token);
    }

    // Load server settings (JSON)
    let server_settings = if let Some(settings_path) = &args.settings {
        settings::ServerSettings::load_from_file(std::path::Path::new(settings_path))
            .with_context(|| format!("failed to load settings: {}", settings_path))?
    } else if std::path::Path::new("server_settings.json").exists() {
        settings::ServerSettings::load_from_file(std::path::Path::new("server_settings.json"))
            .context("failed to load server_settings.json")?
    } else {
        settings::ServerSettings::default()
    };

    // Load persistent channels (JSON)
    let persistent_channels = if let Some(channels_path) = &args.channels {
        channels::load_and_prepare_channels(std::path::Path::new(channels_path))
            .with_context(|| format!("failed to load channels: {}", channels_path))?
    } else if std::path::Path::new("channels.json").exists() {
        channels::load_and_prepare_channels(std::path::Path::new("channels.json"))
            .context("failed to load channels.json")?
    } else {
        Vec::new()
    };

    // Self-update needs to replace this binary: refused now if it cannot
    let update_paths = if config.update.enabled {
        Some(update::Paths::writable()?)
    } else {
        None
    };

    info!("VoIPC Server {} starting", env!("CARGO_PKG_VERSION"));
    info!(
        host = %config.host,
        tcp_port = config.tcp_port,
        udp_port = config.udp_port,
        max_users = config.max_users,
        max_connections = config.max_users.saturating_mul(2).saturating_add(16),
        max_connections_per_ip = config.max_connections_per_ip,
        tcp_fallback = config.tcp_fallback,
        empty_channel_timeout = server_settings.empty_channel_timeout_secs,
        persistent_channels = persistent_channels.len(),
    );
    if config.accounts.mode != config::AccountsMode::Off
        && config.accounts.database.starts_with("sqlite")
        && config.max_users > 10_000
    {
        warn!(
            max_users = config.max_users,
            "accounts on SQLite sign people in one at a time: above 10,000 use Postgres (OPERATING.md 6)"
        );
    }

    // Load TLS certificate and key: the QUIC endpoint serves them to native
    // clients (by SNI), the TCP listener to browsers loading the page.
    let certs = load_certs(&config.cert_path)?;
    let key = load_key(&config.key_path)?;
    // What an app pins when it first meets a self-signed server: users can
    // compare it (`voipc-server cert fingerprint` prints it too)
    info!(
        "certificate fingerprint (SHA-256): {}",
        fingerprint(&certs[0])
    );

    let mut tls_config =
        rustls::ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
            .with_no_client_auth()
            .with_single_cert(certs.clone(), key.clone_key())
            .context("invalid TLS configuration")?;
    // Browsers get the web client over HTTP/2 only. A connection without
    // ALPN (a pre-0.5 native client) is closed.
    tls_config.alpn_protocols = alpn_protocols();

    let tls_acceptor = TlsAcceptor::from(Arc::new(tls_config));

    // Admin token: configured, or generated for this run and shown once
    // (like a TeamSpeak privilege key). Nothing is persisted.
    let configured_token = config.admin_token.clone().filter(|t| !t.is_empty());
    if configured_token
        .as_ref()
        .is_some_and(|t| t.chars().count() < state::MIN_TOKEN_LEN)
    {
        anyhow::bail!(
            "admin_token is shorter than {} characters, which can be guessed: set a long random one (`openssl rand -hex 32`), or none to get one for each run",
            state::MIN_TOKEN_LEN
        );
    }
    let generated_token = configured_token.is_none();
    let admin_token = configured_token.unwrap_or_else(|| hex::encode(rand::random::<[u8; 32]>()));

    // Opt-in accounts: the database is only ever opened (or made) when asked for.
    let relay = if config.accounts.mode == config::AccountsMode::Off {
        None
    } else {
        let relay = Arc::new(
            accounts::Relay::open(&config.accounts)
                .await
                .context("opening the accounts database")?,
        );
        info!(
            mode = ?config.accounts.mode,
            registration = ?config.accounts.registration,
            cloud = config.accounts.cloud,
            relay_id = %hex::encode(relay.relay_id),
            "accounts on"
        );
        // A deleted channel's rows that a stop cut short (`channel_purge`)
        let purger = relay.clone();
        tokio::spawn(async move {
            match purger.purge_unfinished().await {
                Ok(n) if n > 0 => info!(channels = n, "finished taking deleted channels' rows"),
                Ok(_) => {}
                Err(e) => warn!("finishing deleted channels' rows: {e:#}"),
            }
        });
        // Expired sessions, invites, old audit rows and unused device keys.
        let sweeper = relay.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(3600));
            loop {
                every.tick().await;
                if let Err(e) = sweeper.accounts.sweep(l4f_accounts::util::now()).await {
                    warn!("accounts sweep: {e}");
                }
                match accounts::log::sweep(&sweeper).await {
                    Ok(n) if n > 0 => info!(dropped = n, "stored messages past their time"),
                    Ok(_) => {}
                    Err(e) => warn!("stored-message sweep: {e}"),
                }
                match accounts::modlog::sweep(&sweeper).await {
                    Ok(n) if n > 0 => info!(dropped = n, "moderation log rows past their time"),
                    Ok(_) => {}
                    Err(e) => warn!("moderation log sweep: {e}"),
                }
                match accounts::placeholder::sweep(&sweeper).await {
                    Ok(n) if n > 0 => info!(dropped = n, "accounts nobody opened in time"),
                    Ok(_) => {}
                    Err(e) => warn!("unopened accounts sweep: {e}"),
                }
            }
        });
        Some(relay)
    };

    // The token is shown only where it can still do something: with accounts
    // it makes the first admin, for good, so a log reader must not get one
    // once an admin exists — and the shell can grant the role instead.
    if generated_token {
        match &relay {
            None => info!("no admin_token configured — admin token for this run: {admin_token}"),
            Some(r) if r.store().holders_of_scope_star().await.context("counting admins")? > 0 => {
                info!("this server has an admin account: the admin token is not used here (voipc-server admin grant gives roles)")
            }
            Some(_) => info!(
                "no admin account yet — admin token for this run, which makes the account that enters it the first admin: {admin_token} \
                 (or: voipc-server admin grant <name> admin)"
            ),
        }
    }

    // The channels made in the app join the file's before the state is built
    let kept = match &relay {
        Some(relay) => relay.layout_rows().await.context("reading the channels")?,
        None => Default::default(),
    };
    let mut persistent_channels = persistent_channels;
    let apps = layout::merge_kept(&kept, &mut persistent_channels);

    // Create shared state
    let mut state = ServerState::new(&config, server_settings, persistent_channels, admin_token);
    state.accounts = relay;
    if let Some(relay) = &state.accounts {
        gk_switch(&state, relay.store(), config.group_key)
            .await
            .context("starting the group key")?;
        state.gk.set_kept_seats(config.accounts.kept_seats);
    }
    layout::load(&state, kept, &apps).await;
    if state.accounts.is_none() {
        state.bans_file = Some(std::path::PathBuf::from(BANS_FILE));
    }
    if config.files.enabled {
        // A relay that ran without writing anything (1.2 without accounts)
        // may have a working directory it cannot write: it still starts,
        // without files, and says why
        match files::FileStore::open(&config.files) {
            Ok(store) => {
                info!(
                    "files: cache in {}, blobs up to {} MiB, {} MiB in all",
                    config.files.dir, config.files.max_size_mb, config.files.max_total_mb
                );
                state.files = Some(Arc::new(store));
            }
            Err(e) => error!(
                "files: cannot open the cache in {}: {e}; running without files (set [files] enabled = false to silence this)",
                config.files.dir
            ),
        }
    } else {
        // Off now, maybe not before: no blob of an earlier run stays behind
        match files::wipe(std::path::Path::new(&config.files.dir)) {
            Ok(0) => {}
            Ok(wiped) => info!(wiped, "files: off; wiped the blobs of an earlier run"),
            Err(e) => warn!("files: off; could not wipe {}: {e}", config.files.dir),
        }
    }
    if config.emotes.enabled {
        match emotes::EmoteStore::open(&config.emotes) {
            Ok(store) => {
                info!("emotes: kept in {}", config.emotes.dir);
                state.emotes = Some(Arc::new(store));
            }
            Err(e) => error!(
                "emotes: cannot open {}: {e}; running without emotes (set [emotes] enabled = false to silence this)",
                config.emotes.dir
            ),
        }
    }
    if let Some(why) = port_warning(&config, state.files.is_some()) {
        warn!("{why}");
    }
    let state = Arc::new(state);
    if state.files.is_some() {
        let swept = state.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(files::SWEEP_EVERY);
            loop {
                every.tick().await;
                files::sweep(&swept).await;
            }
        });
    }
    bans::load(&state).await.context("reading the bans")?;
    restrict::load(&state)
        .await
        .context("reading the restrictions")?;
    // What ran out is told to everyone. Asks for nothing while nobody is held
    // and no wait is set.
    let ticking = state.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(restrict::TICK_SECS));
        loop {
            every.tick().await;
            restrict::tick(&ticking, bans::now_secs()).await;
        }
    });
    // How many stand in each channel, each second, for whatever changed (protocol v25)
    let counted = state.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        let mut last = std::collections::HashMap::new();
        let mut ticks = 0u64;
        loop {
            every.tick().await;
            ticks += 1;
            if ticks.is_multiple_of(lobby::counts_every(counted.sessions.len())) {
                lobby::send_counts(&counted, &mut last).await;
            }
        }
    });
    // What sharers hear of their viewers, each second: a count that moved, and above 8
    // viewers how many lose frames (protocol v26). Asks for nothing while nobody shares.
    let ticking = state.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        loop {
            every.tick().await;
            ticking.share_tick();
        }
    });
    // What each talker on air hears of its voice's loss, each second (protocol v27). Asks
    // for nothing while nobody talks.
    let ticking = state.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            voice_loss::tick(&ticking).await;
        }
    });
    // Exits each second, so a ban across many channels is one frame per writer; quiet
    // channels' news each minute. Neither asks for anything while there is none.
    let ticking = state.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(session::EXITS_EVERY_SECS));
        let mut marks_since = 0;
        let mut ticks = 0;
        loop {
            every.tick().await;
            session::send_exits(&ticking);
            ticks += 1;
            if ticks % (session::MARKS_EVERY_SECS / session::EXITS_EVERY_SECS) == 0 {
                marks_since = session::send_marks(&ticking, marks_since).await;
            }
        }
    });
    if state.accounts.is_some() {
        accounts::locked_logs_at_boot(&state)
            .await
            .context("checking the channel logs' passwords")?;
        gates::load(&state)
            .await
            .context("reading the channel gates")?;
        gates::prune_logs(&state).await;
        accounts::refresh_chat_mods(&state).await;
    }
    // What came from Discord that is to go: deleting a channel, or what someone said
    // about their posts, needs no more than to wake this.
    if state.accounts.is_some() {
        tokio::spawn(accounts::archive::worker(state.clone()));
    }
    // What the server's shell changes (roles, codes, bans) reaches
    // connections already open.
    let watched = state.clone();
    tokio::spawn(async move {
        let mut every =
            tokio::time::interval(Duration::from_secs(60 * accounts::REVALIDATE_MINUTES));
        every.tick().await;
        loop {
            every.tick().await;
            accounts::revalidate(&watched).await;
            restrict::prune_clocks(&watched, bans::now_secs());
            match bans::load(&watched).await {
                Ok(()) => bans::enforce(&watched, None).await,
                Err(e) => warn!("reading the bans: {e:#}"),
            }
        }
    });

    // What the shell changed for someone away, who no session's scopes tell of
    if state.accounts.is_some() {
        let pruned = state.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(3600));
            every.tick().await;
            loop {
                every.tick().await;
                gates::prune_soon(&pruned);
            }
        });
    }

    // Bind TCP listener
    let tcp_addr = config.bind_addr(config.tcp_port)?;
    let tcp_listener = TcpListener::bind(tcp_addr)
        .await
        .with_context(|| format!("failed to bind TCP on {tcp_addr}"))?;

    info!("TCP listener bound on {}:{}", config.host, config.tcp_port);

    let limits = state.limits.clone();

    // The QUIC endpoint every client connects to, plus the page's /wt.json data
    let web = web::WebTransport::bind(&config, certs, key)?;
    let wt_info = web.info();
    tokio::spawn(web.run(state.clone(), limits.clone()));
    info!(
        "QUIC endpoint bound on UDP {}:{} (web client at https://{}:{}/)",
        config.host, config.udp_port, config.host, config.tcp_port
    );
    // A minute's refusals, failed setups, ended sessions and dropped datagrams, in one
    // line and only when there is any: one per connect would flood a big relay's log
    let (counted, udp_port) = (state.clone(), config.udp_port);
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(60));
        let mut drops_before = web::udp_drops(udp_port).unwrap_or(0);
        loop {
            every.tick().await;
            let drops = web::udp_drops(udp_port).unwrap_or(drops_before);
            let counts = counted.limits.take_counts();
            // The Load view's, kept whether or not anything happened
            let mut lines: Vec<String> = counts
                .iter()
                .map(|((kind, why), n)| format!("{kind}: {why} {n}"))
                .collect();
            if drops > drops_before {
                lines.push(format!("UDP datagrams dropped {}", drops - drops_before));
            }
            counted.limits.set_last_minute(lines);
            if counts.is_empty() && drops == drops_before {
                continue;
            }
            let mut line = format!("last minute: {} online", counted.sessions.len());
            let mut kind_before = "";
            for ((kind, why), n) in counts {
                if kind == kind_before {
                    line.push_str(&format!(", {why} {n}"));
                } else {
                    line.push_str(&format!("; {kind}: {why} {n}"));
                }
                kind_before = kind;
            }
            if drops > drops_before {
                line.push_str(&format!(
                    "; UDP datagrams dropped {} (buffer full, see OPERATING.md 10a)",
                    drops - drops_before
                ));
            }
            drops_before = drops;
            info!("{line}");
        }
    });
    if config.tcp_fallback {
        info!(
            "TCP fallback on: clients that cannot reach UDP {} tunnel through TCP {}",
            config.udp_port, config.tcp_port
        );
    }

    // TCP accept loop with connection limits
    info!("server ready, accepting connections");
    update::ready();
    // A newer release, staged and in place: the version to restart into
    let (update_tx, mut update_rx) = tokio::sync::mpsc::channel::<String>(1);
    if let Some(paths) = &update_paths {
        update::spawn(
            config.update.clone(),
            paths.clone(),
            state.clone(),
            update_tx,
        );
    } else {
        drop(update_tx);
    }
    let mut updating_to = None;

    // SIGINT (Ctrl+C) or SIGTERM (`docker stop`, systemd): either one tells
    // the clients the server is going down instead of being killed mid-call
    let shutdown = async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            match signal(SignalKind::terminate()) {
                Ok(mut term) => tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                },
                Err(_) => {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
    };
    tokio::pin!(shutdown);

    loop {
        let accept_result = tokio::select! {
            result = tcp_listener.accept() => result,
            _ = &mut shutdown => {
                info!("shutdown signal received, stopping accept loop");
                break;
            }
            Some(version) = update_rx.recv() => {
                updating_to = Some(version);
                break;
            }
        };

        let (tcp_stream, peer_addr) = match accept_result {
            Ok(result) => result,
            Err(e) => {
                error!("TCP accept error: {}", e);
                continue;
            }
        };

        let peer_ip = peer_addr.ip();

        if bans::refused_at_accept(&state, peer_ip) {
            limits.count("refused", "banned");
            debug!(peer = %peer_addr, "rejecting connection: banned");
            drop(tcp_stream);
            continue;
        }

        let slot = match limits.acquire_slot(peer_ip) {
            Ok(slot) => slot,
            Err(reason) => {
                debug!(peer = %peer_addr, "rejecting connection: {reason}");
                drop(tcp_stream);
                continue;
            }
        };

        // Set TCP keepalive to detect dead connections within ~25 seconds
        {
            let sock_ref = socket2::SockRef::from(&tcp_stream);
            let keepalive = socket2::TcpKeepalive::new()
                .with_time(Duration::from_secs(10))
                .with_interval(Duration::from_secs(5))
                .with_retries(3);
            if let Err(e) = sock_ref.set_tcp_keepalive(&keepalive) {
                warn!(peer = %peer_addr, "failed to set TCP keepalive: {}", e);
            }
        }

        let tls_acceptor = tls_acceptor.clone();
        let wt_info = wt_info.clone();
        let http_state = state.clone();
        let http_limits = limits.clone();

        tokio::spawn(async move {
            let _slot = slot;
            // The 5 s auth timeout only starts after TLS completes; without a
            // deadline here an idle TCP socket (no ClientHello) holds one of
            // the 256 slots forever.
            match tokio::time::timeout(Duration::from_secs(10), tls_acceptor.accept(tcp_stream))
                .await
            {
                Ok(Ok(tls_stream)) => match tls_stream.get_ref().1.alpn_protocol() {
                    Some(b"h2") => web::serve_h2(tls_stream, wt_info, http_state, peer_addr).await,
                    // A native client's files, or the TCP fallback
                    Some(b"http/1.1") => {
                        tunnel::tune(tls_stream.get_ref().0, peer_addr);
                        let binding = web::tls_binding(tls_stream.get_ref().1);
                        tunnel::serve(tls_stream, http_state, peer_addr, binding).await;
                    }
                    _ => debug!(peer = %peer_addr, "no ALPN (a pre-0.5 client?), closing"),
                },
                Ok(Err(e)) => {
                    // Browsers open speculative connections and drop them
                    // without a ClientHello; that is normal traffic, not an error.
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        debug!(peer = %peer_addr, "TLS handshake aborted by peer");
                    } else {
                        debug!(peer = %peer_addr, "TLS handshake failed: {}", e);
                    }
                }
                Err(_) => {
                    http_limits.count("setup failed", "TLS handshake timed out");
                    debug!(peer = %peer_addr, "TLS handshake timed out");
                }
            }
        });
    }

    // Graceful shutdown: notify all connected clients
    info!("broadcasting shutdown to all connected clients");
    let shutdown_msg = ServerMessage::ServerShutdown {
        reason: match &updating_to {
            Some(v) => format!("updating to VoIPC {v}"),
            None => "server shutting down".into(),
        },
    };
    if let Ok(data) = voipc_protocol::codec::encode_server_msg(&shutdown_msg) {
        state.broadcast_raw_to_all(&data).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The emote list's last changes, written now rather than a moment later
    if let Some(store) = &state.emotes {
        store.flush().await;
    }
    // What the group keys' actors had queued (an exit, a removal proposed, an eager seat),
    // handled and written before the pool closes or the process ends (dive 4 F7)
    state.gk.drain(Duration::from_secs(3)).await;
    if let (Some(version), Some(paths)) = (updating_to, &update_paths) {
        // Its locks go with the pool, not with the exec
        if let Some(relay) = &state.accounts {
            relay.store().close().await;
        }
        info!(%version, "restarting into the update");
        update::restart(paths, &version);
    }
    info!("server shut down");
    Ok(())
}

/// The group key's start (plan 2i), before anyone can follow: the switch noted, and the
/// database attached with its incarnation. On, `c:` groups are stored and measured against
/// it; off, the kept reads are still served from it, read-only (1h), once the key was ever on.
async fn gk_switch(
    state: &ServerState,
    store: &l4f_accounts::store::Store,
    on: bool,
) -> Result<()> {
    let incarnation = match accounts::gk::gk_start(store, on).await? {
        Some(incarnation) => Some(incarnation),
        None => accounts::gk::gk_incarnation(store).await?,
    };
    if let Some(incarnation) = incarnation {
        state.gk.attach(store.clone(), incarnation);
    }
    Ok(())
}

/// Why `tcp_port` should equal `udp_port`, when it does not and it matters:
/// the desktop and Android apps reach files and the TCP fallback on the port
/// they connect to. The fallback alone needs it too (R1-16).
fn port_warning(config: &ServerConfig, files: bool) -> Option<String> {
    let needs = match (files, config.tcp_fallback) {
        (true, true) => "files and the TCP fallback",
        (true, false) => "files",
        (false, true) => "the TCP fallback",
        (false, false) => return None,
    };
    (config.tcp_port != config.udp_port).then(|| {
        format!(
            "tcp_port ({}) is not udp_port ({}): the desktop and Android apps reach {needs} on the port they connect to, so theirs will fail",
            config.tcp_port, config.udp_port
        )
    })
}

#[cfg(test)]
mod tests;
