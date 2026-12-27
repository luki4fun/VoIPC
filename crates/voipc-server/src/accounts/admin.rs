//! `AccountRequest::Admin` (1.7): each admin step from the app (`AdminOp`) routed to its area in
//! `admin/`, with what the areas share: who asks (`Cx`), the step checks that take it (`need!`
//! first where an answer says what exists, `step_up!` for a fresh code, `frame!` for a run's
//! frame; l4f checks every scope again through `Actor`), and the answers several areas give.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use l4f_accounts::model::{AccountId, User};
use l4f_accounts::service::{Actor, Ctx, Error, SecondFactor};
use voipc_protocol::messages::{AccountReply, AdminOp, AdminReply};
use voipc_protocol::types::AdminUser;

use super::requests::AccountCx;
use super::{refused, Relay};
use crate::state::ServerState;

// The steps' own checks, each a `return` from the step that runs it (its context: `Cx`).
// A step that hands out power asks for a fresh code first
macro_rules! step_up {
    ($cx:expr) => {
        if let Some(r) = $cx.step_up().await {
            return Ok(r);
        }
    };
}
// Power first: what these steps answer past here says which groups and unopened
// accounts exist. l4f checks again, with the target.
macro_rules! need {
    ($cx:expr, $scope:expr) => {
        if !l4f_accounts::scope::allowed(&$cx.scopes, $scope) {
            return Ok($crate::accounts::admin::no(
                l4f_accounts::service::Error::Forbidden,
            ));
        }
    };
}
// A frame of a run: `*`, and the run is this session's. Gives the run's guild
macro_rules! frame {
    ($cx:expr, $run:expr) => {
        match $crate::accounts::import::frame(
            $cx.state,
            $cx.relay,
            $cx.session_id,
            &$cx.scopes,
            $run,
        )
        .await
        {
            Ok(Ok(guild)) => guild,
            Ok(Err(r)) => return Ok(r),
            Err(e) => return Ok($crate::accounts::db::import::frame_failed(e)),
        }
    };
}

mod groups;
mod invites;
mod layout;
mod moderation;
mod moving;
mod profile;
mod users;

/// Accounts a page of the user list holds.
const PAGE: u32 = 50;
/// How long a code given for a step-up lasts.
const STEP_UP: Duration = Duration::from_secs(10 * 60);

fn no(e: Error) -> AccountReply {
    refused("Admin", e.message())
}

fn admin_user(u: &User) -> AdminUser {
    AdminUser {
        id: u.id.0,
        name: u.username.clone(),
        totp: u.totp_enabled,
        created_at: u.created_at,
    }
}

/// Who asks an admin step, and with what (rule 7): the relay, the session and its account, the
/// account's powers, and the code and the ask that came with the step.
struct Cx<'a> {
    state: &'a Arc<ServerState>,
    relay: &'a Relay,
    session_id: u32,
    user: &'a User,
    ctx: &'a Ctx,
    code: Option<String>,
    ask: Option<u32>,
    scopes: Vec<String>,
}

impl Cx<'_> {
    /// The account acting, as l4f checks it.
    fn actor(&self) -> Actor<'_> {
        Actor {
            user: self.user,
            scopes: &self.scopes,
        }
    }

    /// `None` once the session has a fresh step-up (now, with `code`, or within
    /// the last ten minutes); otherwise what to answer.
    async fn step_up(&self) -> Option<AccountReply> {
        let (state, relay, session_id, user, ctx) =
            (self.state, self.relay, self.session_id, self.user, self.ctx);
        let code = self.code.as_deref();
        if state.stepped_up_within(session_id, STEP_UP) {
            return None;
        }
        let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) else {
            return Some(AccountReply::Admin(AdminReply::StepUp));
        };
        if let Err(e) = relay
            .accounts
            .second_factor_check(ctx, user, SecondFactor::Totp(code))
            .await
        {
            return Some(no(e));
        }
        state.mark_stepped_up(session_id);
        None
    }
}

/// An admin step's answer.
fn out(r: AdminReply) -> Result<AccountReply> {
    Ok(AccountReply::Admin(r))
}

/// The steps whose effect outlives whoever took them: a demoted admin's own must not undo the
/// demotion.
fn hands_out_power(op: &AdminOp) -> bool {
    matches!(
        op,
        AdminOp::Grant { .. }
            | AdminOp::GroupSave { .. }
            | AdminOp::PowerAnswer { .. }
            | AdminOp::InviteLinkNew { .. }
    )
}

/// What the account on `session_id` may do by the database, and by its session: a demotion is
/// in the first a moment before it reaches the second. None once its sign-in has ended.
async fn held_now(relay: &Relay, state: &ServerState, session_id: u32) -> Result<Vec<String>> {
    let token = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.token.clone()));
    let Some(token) = token else {
        return Ok(Vec::new());
    };
    let held = relay
        .accounts
        .session_from_token(&token, l4f_accounts::util::now())
        .await?
        .map_or_else(Vec::new, |(_, _, scopes)| scopes);
    // Put out while that was read
    if state.scopes_of(session_id).is_empty() {
        return Ok(Vec::new());
    }
    Ok(held)
}

/// Routes one admin step to its area (`admin/`); the step holds the rules.
pub(super) async fn handle(
    rq: &AccountCx<'_>,
    op: AdminOp,
    code: Option<String>,
) -> Result<AccountReply> {
    let (state, session_id) = (rq.state, rq.session_id);
    let scopes = if hands_out_power(&op) {
        held_now(rq.relay, state, session_id).await?
    } else {
        state.scopes_of(session_id)
    };
    let cx = Cx {
        state,
        relay: rq.relay,
        session_id,
        user: rq.user,
        ctx: rq.ctx,
        code,
        ask: rq.ask,
        scopes,
    };
    match op {
        AdminOp::Users { search, offset } => users::on_users(&cx, search, offset).await,
        AdminOp::User { id } => users::on_user(&cx, id).await,
        AdminOp::Grant { id, group } => users::on_grant(&cx, id, group).await,
        AdminOp::Revoke { id, group } => users::on_revoke(&cx, id, group).await,
        AdminOp::Reset2fa { id } => users::on_reset2fa(&cx, id).await,
        AdminOp::Groups => groups::on_groups(&cx).await,
        AdminOp::GroupSave { create, group } => groups::on_group_save(&cx, create, group).await,
        AdminOp::GroupDelete { name } => groups::on_group_delete(&cx, name).await,
        AdminOp::GroupStyle {
            name,
            color,
            section,
        } => groups::on_group_style(&cx, name, color, section).await,
        AdminOp::ProfileReset { id, name, picture } => {
            profile::on_profile_reset(&cx, id, name, picture).await
        }
        AdminOp::ServerProfileSet { name, description } => {
            profile::on_server_profile_set(&cx, name, description).await
        }
        AdminOp::ServerIconSet { image } => profile::on_server_icon_set(&cx, image).await,
        AdminOp::InviteLinks => invites::on_invite_links(&cx).await,
        AdminOp::InviteLinkNew {
            max_uses,
            days,
            group,
        } => invites::on_invite_link_new(&cx, max_uses, days, group).await,
        AdminOp::InviteLinkRevoke { id } => invites::on_invite_link_revoke(&cx, id).await,
        AdminOp::GroupOrder { names } => groups::on_group_order(&cx, names).await,
        AdminOp::GroupMembers { name, offset } => groups::on_group_members(&cx, name, offset).await,
        AdminOp::Invites => invites::on_invites(&cx).await,
        AdminOp::InviteNew { name, days } => invites::on_invite_new(&cx, name, days).await,
        AdminOp::InviteRevoke { id } => invites::on_invite_revoke(&cx, id).await,
        AdminOp::GateGet { channel_id } => layout::on_gate_get(&cx, channel_id).await,
        AdminOp::GateSet { channel_id, gate } => layout::on_gate_set(&cx, channel_id, gate).await,
        AdminOp::ChannelSave {
            id,
            name,
            description,
            text,
            auto_join,
            category,
            gate,
        } => {
            layout::on_channel_save(&cx, id, name, description, text, auto_join, category, gate)
                .await
        }
        AdminOp::ChannelDelete { id } => layout::on_channel_delete(&cx, id).await,
        AdminOp::CategorySave { id, name } => layout::on_category_save(&cx, id, name).await,
        AdminOp::CategoryDelete { id } => layout::on_category_delete(&cx, id).await,
        AdminOp::LayoutSet {
            categories,
            channels,
        } => layout::on_layout_set(&cx, categories, channels).await,
        AdminOp::WelcomeSet { channel_id } => layout::on_welcome_set(&cx, channel_id).await,
        AdminOp::ModLog { before } => moderation::on_mod_log(&cx, before).await,
        AdminOp::ModNote {
            channel_id,
            target,
            message,
            on,
        } => moderation::on_mod_note(&cx, channel_id, target, message, on).await,
        AdminOp::RemovePosts { name, window_secs } => {
            moderation::on_remove_posts(&cx, name, window_secs).await
        }
        AdminOp::ImportFacts => moving::on_import_facts(&cx).await,
        AdminOp::ImportBegin {
            guild_id,
            options,
            backup_taken,
        } => moving::on_import_begin(&cx, guild_id, options, backup_taken).await,
        AdminOp::ImportEnd { run, report } => moving::on_import_end(&cx, run, report).await,
        AdminOp::ImportReport { run } => moving::on_import_report(&cx, run).await,
        AdminOp::ImportRoles { run, roles } => moving::on_import_roles(&cx, run, roles).await,
        AdminOp::ImportMembers { run, members } => {
            moving::on_import_members(&cx, run, members).await
        }
        AdminOp::ImportBans { run, bans } => moving::on_import_bans(&cx, run, bans).await,
        AdminOp::PowerWaiting { offset } => moving::on_power_waiting(&cx, offset).await,
        AdminOp::PowerAnswer { id, group, grant } => {
            moving::on_power_answer(&cx, id, group, grant).await
        }
        AdminOp::ImportCategories { run, rows } => {
            moving::on_import_categories(&cx, run, rows).await
        }
        AdminOp::ImportChannels { run, rows } => moving::on_import_channels(&cx, run, rows).await,
        AdminOp::ImportEmote { run, dc_id, name } => {
            moving::on_import_emote(&cx, run, dc_id, name).await
        }
        AdminOp::ImportThreads { run, rows } => moving::on_import_threads(&cx, run, rows).await,
        AdminOp::ImportMessages {
            run,
            channel,
            thread,
            high,
            rows,
        } => moving::on_import_messages(&cx, run, channel, thread, high, rows).await,
        AdminOp::ImportCursors { after } => moving::on_import_cursors(&cx, after).await,
        AdminOp::MoveAccounts {
            search,
            offset,
            filter,
        } => moving::on_move_accounts(&cx, search, offset, filter).await,
        AdminOp::MoveStatus => moving::on_move_status(&cx).await,
        AdminOp::MoveExcluded { after } => moving::on_move_excluded(&cx, after).await,
        AdminOp::MoveExclude { dc_id, on, erase } => {
            moving::on_move_exclude(&cx, dc_id, on, erase).await
        }
        AdminOp::ImportUndoPreview { run } => moving::on_import_undo_preview(&cx, run).await,
        AdminOp::ImportUndo { run } => moving::on_import_undo(&cx, run).await,
        AdminOp::ArchiveDelete { target } => moving::on_archive_delete(&cx, target).await,
        AdminOp::ArchiveWishes { after } => moving::on_archive_wishes(&cx, after).await,
    }
}

/// An answer whatever came of it: an `Err` from here is only logged by the read loop, and the
/// panel would wait on, or never ask for the rest of an undo.
pub(super) fn answered(r: Result<AccountReply>) -> AccountReply {
    r.unwrap_or_else(|e| {
        tracing::warn!("an admin's step: {e:#}");
        refused("Admin", "That did not go through. Try it again.")
    })
}

/// An account's name, looked up once per reply.
async fn name_of(
    relay: &Relay,
    names: &mut HashMap<AccountId, Option<String>>,
    a: Option<AccountId>,
) -> Option<String> {
    let a = a?;
    if let Some(n) = names.get(&a) {
        return n.clone();
    }
    let n = relay
        .store()
        .user_by_id(a)
        .await
        .ok()
        .flatten()
        .map(|u| u.username);
    names.insert(a, n.clone());
    n
}
