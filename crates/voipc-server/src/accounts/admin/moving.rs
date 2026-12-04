//! Admin steps of the move from Discord: a run's frames, its end and report, what waits for power,
//! the accounts it made, an undo, and the archive's rows.

use super::*;
use l4f_accounts::scope;
use voipc_protocol::types::ArchiveTarget;
use voipc_protocol::types::ArchiveWish;
use voipc_protocol::types::ImportBan;
use voipc_protocol::types::ImportCategory;
use voipc_protocol::types::ImportChannel;
use voipc_protocol::types::ImportMember;
use voipc_protocol::types::ImportMessage;
use voipc_protocol::types::ImportOptions;
use voipc_protocol::types::ImportRole;
use voipc_protocol::types::ImportThread;
use voipc_protocol::types::MoveFilter;
use voipc_protocol::types::{valid_emote_name, IMPORT_CHANNEL_ROWS, IMPORT_FRAME_ROWS};

/// `AdminOp::ImportFacts`.
pub(super) async fn on_import_facts(cx: &Cx<'_>) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    crate::accounts::import::facts(state, relay, session_id).await
}

/// `AdminOp::ImportBegin`.
pub(super) async fn on_import_begin(
    cx: &Cx<'_>,
    guild_id: String,
    options: ImportOptions,
    backup_taken: bool,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let user = cx.user;
    let ask = cx.ask;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    let active = state.import.lock().await;
    let begin = match crate::accounts::import::before_the_code(
        state,
        relay,
        session_id,
        &active,
        &guild_id,
        &options,
        backup_taken,
    )
    .await?
    {
        Ok(begin) => begin,
        Err(reason) => return Ok(refused("Admin", &reason)),
    };
    step_up!(cx);
    crate::accounts::import::begin(
        state,
        relay,
        session_id,
        &user.username,
        active,
        begin,
        &options,
        ask,
    )
    .await
}

/// `AdminOp::ImportEnd`.
pub(super) async fn on_import_end(cx: &Cx<'_>, run: i64, report: String) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    frame!(cx, run);
    Ok(
        crate::accounts::import::end(state, relay, session_id, run, &report)
            .await
            .unwrap_or_else(crate::accounts::db::import::frame_failed),
    )
}

/// `AdminOp::ImportReport`.
pub(super) async fn on_import_report(cx: &Cx<'_>, run: i64) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    crate::accounts::db::import::report(relay, run).await
}

/// `AdminOp::ImportRoles`.
pub(super) async fn on_import_roles(
    cx: &Cx<'_>,
    run: i64,
    roles: Vec<ImportRole>,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let guild = frame!(cx, run);
    if roles.len() > voipc_protocol::types::IMPORT_FRAME_ROWS {
        return Ok(crate::accounts::db::import::no_frame(
            "Too many roles in one frame.",
        ));
    }
    Ok(
        crate::accounts::placeholder::frames::roles(relay, ctx, actor, run, guild, roles)
            .await
            .map(AccountReply::Admin)
            .unwrap_or_else(crate::accounts::db::import::frame_failed),
    )
}

/// `AdminOp::ImportMembers`.
pub(super) async fn on_import_members(
    cx: &Cx<'_>,
    run: i64,
    members: Vec<ImportMember>,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let user = cx.user;
    let guild = frame!(cx, run);
    if !crate::accounts::placeholder::frames::members_ok(&members) {
        return Ok(crate::accounts::db::import::no_frame(
            "That frame cannot be right.",
        ));
    }
    Ok(
        crate::accounts::placeholder::frames::members(relay, user.id, run, guild, &members)
            .await
            .map(AccountReply::Admin)
            .unwrap_or_else(crate::accounts::db::import::frame_failed),
    )
}

/// `AdminOp::ImportBans`.
pub(super) async fn on_import_bans(
    cx: &Cx<'_>,
    run: i64,
    bans: Vec<ImportBan>,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let ctx = cx.ctx;
    frame!(cx, run);
    if !crate::accounts::placeholder::frames::bans_ok(&bans) {
        return Ok(crate::accounts::db::import::no_frame(
            "That frame cannot be right.",
        ));
    }
    Ok(
        crate::accounts::placeholder::frames::bans(relay, ctx, run, &bans)
            .await
            .map(AccountReply::Admin)
            .unwrap_or_else(crate::accounts::db::import::frame_failed),
    )
}

/// `AdminOp::PowerWaiting`.
pub(super) async fn on_power_waiting(cx: &Cx<'_>, offset: u32) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR_POWER));
    }
    crate::accounts::placeholder::dashboard::waiting_page(relay, offset).await
}

/// `AdminOp::PowerAnswer`.
pub(super) async fn on_power_answer(
    cx: &Cx<'_>,
    id: [u8; 16],
    group: String,
    grant: bool,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let ctx = cx.ctx;
    let scopes = &cx.scopes;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR_POWER));
    }
    let who = AccountId(id);
    let Some((role, name)) = relay.waiting_row(who, &group).await? else {
        return Ok(refused("Admin", "That is not waiting any more."));
    };
    if grant {
        if relay.power_would_wait(who).await? {
            return Ok(refused("Admin", NOT_OPENED));
        }
        step_up!(cx);
    }
    let row = crate::accounts::db::modlog::Entry {
        action: if grant { "power_grant" } else { "power_drop" },
        target: Some(id),
        target_name: &name,
        detail: &group,
        ..Default::default()
    };
    if let Err(e) = crate::accounts::modlog::put(state, session_id, row).await {
        tracing::warn!("keeping an answer on held-back power: {e:#}");
        return Ok(refused("Admin", "That could not be kept."));
    }
    if grant {
        if let Err(e) = a.grant_role(ctx, actor, who, &group).await {
            return Ok(no(e));
        }
    }
    relay.waiting_drop(who, role).await?;
    if grant {
        if let Some(sid) = online(state, &id) {
            told(state, relay, sid, who).await;
        }
        crate::accounts::refresh_chat_mods(state).await;
        crate::gates::prune_soon(state);
    }
    crate::accounts::placeholder::dashboard::waiting_page(relay, 0).await
}

/// `AdminOp::ImportCategories`.
pub(super) async fn on_import_categories(
    cx: &Cx<'_>,
    run: i64,
    rows: Vec<ImportCategory>,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    frame!(cx, run);
    if rows.len() > IMPORT_FRAME_ROWS {
        return Ok(crate::accounts::db::import::no_frame(
            "Too many categories in one frame.",
        ));
    }
    Ok(crate::layout::import_categories(state, relay, run, &rows)
        .await
        .map(|refused| AccountReply::Admin(AdminReply::ImportChannelsDone { refused }))
        .unwrap_or_else(crate::accounts::db::import::frame_failed))
}

/// `AdminOp::ImportChannels`.
pub(super) async fn on_import_channels(
    cx: &Cx<'_>,
    run: i64,
    rows: Vec<ImportChannel>,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    frame!(cx, run);
    if rows.len() > IMPORT_CHANNEL_ROWS {
        return Ok(crate::accounts::db::import::no_frame(
            "Too many channels in one frame.",
        ));
    }
    Ok(crate::layout::import_channels(state, relay, run, &rows)
        .await
        .map(|refused| AccountReply::Admin(AdminReply::ImportChannelsDone { refused }))
        .unwrap_or_else(crate::accounts::db::import::frame_failed))
}

/// `AdminOp::ImportEmote`.
pub(super) async fn on_import_emote(
    cx: &Cx<'_>,
    run: i64,
    dc_id: u64,
    name: String,
) -> Result<AccountReply> {
    let relay = cx.relay;
    frame!(cx, run);
    if !crate::accounts::placeholder::id_ok(dc_id) || !valid_emote_name(&name) {
        return Ok(crate::accounts::db::import::no_frame(
            "That frame cannot be right.",
        ));
    }
    Ok(crate::accounts::db::import::emote(relay, run, dc_id, &name)
        .await
        .unwrap_or_else(crate::accounts::db::import::frame_failed))
}

/// `AdminOp::ImportThreads`.
pub(super) async fn on_import_threads(
    cx: &Cx<'_>,
    run: i64,
    rows: Vec<ImportThread>,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    frame!(cx, run);
    Ok(
        crate::accounts::archive::filing::threads(state, relay, run, &rows)
            .await
            .unwrap_or_else(crate::accounts::db::import::frame_failed),
    )
}

/// `AdminOp::ImportMessages`.
pub(super) async fn on_import_messages(
    cx: &Cx<'_>,
    run: i64,
    channel: u64,
    thread: Option<u64>,
    high: u64,
    rows: Vec<ImportMessage>,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    frame!(cx, run);
    Ok(
        crate::accounts::archive::filing::messages(state, relay, run, channel, thread, high, &rows)
            .await
            .unwrap_or_else(crate::accounts::db::import::frame_failed),
    )
}

/// `AdminOp::ImportCursors`.
pub(super) async fn on_import_cursors(cx: &Cx<'_>, after: u64) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    crate::accounts::db::import::cursors(relay, after).await
}

/// `AdminOp::MoveAccounts`.
pub(super) async fn on_move_accounts(
    cx: &Cx<'_>,
    search: String,
    offset: u32,
    filter: MoveFilter,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !scope::allowed(scopes, "users:read") {
        return Ok(refused("Admin", "You may not read the list of accounts."));
    }
    let star = crate::accounts::is_star(scopes);
    Ok(answered(
        crate::accounts::placeholder::dashboard::move_accounts(relay, star, search, offset, filter)
            .await,
    ))
}

/// `AdminOp::MoveStatus`.
pub(super) async fn on_move_status(cx: &Cx<'_>) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    Ok(answered(
        crate::accounts::placeholder::dashboard::move_status(relay).await,
    ))
}

/// `AdminOp::MoveExcluded`.
pub(super) async fn on_move_excluded(cx: &Cx<'_>, after: String) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    let after = if after.is_empty() {
        Some(0)
    } else {
        crate::accounts::db::archive::id_of(&after)
    };
    let Some(after) = after else {
        return Ok(refused("Admin", NOT_A_DISCORD_ID));
    };
    Ok(answered(
        crate::accounts::placeholder::left_out::excluded_page(relay, after).await,
    ))
}

/// `AdminOp::MoveExclude`.
pub(super) async fn on_move_exclude(
    cx: &Cx<'_>,
    dc_id: String,
    on: bool,
    erase: bool,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    let Some(dc_id) = crate::accounts::db::archive::id_of(&dc_id) else {
        return Ok(refused("Admin", NOT_A_DISCORD_ID));
    };
    if let Some(reason) =
        crate::accounts::placeholder::left_out::exclude_refusal(relay, dc_id, on).await?
    {
        return Ok(refused("Admin", reason));
    }
    // It removes for good, as `RemovePosts` does
    step_up!(cx);
    Ok(answered(
        crate::accounts::left_out::exclude(state, relay, session_id, dc_id, on, erase).await,
    ))
}

/// `AdminOp::ImportUndoPreview`.
pub(super) async fn on_import_undo_preview(cx: &Cx<'_>, run: i64) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    Ok(answered(
        crate::accounts::db::import::undo_preview(relay, run).await,
    ))
}

/// `AdminOp::ImportUndo`.
pub(super) async fn on_import_undo(cx: &Cx<'_>, run: i64) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let ctx = cx.ctx;
    let scopes = &cx.scopes;
    let actor = cx.actor();
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    let active = state.import.lock().await;
    if let Some(reason) =
        crate::accounts::import::undo_refusal(state, relay, session_id, &active, run).await?
    {
        return Ok(refused("Admin", reason));
    }
    // On each call: past ten minutes the panel asks again
    step_up!(cx);
    Ok(answered(
        crate::accounts::import::undo(state, relay, session_id, ctx, actor, active, run).await,
    ))
}

/// `AdminOp::ArchiveDelete`.
pub(super) async fn on_archive_delete(cx: &Cx<'_>, target: ArchiveTarget) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused(
            "Admin",
            "Only an admin may delete what came from Discord.",
        ));
    }
    let (author, wish) = match crate::accounts::archive::wishes::delete_target(state, &target).await
    {
        Ok(what) => what,
        Err(reason) => return Ok(refused("Admin", reason)),
    };
    // Gone for good: not a step for one stolen session
    step_up!(cx);
    Ok(answered(
        crate::accounts::archive::wishes::delete(state, relay, session_id, author, &wish).await,
    ))
}

/// `AdminOp::ArchiveWishes`.
pub(super) async fn on_archive_wishes(
    cx: &Cx<'_>,
    after: Option<ArchiveWish>,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", NOT_STAR));
    }
    Ok(answered(
        crate::accounts::db::archive::wishes::wishes_page(relay, after).await,
    ))
}

pub(super) const NOT_STAR: &str = "Only an admin may import.";

pub(super) const NOT_STAR_POWER: &str = "Only an admin may answer for what waits.";

pub(super) const NOT_A_DISCORD_ID: &str = "That is not a Discord id.";
