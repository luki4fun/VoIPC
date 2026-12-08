//! Admin steps on accounts (l4f): the list, one account and its history, granting and revoking
//! groups, and a reset of its second factor.

use super::*;
use l4f_accounts::scope;
use voipc_protocol::types::AuditRow;

/// `AdminOp::Users`.
pub(super) async fn on_users(cx: &Cx<'_>, search: String, offset: u32) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    // Who was banned on Discord is `*`'s. Whoever may not read this hears it from l4f
    if scope::allowed(scopes, "users:read") && !crate::accounts::is_star(scopes) {
        return Ok(answered(
            crate::accounts::placeholder::dashboard::users_page(relay, search, offset).await,
        ));
    }
    let q = Some(search.trim()).filter(|s| !s.is_empty());
    match a.list_users(actor, q, PAGE, offset).await {
        Ok((users, total)) => out(AdminReply::Users {
            search,
            offset,
            total: total.clamp(0, u32::MAX as i64) as u32,
            users: users.iter().map(admin_user).collect(),
        }),
        Err(e) => Ok(no(e)),
    }
}

/// `AdminOp::User`.
pub(super) async fn on_user(cx: &Cx<'_>, id: [u8; 16]) -> Result<AccountReply> {
    let relay = cx.relay;
    let actor = cx.actor();
    Ok(user_reply(relay, actor, AccountId(id)).await)
}

/// `AdminOp::Grant`.
pub(super) async fn on_grant(cx: &Cx<'_>, id: [u8; 16], group: String) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    need!(cx, "users:admin");
    if holds_power(relay, &group).await {
        if let Some(r) = may_give_power(cx, AccountId(id)).await? {
            return Ok(r);
        }
    }
    if let Err(e) = a.grant_role(ctx, actor, AccountId(id), &group).await {
        return Ok(no(e));
    }
    // Given by hand, it no longer waits for the owner's OK
    if let Some((role, _)) = relay.waiting_row(AccountId(id), &group).await? {
        relay.waiting_drop(AccountId(id), role).await?;
    }
    granted(state, relay, id).await;
    Ok(user_reply(relay, actor, AccountId(id)).await)
}

/// `AdminOp::Revoke`.
pub(super) async fn on_revoke(cx: &Cx<'_>, id: [u8; 16], group: String) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    need!(cx, "users:admin");
    let power = holds_power(relay, &group).await;
    if power {
        step_up!(cx);
    }
    if let Err(e) = a.revoke_role(ctx, actor, AccountId(id), &group).await {
        return Ok(no(e));
    }
    if let Some(sid) = online(state, &id) {
        if power {
            // l4f ended its sessions: the connection's too
            crate::session::eject(
                state,
                sid,
                "Your groups on this server changed. Sign in again.",
            )
            .await;
        } else {
            told(state, relay, sid, AccountId(id)).await;
        }
    }
    crate::accounts::refresh_chat_mods(state).await;
    crate::gates::prune_soon(state);
    Ok(user_reply(relay, actor, AccountId(id)).await)
}

/// `AdminOp::Reset2fa`.
pub(super) async fn on_reset2fa(cx: &Cx<'_>, id: [u8; 16]) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    need!(cx, "users:admin");
    step_up!(cx);
    if let Err(e) = a.reset_2fa(ctx, actor, AccountId(id)).await {
        return Ok(no(e));
    }
    if let Some(sid) = online(state, &id) {
        crate::session::force_disconnect(
            state,
            sid,
            "An admin reset your two-factor codes. Sign in with your password.",
        )
        .await;
    }
    Ok(user_reply(relay, actor, AccountId(id)).await)
}

/// What an account's history shows here: what admins and the account did
/// to its access, not every sign-in.
pub(super) const AUDIT_EVENTS: &[&str] = &[
    "account_delete",
    "devkey_add",
    "devkey_revoke",
    "disable",
    "enable",
    "invite_create",
    "invite_revoke",
    "invite_link_new",
    "invite_link_revoke",
    "invite_link_used",
    "password_change",
    "profile_reset",
    "recovery_new",
    "register",
    "rename",
    "role_grant",
    "role_revoke",
    "totp_off",
    "totp_on",
    "totp_reset",
];

/// Whether the group hands out privileges (an unknown one is checked by l4f).
pub(super) async fn holds_power(relay: &Relay, group: &str) -> bool {
    !matches!(relay.store().role_by_name(group.trim()).await, Ok(Some(r)) if r.scopes.is_empty())
}

pub(super) async fn user_reply(relay: &Relay, actor: Actor<'_>, id: AccountId) -> AccountReply {
    let detail = match relay.accounts.user_detail(actor, id).await {
        Ok(d) => d,
        Err(e) => return no(e),
    };
    // After l4f's check: without `users:read` this id is answered as any other is
    if !crate::accounts::is_star(actor.scopes) && relay.banned_place(id).await.unwrap_or(true) {
        return no(Error::NotFound);
    }
    let mut names: HashMap<AccountId, Option<String>> = HashMap::new();
    let mut audit = Vec::new();
    for e in detail
        .audit
        .iter()
        .filter(|e| AUDIT_EVENTS.contains(&e.event.as_str()))
    {
        let actor = name_of(relay, &mut names, e.actor_id.filter(|a| *a != id)).await;
        audit.push(AuditRow {
            event: e.event.clone(),
            actor,
            detail: e.detail.clone(),
            at: e.at,
        });
    }
    AccountReply::Admin(AdminReply::User {
        user: admin_user(&detail.user),
        groups: detail.roles.into_iter().map(|r| r.name).collect(),
        audit,
    })
}

/// Handing out power: refused for an account nobody has opened yet, as it would go to whoever
/// opens it next; otherwise the fresh code it asks first.
pub(super) async fn may_give_power(cx: &Cx<'_>, who: AccountId) -> Result<Option<AccountReply>> {
    // It would go to whoever opens the account next
    if cx.relay.power_would_wait(who).await? {
        return Ok(Some(refused("Admin", NOT_OPENED)));
    }
    Ok(cx.step_up().await)
}

/// Power given to `id`: its session, if online, is told; the chat's moderators and the gates
/// follow.
pub(super) async fn granted(state: &Arc<ServerState>, relay: &Relay, id: [u8; 16]) {
    if let Some(sid) = online(state, &id) {
        told(state, relay, sid, AccountId(id)).await;
    }
    // They may be away, where no session's scopes change
    crate::accounts::refresh_chat_mods(state).await;
    crate::gates::prune_soon(state);
}

pub(super) const NOT_OPENED: &str = "Nobody has opened this account yet.";

/// Someone online hears of a change made to them. Their connection may be ending just now,
/// and that must not leave the admin who made it without an answer: an `Err` from here is
/// only logged by the read loop, and the admin's panel would wait on.
pub(super) async fn told(state: &Arc<ServerState>, relay: &Relay, session_id: u32, id: AccountId) {
    if let Err(e) = crate::accounts::refresh(state, relay, session_id, id).await {
        tracing::warn!("telling an account of a change: {e:#}");
    }
}

pub(super) fn online(state: &ServerState, account: &[u8; 16]) -> Option<u32> {
    state.account_sessions.get(account).map(|s| *s)
}
