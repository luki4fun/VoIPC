//! Admin steps on groups: the list, saving, deleting, their look and order, and who is in one.

use super::*;
use l4f_accounts::scope;
use l4f_accounts::service::RoleForm;
use voipc_protocol::types::GroupInfo;

/// `AdminOp::Groups`.
pub(super) async fn on_groups(cx: &Cx<'_>) -> Result<AccountReply> {
    let relay = cx.relay;
    let actor = cx.actor();
    Ok(groups_reply(relay, actor).await)
}

/// `AdminOp::GroupSave`.
pub(super) async fn on_group_save(
    cx: &Cx<'_>,
    create: bool,
    group: GroupInfo,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    need!(cx, "roles:admin");
    if !create
        && !crate::accounts::no_power_over_anyone(&group.scopes)
        && relay
            .imported_groups
            .contains_key(&group.name.trim().to_ascii_lowercase())
    {
        return Ok(refused(
            "Admin",
            "This group came from Discord and reaches people who have not signed in yet. Use its -power group.",
        ));
    }
    if !relay.group_save_fits(create, &group).await? {
        return Ok(refused(
            "Admin",
            "One group list cannot hold that: shorten a description.",
        ));
    }
    step_up!(cx);
    let form = RoleForm {
        name: &group.name,
        description: &group.description,
        badge: &group.badge,
        scopes: &group.scopes,
    };
    let r = if create {
        a.create_role(ctx, actor, form).await.map(|_| ())
    } else {
        a.update_role(ctx, actor, form).await
    };
    if let Err(e) = r {
        return Ok(no(e));
    }
    // Its holders' privileges and badges, wherever they are: in its own task, since it
    // reads every connected account, and in this frame it held the admin's own
    // connection for as long
    let all = state.clone();
    tokio::spawn(async move {
        crate::accounts::revalidate(&all).await;
        crate::gates::prune_soon(&all);
    });
    crate::layout::send_styles_all(state).await;
    Ok(groups_reply(relay, actor).await)
}

/// `AdminOp::GroupDelete`.
pub(super) async fn on_group_delete(cx: &Cx<'_>, name: String) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let ctx = cx.ctx;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    need!(cx, "roles:admin");
    step_up!(cx);
    // As `delete_role` reads it, or " CREW " would pass this and delete what a gate names
    let name = name.trim().to_ascii_lowercase();
    match crate::gates::uses(state, session_id, &name).await {
        Some(Some(channel)) => {
            return Ok(refused(
                "Admin",
                &format!("#{channel} lets in or speaks by this group. Change that channel first."),
            ));
        }
        Some(None) => {
            return Ok(refused(
                "Admin",
                "A channel you cannot see lets in or speaks by this group. An admin can change it.",
            ));
        }
        None => {}
    }
    let from_a_role = relay.group_ledger_row(&name).await?;
    if let Err(e) = a.delete_role(ctx, actor, &name).await {
        return Ok(no(e));
    }
    if let Some(row) = from_a_role {
        relay.group_deleted_here(row).await?;
    }
    crate::accounts::placeholder::load(relay).await?;
    crate::accounts::revalidate(state).await;
    crate::layout::send_styles_all(state).await;
    Ok(groups_reply(relay, actor).await)
}

/// `AdminOp::GroupStyle`.
pub(super) async fn on_group_style(
    cx: &Cx<'_>,
    name: String,
    color: Option<u32>,
    section: bool,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let scopes = &cx.scopes;
    let actor = cx.actor();
    if !scope::covers(scopes, &["roles:admin".to_string()]) {
        return Ok(refused("Admin", "You may not change groups."));
    }
    if color.is_some_and(|c| c > 0xff_ffff) {
        return Ok(refused("Admin", "That is not a colour."));
    }
    let Some(role) = relay
        .store()
        .roles()
        .await?
        .into_iter()
        .find(|r| r.name == name)
    else {
        return Ok(refused("Admin", "No such group."));
    };
    if !scope::covers(scopes, &role.scopes) {
        return Ok(refused("Admin", "You may not change that group."));
    }
    relay.group_style_put(role.id, color, section).await?;
    crate::layout::send_styles_all(state).await;
    Ok(groups_reply(relay, actor).await)
}

/// `AdminOp::GroupOrder`.
pub(super) async fn on_group_order(cx: &Cx<'_>, names: Vec<String>) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let scopes = &cx.scopes;
    let actor = cx.actor();
    if !scope::covers(scopes, &["roles:admin".to_string()]) {
        return Ok(refused("Admin", "You may not change groups."));
    }
    let now = relay.groups_in_order().await?;
    let mut asked = names.clone();
    asked.sort();
    let mut held: Vec<&str> = now.iter().map(|(r, _)| r.name.as_str()).collect();
    held.sort();
    if asked != held {
        return Ok(refused("Admin", "The groups changed meanwhile. Try again."));
    }
    // A row's top badge and its section go by this: a group they could not
    // have made themselves stays where it is, and nothing crosses it
    let mut side = HashMap::new();
    let mut crossed = 0;
    for (i, (role, _)) in now.iter().enumerate() {
        if !scope::covers(scopes, &role.scopes) {
            if names[i] != role.name {
                return Ok(refused(
                    "Admin",
                    &format!(
                        "You may not move {}, or put a group in its place.",
                        role.name
                    ),
                ));
            }
            crossed += 1;
        }
        side.insert(role.name.as_str(), crossed);
    }
    let mut crossed = 0;
    for (i, (role, _)) in now.iter().enumerate() {
        if !scope::covers(scopes, &role.scopes) {
            crossed += 1;
        }
        if side.get(names[i].as_str()) != Some(&crossed) {
            return Ok(refused(
                "Admin",
                "A group cannot move past one you could not have made.",
            ));
        }
    }
    for (i, name) in names.iter().enumerate() {
        if let Some((role, _)) = now.iter().find(|(r, _)| r.name == *name) {
            relay.group_position_put(role.id, i as i64).await?;
        }
    }
    // Not a whole server's rows again: clients sort what they have
    crate::layout::send_styles_all(state).await;
    Ok(groups_reply(relay, actor).await)
}

/// `AdminOp::GroupMembers`.
pub(super) async fn on_group_members(
    cx: &Cx<'_>,
    name: String,
    offset: u32,
) -> Result<AccountReply> {
    let relay = cx.relay;
    let scopes = &cx.scopes;
    let actor = cx.actor();
    let a = &cx.relay.accounts;
    // l4f first, for its refusals
    let (users, total) = match a.role_members(actor, &name, PAGE, offset).await {
        Ok(_) if !crate::accounts::is_star(scopes) => {
            match crate::accounts::placeholder::dashboard::members_not_banned(relay, &name, offset)
                .await
            {
                Ok(page) => page,
                Err(e) => return Ok(answered(Err(e))),
            }
        }
        Ok((users, total)) => (users.iter().map(admin_user).collect(), total),
        Err(e) => return Ok(no(e)),
    };
    out(AdminReply::Members {
        name,
        offset,
        total: total.clamp(0, u32::MAX as i64) as u32,
        users,
    })
}

/// In the server's order.
pub(super) async fn groups_reply(relay: &Relay, actor: Actor<'_>) -> AccountReply {
    if let Err(e) = relay.accounts.roles(actor).await {
        return no(e);
    }
    match relay.groups_in_order().await {
        Ok(roles) => AccountReply::Admin(AdminReply::Groups {
            groups: roles
                .into_iter()
                .map(|(r, _)| GroupInfo {
                    name: r.name,
                    description: r.description,
                    badge: r.badge.unwrap_or_default(),
                    scopes: r.scopes,
                    builtin: r.builtin,
                })
                .collect(),
        }),
        Err(e) => {
            tracing::warn!("reading groups: {e:#}");
            refused("Admin", "Could not read the groups.")
        }
    }
}
