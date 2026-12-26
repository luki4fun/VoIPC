use std::fs;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use dashmap::DashMap;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;
use tracing::info;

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
mod gk_e2e_churn;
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
mod tickers;
mod tunnel;
mod update;
#[cfg(test)]
mod upgrade_fixtures;
mod video_admission;
mod video_drops;
mod video_link;
mod video_stream;
mod voice_loss;
mod web;

use config::ServerConfig;
use state::ServerState;
use voipc_relay_rate::RateLimiter;

mod admission;
mod cli;
mod listen;
mod shutdown;
mod startup;
mod tls;
pub(crate) use self::admission::{ConnLimits, PreSlot};
use self::cli::{run_ban, run_command, Args, CertCommand, Command};
use self::tls::{fingerprint, load_certs};

#[tokio::main]
async fn main() -> Result<()> {
    startup::process();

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

    let mut config = startup::config(&args)?;
    match args.command {
        Some(Command::Cert(CertCommand::Fingerprint)) => {
            println!("{}", fingerprint(&load_certs(&config.cert_path)?[0]));
            return Ok(());
        }
        Some(Command::Health) => return cli::health(&config).await,
        Some(Command::Ban(command)) => return run_ban(&config, command).await,
        Some(command) => return run_command(&config, command).await,
        None => {}
    }
    let startup::Boot {
        state,
        tls,
        update_paths,
    } = startup::boot(&mut config, &args).await?;
    let updating_to = listen::serve(&config, &state, tls, update_paths.as_ref()).await?;
    shutdown::finish(&state, updating_to, update_paths.as_ref()).await;
    Ok(())
}
