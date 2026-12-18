//! Admin steps on how people and this server are shown (`accounts::profile`): clearing a
//! member's name or picture, and the server's name, description and icon.

use super::*;
use l4f_accounts::scope;

/// `AdminOp::ProfileReset`.
pub(super) async fn on_profile_reset(
    cx: &Cx<'_>,
    id: [u8; 16],
    name: bool,
    picture: bool,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let session_id = cx.session_id;
    let user = cx.user;
    let scopes = &cx.scopes;
    if !scope::allowed(scopes, crate::accounts::PROFILES) {
        return Ok(refused("Admin", "You may not change profiles."));
    }
    let target = relay.store().user_scopes(AccountId(id)).await?;
    if !scope::covers(scopes, &crate::accounts::without_share(&target)) {
        return Ok(refused("Admin", "You may not change that account."));
    }
    if !name && !picture {
        return Ok(refused("Admin", "That clears nothing."));
    }
    // Each goes to everyone connected, and writes a row
    if !state.spend(session_id, |s| &mut s.state_change_rate) {
        return Ok(refused("Admin", crate::accounts::profile::TOO_FAST));
    }
    let cleared = match (name, picture) {
        (true, true) => "name and picture",
        (true, false) => "name",
        _ => "picture",
    };
    let Some(whose) = relay.store().user_by_id(AccountId(id)).await? else {
        return Ok(refused("Admin", "No such account."));
    };
    let row = crate::accounts::db::modlog::Entry {
        action: "profile_reset",
        target: Some(id),
        target_name: &whose.username,
        detail: cleared,
        ..Default::default()
    };
    if let Err(e) = crate::accounts::modlog::put(state, session_id, row).await {
        tracing::warn!("keeping a profile reset: {e:#}");
        return Ok(refused("Admin", "That could not be kept."));
    }
    if name {
        relay.profile_name_put(AccountId(id), None).await?;
    }
    if picture {
        relay.profile_picture_put(AccountId(id), None).await?;
    }
    relay
        .store()
        .audit(
            Some(AccountId(id)),
            Some(user.id),
            "profile_reset",
            cleared,
            "",
        )
        .await?;
    crate::accounts::profile::tell(state, relay, id).await;
    Ok(AccountReply::ProfileDone)
}

/// `AdminOp::ServerProfileSet`.
pub(super) async fn on_server_profile_set(
    cx: &Cx<'_>,
    name: String,
    description: String,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", "Only an admin may change that."));
    }
    step_up!(cx);
    let checked = crate::accounts::profile::server_name_ok(&name).and_then(|n| {
        Ok((
            n,
            crate::accounts::profile::server_description_ok(&description)?,
        ))
    });
    let (name, description) = match checked {
        Ok(c) => c,
        Err(reason) => return Ok(refused("Admin", &reason)),
    };
    relay.server_profile_put(name, description).await?;
    crate::accounts::profile::send_server_profile_all(state).await;
    Ok(AccountReply::ProfileDone)
}

/// `AdminOp::ServerIconSet`.
pub(super) async fn on_server_icon_set(
    cx: &Cx<'_>,
    image: Option<Vec<u8>>,
) -> Result<AccountReply> {
    let state = cx.state;
    let relay = cx.relay;
    let scopes = &cx.scopes;
    if !crate::accounts::is_star(scopes) {
        return Ok(refused("Admin", "Only an admin may change that."));
    }
    step_up!(cx);
    if image
        .as_deref()
        .is_some_and(|i| !crate::accounts::profile::picture_ok(i))
    {
        return Ok(refused(
            "Admin",
            "An icon is a PNG or WebP of at most 32 KB.",
        ));
    }
    relay.server_icon_put(image.as_deref()).await?;
    crate::accounts::profile::send_server_profile_all(state).await;
    Ok(AccountReply::ProfileDone)
}
