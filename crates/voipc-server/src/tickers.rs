//! The relay's clocks: the tasks `main` starts that tick for as long as the relay runs. Each
//! group starts where `main` started it, after what it needs is loaded.

use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

use crate::state::ServerState;
use crate::{accounts, bans, files, gates, lobby, restrict, session, voice_loss};

/// The file store's sweep, for as long as the relay runs: what is past its time goes.
pub(crate) fn files_sweep(state: &Arc<ServerState>) {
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
}

/// What the relay tells connections on its own clock, each second or minute.
pub(crate) fn news(state: &Arc<ServerState>) {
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
}

/// What keeps the accounts side current: the archive's worker, and what the shell changed
/// reaching connections already open and people away.
pub(crate) fn upkeep(state: &Arc<ServerState>) {
    // What came from Discord that is to go: deleting a channel, or what someone said
    // about their posts, needs no more than to wake this.
    if state.accounts.is_some() {
        tokio::spawn(accounts::archive::worker::worker(state.clone()));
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
}
