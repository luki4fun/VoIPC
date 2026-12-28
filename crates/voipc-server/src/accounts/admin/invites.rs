//! Admin steps on invites: the personal ones and the links many people can sign up with.

use super::*;
use crate::config::RegistrationMode;
use l4f_accounts::scope;
use voipc_protocol::types::InviteInfo;

/// `AdminOp::InviteLinks`.
pub(super) async fn on_invite_links(cx: &Cx<'_>) -> Result<AccountReply> {
    let relay = cx.relay;
    if let Some(r) = may_invite(cx) {
        return Ok(r);
    }
    links_reply(relay).await
}

/// `AdminOp::InviteLinkNew`.
pub(super) async fn on_invite_link_new(
    cx: &Cx<'_>,
    max_uses: u32,
    days: u32,
    group: Option<String>,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let user = cx.user;
    if let Some(r) = may_invite(cx) {
        return Ok(r);
    }
    if relay.registration == RegistrationMode::Closed {
        return Ok(refused(
            "Admin",
            "Sign-up is closed here: a link would let nobody in.",
        ));
    }
    if !(1..=crate::accounts::links::MAX_USES).contains(&max_uses)
        || days > crate::accounts::links::MAX_DAYS
    {
        return Ok(refused("Admin", "That is outside what a link can be."));
    }
    let group = group.filter(|g| !g.trim().is_empty());
    if let Some(name) = &group {
        let role = relay.store().role_by_name(name).await?;
        let Some(role) = role.filter(|r| crate::accounts::no_power_over_anyone(&r.scopes)) else {
            return Ok(refused(
                "Admin",
                "A link's starting group must hold no privileges, Share history aside: anyone with the link gets it.",
            ));
        };
        if !scope::covers(&cx.scopes, &role.scopes) {
            return Ok(refused(
                "Admin",
                "That group holds a privilege you do not have yourself.",
            ));
        }
    }
    match relay
        .link_new(max_uses, days, group.as_deref(), user.id)
        .await?
    {
        Some((code, id)) => {
            let what = format!(
                "{id}: {max_uses} people{}",
                group
                    .as_deref()
                    .map(|g| format!(", starting in {g}"))
                    .unwrap_or_default()
            );
            relay
                .store()
                .audit(Some(user.id), Some(user.id), "invite_link_new", &what, "")
                .await?;
            out(AdminReply::InviteLinkCode { code })
        }
        None => Ok(refused(
            "Admin",
            "This server keeps 100 links at most. Revoke one first.",
        )),
    }
}

/// `AdminOp::InviteLinkRevoke`.
pub(super) async fn on_invite_link_revoke(cx: &Cx<'_>, id: String) -> Result<AccountReply> {
    let relay = cx.relay;
    let user = cx.user;
    if let Some(r) = may_invite(cx) {
        return Ok(r);
    }
    if relay.link_revoke(&id).await? {
        relay
            .store()
            .audit(Some(user.id), Some(user.id), "invite_link_revoke", &id, "")
            .await?;
    }
    links_reply(relay).await
}

/// `AdminOp::Invites`.
pub(super) async fn on_invites(cx: &Cx<'_>) -> Result<AccountReply> {
    let relay = cx.relay;
    let actor = cx.actor();
    Ok(invites_reply(relay, actor).await)
}

/// `AdminOp::InviteNew`.
pub(super) async fn on_invite_new(
    cx: &Cx<'_>,
    name: Option<String>,
    days: u8,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if relay.registration == RegistrationMode::Closed && name.is_none() {
        return Ok(refused(
            "Admin",
            "Sign-up is closed here: an invite names the account it makes.",
        ));
    }
    match a
        .invite_create(ctx, actor, name.as_deref(), i64::from(days))
        .await
    {
        Ok(code) => out(AdminReply::InviteCode { code }),
        Err(e) => Ok(no(e)),
    }
}

/// `AdminOp::InviteRevoke`.
pub(super) async fn on_invite_revoke(cx: &Cx<'_>, id: String) -> Result<AccountReply> {
    let relay = cx.relay;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    if let Err(e) = a.invite_revoke(ctx, actor, &id).await {
        return Ok(no(e));
    }
    Ok(invites_reply(relay, actor).await)
}

pub(super) async fn links_reply(relay: &Relay) -> Result<AccountReply> {
    Ok(AccountReply::Admin(AdminReply::InviteLinks {
        links: relay.links().await?,
    }))
}

pub(super) async fn invites_reply(relay: &Relay, actor: Actor<'_>) -> AccountReply {
    let invites = match relay.accounts.invites(actor).await {
        Ok(i) => i,
        Err(e) => return no(e),
    };
    let mut names = HashMap::new();
    let mut out = Vec::new();
    for i in invites {
        out.push(InviteInfo {
            id: i.id,
            name: i.username,
            created_by: name_of(relay, &mut names, i.created_by).await,
            expires_at: i.expires_at,
            used_by: name_of(relay, &mut names, i.used_by).await,
        });
    }
    AccountReply::Admin(AdminReply::Invites { invites: out })
}

/// Invites take `users:admin`.
fn may_invite(cx: &Cx<'_>) -> Option<AccountReply> {
    if scope::allowed(&cx.scopes, "users:admin") {
        None
    } else {
        Some(refused("Admin", "You may not manage invites."))
    }
}
