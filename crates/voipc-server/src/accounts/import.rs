//! One run of the importer on the relay (protocol v20): its row in `voipc_imports`, the
//! copy of the database before it, and the check in front of every frame.
//!
//! The importer reads Discord on the operator's machine and sends what it read here, a
//! frame at a time, on one session. A run takes hours and a step-up lasts ten minutes, so
//! the code is asked once, at `ImportBegin`, and the session then holds the run: a cut
//! needs `ImportBegin` again, which proves it is still them. `*` is read anew for each
//! frame, so losing it stops the next one.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use l4f_accounts::model::AccountId;
use l4f_accounts::service::{Actor, Ctx, Host};
use l4f_accounts::store::Store;
use l4f_accounts::util;
use tokio::sync::MutexGuard;
use tracing::warn;
use voipc_protocol::messages::{AccountReply, AdminReply, ServerMessage};
use voipc_protocol::types::{ImportFacts, ImportOptions, ProviderKind, SessionId};

use super::modlog;
use super::{is_star, placeholder, refused, Relay};
use crate::state::ServerState;

use super::db::import::{
    no_copy_from_here, no_frame, on_words, take_copy, KIND_CATEGORY, KIND_CHANNEL, KIND_EMOTE,
    NO_SUCH_RUN,
};

/// `ImportEnd.report` at most, and what `ImportReport` then has to fit in a frame.
const REPORT_BYTES: usize = 40 * 1024;
const NOT_OPEN: &str = "That run is not open on this connection: begin it again.";
const NOT_KEPT: &str = "That could not be kept.";
/// Channels one `ImportUndo` call takes: each puts its members out, and a call runs in the
/// session's read loop.
const UNDO_CHANNELS: i64 = 16;

/// The run this relay is on, one at a time. Only in memory: a restart ends it, and
/// `ImportBegin` takes the row up again. The session's being there, and its frames, are
/// what make it running: a run whose session is gone, or that sent nothing for
/// `RUN_IDLE`, is free to take over.
pub struct ActiveRun {
    pub run: i64,
    pub session_id: SessionId,
    /// Its copy of the database is made, or it needs none: frames may come.
    pub ready: bool,
    /// Its last frame, or when it became ready.
    pub last: Instant,
    /// The number its `ImportBegin` was asked with: `ImportBegun` after the copy carries it.
    pub ask: Option<u32>,
}

/// How long a ready run may send nothing before another session may take its place. Stop on
/// the desktop ends only the driver, its session stays, and the wire has no word for a stop
/// (W2-6). A driver waiting out Discord can be quiet longer: once taken over, its next frame
/// is refused and it stops, and the next run goes on from what was stored.
pub(crate) const RUN_IDLE: Duration = Duration::from_secs(15 * 60);

/// What a session hears while another's run holds the relay.
const RUNNING: &str =
    "Another admin's import is running here. One that sends nothing for 15 minutes can be taken over.";

impl ActiveRun {
    /// Whether this run stands in `session_id`'s way.
    fn holds_against(&self, state: &ServerState, session_id: SessionId) -> bool {
        self.session_id != session_id
            && state.sessions.contains_key(&self.session_id)
            && (!self.ready || self.last.elapsed() < RUN_IDLE)
    }
}

/// What `ImportBegin` found, before it asks for the code.
pub(super) struct Begin {
    guild: i64,
    /// This guild's unfinished run, and the copy it has.
    resumes: Option<(i64, Option<String>)>,
}

/// `AdminOp::ImportFacts`: what the dry-run needs of this relay. `running` is someone else's
/// run: a session's own stopped one does not stand in its way, as `before_the_code` has it.
pub(super) async fn facts(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
) -> Result<AccountReply> {
    let db_file = relay.db_file();
    let (unfinished, options) = relay.runs_for_facts().await?;
    let channels = state.channel_list().await;
    let list = postcard::to_allocvec(&channels)?;
    let running = state
        .import
        .lock()
        .await
        .as_ref()
        .filter(|a| a.holds_against(state, session_id))
        .map(|a| a.run);
    let cfg = relay.accounts.host.config();
    let (_, accounts) = relay.store().list_users(None, 1, 0).await?;
    let facts = ImportFacts {
        backup_here: db_file.is_some(),
        db_bytes: db_file
            .and_then(|f| std::fs::metadata(f).ok())
            .map(|m| m.len()),
        max_users: state.max_users,
        online: state.user_count() as u32,
        registration: relay.info().registration,
        discord_sign_in: relay.provider_kinds().contains(&ProviderKind::Discord),
        public_url: cfg.oauth_base_url.clone(),
        takes_guests: !relay.required,
        accounts: accounts.clamp(0, i64::from(u32::MAX)) as u32,
        channel_list_bytes: list.len() as u32,
        // None here: a list too long for one frame comes in several (`send_channel_list`).
        // An older relay names its one frame, and the importer fits a list to that.
        channel_list_limit: u32::MAX,
        categories: state.layout.read().await.categories.len() as u32,
        max_categories: crate::layout::MAX_CATEGORIES as u32,
        emotes: state.emotes.as_ref().map_or(0, |e| e.count()) as u32,
        running,
        unfinished: unfinished.map(|(run, guild)| (run, guild.to_string())),
        cloud: relay.cloud,
        last_options: options.and_then(|o| serde_json::from_str(&o).ok()),
    };
    Ok(AccountReply::Admin(AdminReply::ImportFacts { facts }))
}

/// What can refuse `ImportBegin`, ahead of its code. `active` stays locked from here to
/// the run's row, so that two admins cannot both begin.
pub(super) async fn before_the_code(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    active: &Option<ActiveRun>,
    guild_id: &str,
    options: &ImportOptions,
    backup_taken: bool,
) -> Result<Result<Begin, String>> {
    let guild = match guild_id.parse::<u64>().ok().filter(|g| *g != 0) {
        Some(g) if g <= i64::MAX as u64 => g as i64,
        _ => return Ok(Err("That is not a Discord server's id.".into())),
    };
    if !relay.provider_kinds().contains(&ProviderKind::Discord) {
        return Ok(Err(
            "Nobody could sign in to what this makes: set public_url and the Discord application first."
                .into(),
        ));
    }
    if options.messages && !relay.cloud {
        return Ok(Err(
            "This server keeps no messages: set cloud = true first.".into(),
        ));
    }
    if active
        .as_ref()
        .is_some_and(|a| a.holds_against(state, session_id))
    {
        return Ok(Err(RUNNING.into()));
    }
    if relay.run_clearing(guild).await? {
        return Ok(Err("Still clearing the last undo.".into()));
    }
    let resumes = relay.run_unfinished(guild).await?;
    let here = relay.db_file().is_some();
    if let Some(reason) = no_copy_from_here(here, resumes.is_some(), backup_taken) {
        return Ok(Err(reason.into()));
    }
    Ok(Ok(Begin { guild, resumes }))
}

/// `AdminOp::ImportBegin`, past its code: the row in the log first, the run's row, then
/// its copy of the database, in a task: it can take minutes, and this session's read
/// loop waits on what runs here.
#[allow(clippy::too_many_arguments)]
pub(super) async fn begin(
    state: &Arc<ServerState>,
    relay: &Relay,
    session_id: SessionId,
    by: &str,
    mut active: MutexGuard<'_, Option<ActiveRun>>,
    begin: Begin,
    options: &ImportOptions,
    ask: Option<u32>,
) -> Result<AccountReply> {
    let Begin { guild, resumes } = begin;
    let detail = match &resumes {
        Some((run, _)) => format!("guild {guild}, again, run {run}: {}", on_words(options)),
        None => format!("guild {guild}: {}", on_words(options)),
    };
    let row = crate::accounts::db::modlog::Entry {
        action: "import",
        detail: &detail,
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, session_id, row).await {
        warn!("keeping an import's row: {e:#}");
        return Ok(refused("Admin", NOT_KEPT));
    }
    let options = serde_json::to_string(options)?;
    let resumed = resumes.is_some();
    let (run, backup) = match resumes {
        Some((run, backup)) => {
            relay.run_options_put(run, &options).await?;
            (run, backup)
        }
        None => (relay.run_new(guild, by, &options).await?, None),
    };
    // Its copy may be gone by now: only so many are kept. One made now holds what it did
    let again = backup.is_some();
    let backup = backup.filter(|b| Path::new(b).exists());
    let copying = active.as_ref().is_some_and(|a| a.run == run && !a.ready);
    let needs_copy = relay.db_file().filter(|_| backup.is_none());
    *active = Some(ActiveRun {
        run,
        session_id,
        ready: !copying && needs_copy.is_none(),
        last: Instant::now(),
        ask,
    });
    drop(active);
    let Some(db) = needs_copy else {
        return Ok(AccountReply::Admin(AdminReply::ImportBegun {
            run,
            resumed,
            backup,
        }));
    };
    // The task tells whoever holds the run by then
    if !copying {
        copy_then_tell(state.clone(), db, run, resumed, again);
    }
    Ok(AccountReply::Admin(AdminReply::ImportBackingUp { run }))
}

fn copy_then_tell(state: Arc<ServerState>, db: PathBuf, run: i64, resumed: bool, again: bool) {
    let Some(relay) = state.accounts.clone() else {
        return;
    };
    tokio::spawn(async move {
        let made = take_copy(&relay, &db, run, again).await;
        let mut active = state.import.lock().await;
        let Some(a) = active.as_mut().filter(|a| a.run == run) else {
            return;
        };
        let tx = state
            .sessions
            .get(&a.session_id)
            .map(|s| s.control_tx.clone());
        let ask = a.ask;
        let answer = match made {
            Ok(path) => {
                a.ready = true;
                a.last = Instant::now();
                AccountReply::Admin(AdminReply::ImportBegun {
                    run,
                    resumed,
                    backup: Some(path),
                })
            }
            Err(e) => {
                warn!("copying the database before an import: {e:#}");
                *active = None;
                refused(
                    "Admin",
                    "The database could not be copied, so nothing was imported. The server's log says why.",
                )
            }
        };
        if let Some(tx) = tx {
            let answer = super::asked(ask, answer);
            let _ = voipc_relay_control::send_msg(&tx, &ServerMessage::Account(answer));
        }
    });
}

/// In front of every frame of a run: `*`, and the run is this session's, its copy made,
/// and not finished or undone. `Ok`: the run's guild.
pub(super) async fn frame(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    scopes: &[String],
    run: i64,
) -> Result<Result<i64, AccountReply>> {
    if !is_star(scopes) {
        return Ok(Err(no_frame("Only an admin may import.")));
    }
    match state.import.lock().await.as_mut() {
        Some(a) if a.run == run && a.session_id == session_id => {
            if !a.ready {
                return Ok(Err(no_frame(
                    "The copy of the database is still being made.",
                )));
            }
            a.last = Instant::now();
        }
        _ => return Ok(Err(no_frame(NOT_OPEN))),
    }
    Ok(relay
        .run_open_guild(run)
        .await?
        .ok_or_else(|| no_frame(NOT_OPEN)))
}

/// `AdminOp::ImportEnd`, past `frame`. The log's row first. What every frame left for
/// the end then happens once: gates, who sees what, and the groups' looks.
pub(super) async fn end(
    state: &Arc<ServerState>,
    relay: &Relay,
    session_id: SessionId,
    run: i64,
    report: &str,
) -> Result<AccountReply> {
    if report.len() > REPORT_BYTES {
        return Ok(no_frame("That report is over 40 KiB."));
    }
    // Which also keeps out what Postgres would refuse in a TEXT column
    if serde_json::from_str::<serde_json::Value>(report).is_err() {
        return Ok(no_frame("That report is not JSON."));
    }
    let (accounts, groups, bans) = relay.run_counts(run).await?;
    let detail = format!("{accounts} accounts, {groups} groups, {bans} bans");
    let row = crate::accounts::db::modlog::Entry {
        action: "import_done",
        detail: &detail,
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, session_id, row).await {
        warn!("keeping an import's end: {e:#}");
        return Ok(no_frame(NOT_KEPT));
    }
    if !relay.run_finish(run, report).await? {
        return Ok(no_frame(NOT_OPEN));
    }
    {
        let mut active = state.import.lock().await;
        if active.as_ref().is_some_and(|a| a.run == run) {
            *active = None;
        }
    }
    placeholder::load(relay).await?;
    crate::gates::prune_soon(state);
    relay.archive_held_changed().await;
    // Which also tells everybody who holds what now
    super::revalidate(state).await;
    crate::layout::send_styles_all(state).await;
    crate::layout::send_all(state).await;
    Ok(AccountReply::Admin(AdminReply::ImportEnded { run }))
}

/// What refuses `AdminOp::ImportUndo`, ahead of its code. A run someone else is on goes on
/// sending frames; a later run's rows mean nothing without this one's channels.
pub(super) async fn undo_refusal(
    state: &ServerState,
    relay: &Relay,
    session_id: SessionId,
    active: &Option<ActiveRun>,
    run: i64,
) -> Result<Option<&'static str>> {
    let Some((guild, _, _)) = relay.run_for_undo(run).await? else {
        return Ok(Some(NO_SUCH_RUN));
    };
    if relay.runs_after(guild, run).await? > 0 {
        return Ok(Some("A later run of this server stands: undo that first."));
    }
    if active
        .as_ref()
        .is_some_and(|a| a.run == run && a.holds_against(state, session_id))
    {
        return Ok(Some(RUNNING));
    }
    Ok(None)
}

/// What one call of an undo did, for the panel to add up.
#[derive(Default)]
struct Undone {
    accounts: u32,
    kept_claimed: u32,
    groups: u32,
    groups_kept: Vec<String>,
    channels: u32,
    emotes: u32,
}

/// `AdminOp::ImportUndo`, past its code. A call does one step and says if there is more, since
/// each runs in this session's read loop; each goes on from what the database says, so an undo
/// that dies is taken up again. Channels first, because gates name groups. The first call marks
/// the run, and from then no cursor or frame counts it. What it filed in the archive is not
/// done here: a channel's rows go with the channel's row, and the worker takes the rest.
pub(super) async fn undo(
    state: &Arc<ServerState>,
    relay: &Relay,
    session_id: SessionId,
    ctx: &Ctx,
    actor: Actor<'_>,
    mut active: MutexGuard<'_, Option<ActiveRun>>,
    run: i64,
) -> Result<AccountReply> {
    let Some((_, archive_rows, marked)) = relay.run_for_undo(run).await? else {
        return Ok(refused("Admin", NO_SUCH_RUN));
    };
    if !marked {
        let detail = format!("run {run}");
        let row = crate::accounts::db::modlog::Entry {
            action: "import_undo",
            detail: &detail,
            ..Default::default()
        };
        if let Err(e) = modlog::put(state, session_id, row).await {
            warn!("keeping an undo's row: {e:#}");
            return Ok(refused("Admin", NOT_KEPT));
        }
        db!(relay.store(), pool => {
            sqlx::query("UPDATE voipc_imports SET undone_at = $1 WHERE id = $2 AND undone_at IS NULL")
                .bind(util::now())
                .bind(run)
                .execute(pool)
                .await?;
        });
    }
    if active.as_ref().is_some_and(|a| a.run == run) {
        *active = None;
    }
    drop(active);
    let answer = |done: Undone, more: bool| {
        Ok(AccountReply::Admin(AdminReply::ImportUndone {
            run,
            more,
            accounts: done.accounts,
            kept_claimed: done.kept_claimed,
            groups: done.groups,
            groups_kept: done.groups_kept,
            channels: done.channels,
            emotes: done.emotes,
            archive_rows: archive_rows.max(0) as u64,
        }))
    };
    let mut done = Undone::default();

    let channels = relay.undo_items(run, KIND_CHANNEL, UNDO_CHANNELS).await?;
    if !channels.is_empty() {
        for (dc_id, conv) in channels {
            if crate::layout::import_purge(state, relay, &conv).await? {
                done.channels += 1;
            }
            relay.undo_item_done(KIND_CHANNEL, dc_id).await?;
        }
        return answer(done, true);
    }

    let categories = relay.undo_items(run, KIND_CATEGORY, i64::MAX).await?;
    let emotes = relay.undo_items(run, KIND_EMOTE, i64::MAX).await?;
    if !categories.is_empty() || !emotes.is_empty() {
        for (dc_id, local) in categories {
            if let Ok(id) = local.parse::<u32>() {
                crate::layout::import_category_purge(state, relay, id).await?;
            }
            relay.undo_item_done(KIND_CATEGORY, dc_id).await?;
        }
        if let Some(store) = &state.emotes {
            let names: Vec<String> = emotes.iter().map(|(_, name)| name.clone()).collect();
            let unknown = store.remove(&names);
            if unknown.len() < names.len() {
                store.changed(state);
            }
            done.emotes = (names.len() - unknown.len()) as u32;
        }
        for (dc_id, _) in emotes {
            relay.undo_item_done(KIND_EMOTE, dc_id).await?;
        }
        return answer(done, true);
    }

    let open = relay.undo_unclaimed(run).await?;
    if !open.is_empty() {
        for account in &open {
            if let Ok(id) = <[u8; 16]>::try_from(account.as_slice()) {
                if relay.drop_unclaimed(AccountId(id)).await? {
                    done.accounts += 1;
                }
            }
        }
        return answer(done, true);
    }

    done.kept_claimed = relay.undo_claimed(run).await? as u32;
    // In one go: Discord gives a server 250 roles, so twins and all this is no long list. One
    // kept stays in the ledger, so that the next run takes it up instead of making its twin.
    for (name, twin) in relay.undo_groups(run).await? {
        if crate::gates::uses(state, session_id, &name).await.is_some() {
            done.groups_kept.push(name);
            continue;
        }
        match relay.accounts.delete_role(ctx, actor, &name).await {
            Ok(()) => done.groups += u32::from(!twin),
            Err(e) => {
                warn!("taking back a group: {}", e.message());
                done.groups_kept.push(name);
            }
        }
    }
    relay.undo_ledger_drop(run).await?;
    placeholder::load(relay).await?;
    crate::gates::prune_soon(state);
    relay.archive_held_changed().await;
    // Which also tells everybody who holds what now
    super::revalidate(state).await;
    crate::layout::send_styles_all(state).await;
    crate::layout::send_all(state).await;
    relay.archive_kick.notify_one();
    answer(done, false)
}
