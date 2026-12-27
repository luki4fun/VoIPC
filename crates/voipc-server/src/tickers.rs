//! The relay's clocks: the tasks a start sets going that tick for as long as the relay runs.
//! Each group starts where the start (`startup`, `listen`) started it, after what it needs is
//! loaded.

use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};

use crate::state::ServerState;
use crate::video_stream::Kind;
use crate::{accounts, bans, files, gates, lobby, restrict, session, voice_loss, web};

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
    // viewers how many lose frames (protocol v26); and what a camera's sender hears of its
    // viewers (protocol 28). Asks for nothing while nobody shares or has a camera on.
    let ticking = state.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        loop {
            every.tick().await;
            ticking.share_tick();
            ticking.camera_tick();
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

/// A certificate near its end, each day until it is renewed.
pub(crate) fn certificate_end(state: &Arc<ServerState>) {
    let Some(end) = state.cert_end else { return };
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(24 * 3600));
        loop {
            every.tick().await;
            if let Some(why) = end.warning(bans::now_secs()) {
                warn!("{why}");
            }
        }
    });
}

/// Expired sessions, invites, old audit rows and unused device keys.
pub(crate) fn accounts_sweep(relay: &Arc<accounts::Relay>) {
    let sweeper = relay.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(3600));
        loop {
            every.tick().await;
            if let Err(e) = sweeper.accounts.sweep(l4f_accounts::util::now()).await {
                warn!("accounts sweep: {e}");
            }
            match accounts::log::sweep::sweep(&sweeper).await {
                Ok(n) if n > 0 => info!(dropped = n, "stored messages past their time"),
                Ok(_) => {}
                Err(e) => warn!("stored-message sweep: {e}"),
            }
            match accounts::db::modlog::sweep(&sweeper).await {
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
}

/// A minute's refusals, failed setups, ended sessions, dropped datagrams and the share video
/// the relay dropped (by why and by share, `video_drops`), in one line and only when there is
/// any: one per connect would flood a big relay's log
pub(crate) fn last_minute(state: &Arc<ServerState>, udp_port: u16) {
    let counted = state.clone();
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
            let video = counted.video_drops.take_minute(|stream| match stream.kind {
                Kind::Share => counted.share_fans.contains_key(&stream.sender),
                Kind::Camera => counted.camera_fans.contains_key(&stream.sender),
            });
            let (video_lines, video_log) = crate::video_drops::minute_lines(&video, |sharer| {
                counted
                    .sessions
                    .get(&sharer)
                    .map(|s| s.username.clone())
                    .unwrap_or_else(|| format!("session {sharer}"))
            });
            lines.extend(video_lines);
            counted.limits.set_last_minute(lines);
            if counts.is_empty() && drops == drops_before && video_log.is_none() {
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
            if let Some(video) = video_log {
                line.push_str(&format!("; {video}"));
            }
            drops_before = drops;
            info!("{line}");
        }
    });
}
