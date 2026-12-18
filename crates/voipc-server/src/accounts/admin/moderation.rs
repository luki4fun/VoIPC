//! Admin steps of moderation: the log, a moderator's note, and removing what a banned person posted.

use super::*;
use crate::accounts::Powers;
use l4f_accounts::scope;
use voipc_protocol::types::ChannelId;

/// `AdminOp::ModLog`.
pub(super) async fn on_mod_log(cx: &Cx<'_>, before: i64) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let scopes = &cx.scopes;
    if !scope::allowed(scopes, crate::accounts::MODLOG) {
        return Ok(refused("Admin", "You may not read the moderation log."));
    }
    Ok(crate::accounts::modlog::page(state, relay, session_id, scopes, before).await)
}

/// `AdminOp::ModNote`.
pub(super) async fn on_mod_note(
    cx: &Cx<'_>,
    channel_id: ChannelId,
    target: String,
    message: String,
    on: bool,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let scopes = &cx.scopes;
    if !scope::allowed(scopes, crate::accounts::HIDE) {
        return Ok(refused("Admin", "You may not hide messages."));
    }
    Ok(
        crate::accounts::modlog::note(state, relay, session_id, channel_id, &target, &message, on)
            .await,
    )
}

/// `AdminOp::RemovePosts`.
pub(super) async fn on_remove_posts(
    cx: &Cx<'_>,
    name: String,
    window_secs: u32,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let scopes = &cx.scopes;
    if !state.can(session_id, Powers::BAN) && !state.can(session_id, Powers::BANS) {
        return Ok(refused("Admin", "You may not remove posts."));
    }
    let who = match crate::accounts::modlog::removal_of(
        state,
        relay,
        session_id,
        scopes,
        &name,
        window_secs,
    )
    .await?
    {
        Ok(who) => who,
        Err(reason) => return Ok(refused("Admin", reason)),
    };
    // Gone for good: not a step for one stolen session
    step_up!(cx);
    Ok(crate::accounts::modlog::remove_posts(state, relay, session_id, who).await)
}
