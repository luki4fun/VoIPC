//! Server administration: the admin sign-in, kicks and bans from the whole server, and
//! their replies.

use super::*;
use crate::state::TokenDoor;
use voipc_protocol::types::UserId;

pub(crate) async fn admin_error(tx: &ControlTx, reason: &str) {
    let _ = send_msg(
        tx,
        &ServerMessage::AdminError {
            reason: reason.into(),
        },
    );
}

/// Constant-time token check; the third failure closes the connection.
pub(super) async fn handle_admin_login(
    state: &Arc<ServerState>,
    user_id: UserId,
    session_id: SessionId,
    token: &str,
    tx: &ControlTx,
) {
    use subtle::ConstantTimeEq;
    let (has_account, peer_ip) = state
        .sessions
        .get(&session_id)
        .map_or((false, None), |s| (s.account.is_some(), Some(s.peer_ip)));
    // Before the comparison: answering a guest differently for a right token
    // than for a wrong one confirmed the token (1.0 audit H1-09)
    if state.accounts.is_some() && !has_account {
        admin_error(tx, "sign in with an account: on this server the admin token makes an account its first admin").await;
        return;
    }
    if peer_ip.is_some_and(|ip| !state.token_guess_allowed(TokenDoor::Admin, ip)) {
        admin_error(
            tx,
            "too many wrong admin tokens from your address; try again later",
        )
        .await;
        return;
    }
    let ok: bool = token.as_bytes().ct_eq(state.admin_token.as_bytes()).into();
    // With accounts the token is no session-long admin pass: it makes the
    // signed-in account the first admin, while there is none, and then stops
    // working. That admin's rights wait for two-factor codes like any admin's.
    if let (true, Some(relay)) = (ok, state.accounts.clone()) {
        let account = state
            .sessions
            .get(&session_id)
            .and_then(|s| s.account.as_ref().map(|a| (a.user.id, s.peer_ip)));
        let Some((account, peer_ip)) = account else {
            admin_error(tx, "sign in with an account: on this server the admin token makes an account its first admin").await;
            return;
        };
        let ctx = relay.ctx(peer_ip, APP_VERSION);
        match relay.accounts.bootstrap_grant(&ctx, account).await {
            Ok(true) => {
                info!(user_id, "admin token: account made the first admin");
                if let Err(e) = crate::accounts::refresh(state, &relay, session_id, account).await {
                    warn!(user_id, "after the admin grant: {e}");
                }
            }
            Ok(false) => {
                admin_error(
                    tx,
                    "this server has an admin account already; the token no longer works here",
                )
                .await
            }
            Err(e) => {
                warn!(user_id, "admin grant: {}", e.message());
                admin_error(tx, e.message()).await;
            }
        }
        return;
    }
    if ok {
        if let Some(mut session) = state.sessions.get_mut(&session_id) {
            session.is_admin = true;
            session.admin_login_failures = 0;
        }
        info!(user_id, "admin login");
        broadcast_to_all(
            state,
            &ServerMessage::AdminStatus {
                user_id,
                is_admin: true,
            },
            None,
        )
        .await;
        // Whatever the wait is set to: a row on this address held them as a guest
        crate::restrict::settle(state, session_id).await;
        crate::restrict::reasons_for(state, tx);
        return;
    }
    let failures = state
        .sessions
        .get_mut(&session_id)
        .map(|mut s| {
            s.admin_login_failures = s.admin_login_failures.saturating_add(1);
            s.admin_login_failures
        })
        .unwrap_or(0);
    if let Some(ip) = peer_ip {
        state.token_guess_failed(TokenDoor::Admin, ip);
    }
    warn!(user_id, failures, "admin login failed");
    admin_error(tx, "wrong admin token").await;
    if failures >= 3 {
        force_disconnect(state, session_id, "too many failed admin logins").await;
    }
}

/// Send `Disconnected` to a session and wake its connection loop, which
/// exits and runs the normal cleanup.
pub(crate) async fn force_disconnect(state: &ServerState, session_id: SessionId, reason: &str) {
    let close = {
        let Some(mut session) = state.sessions.get_mut(&session_id) else {
            return;
        };
        session.closing = true;
        let _ = send_msg(
            &session.control_tx,
            &ServerMessage::Disconnected {
                reason: reason.to_string(),
            },
        );
        session.close.clone()
    };
    close.notify_one();
}

/// `force_disconnect` for someone put out, not someone who simply goes: whoever keyed them
/// starts a new chain. (A device's changed password or another sign-in tells nobody.) Their
/// privileges end here, not when their connection's loop comes round to it.
pub(crate) async fn eject(state: &ServerState, session_id: SessionId, reason: &str) {
    if let Some(mut session) = state.sessions.get_mut(&session_id) {
        session.ejected = true;
        session.strip_powers();
    }
    force_disconnect(state, session_id, reason).await;
}

/// Who a ban says banned: the account's name, or the admin token's holder.
pub(crate) fn banned_by(state: &ServerState, session_id: SessionId) -> String {
    state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.user.username.clone()))
        .unwrap_or_else(|| "admin token".into())
}

/// What a step keeps as its reason, its row and its ban alike: Postgres refuses a NUL.
pub(crate) fn ban_reason(reason: String) -> String {
    let reason: String = reason.chars().filter(|c| !c.is_control()).collect();
    let reason: String = reason.trim().chars().take(200).collect();
    if reason.is_empty() {
        "no reason given".to_string()
    } else {
        reason
    }
}

/// Kicks `target_id`; with `ban` (`duration_secs`, 0 = permanent, and
/// whether their account goes too), bans their address first.
pub(super) async fn handle_admin_kick(
    state: &Arc<ServerState>,
    admin_user_id: UserId,
    by_admin: bool,
    target_id: UserId,
    reason: String,
    ban: Option<(u32, bool)>,
    tx: &ControlTx,
) {
    if target_id == admin_user_id {
        admin_error(tx, "you cannot kick yourself").await;
        return;
    }
    let Some(target_sid) = state.sessions.contains_key(&target_id).then_some(target_id) else {
        admin_error(tx, "user not found").await;
        return;
    };
    // A moderator moderates people, not the ones who moderate.
    if !by_admin
        && state
            .sessions
            .get(&target_sid)
            .is_some_and(|s| s.is_spared())
    {
        let why = match state.names_of(target_id).await.1 {
            Some(_) => crate::state::SPARED_UNNAMED,
            None => "only an admin can kick or ban an admin or someone with privileges",
        };
        admin_error(tx, why).await;
        return;
    }
    let reason = ban_reason(reason);
    let (row_target, row_name) = modlog::target_of(state, target_sid, None).await;

    let Some((duration_secs, with_account)) = ban else {
        let row = crate::accounts::db::modlog::Entry {
            action: "kick",
            target: row_target,
            target_name: &row_name,
            reason: &reason,
            ..Default::default()
        };
        if let Err(e) = modlog::put(state, admin_user_id, row).await {
            warn!("keeping a kick: {e:#}");
            admin_error(tx, "the kick could not be kept").await;
            return;
        }
        info!(admin = admin_user_id, target = target_id, "admin kick");
        eject(
            state,
            target_sid,
            &format!("You were kicked from this server: {reason}"),
        )
        .await;
        return;
    };

    let Some((ip, account)) = state
        .sessions
        .get(&target_sid)
        .map(|s| (s.peer_ip, s.account.as_ref().map(|a| a.user.id.0)))
    else {
        admin_error(tx, "user not found").await;
        return;
    };
    let admin_ip = state.sessions.get(&admin_user_id).map(|s| s.peer_ip);
    if admin_ip.is_some_and(|admin| crate::bans::shuts_out(state, ip, admin)) {
        admin_error(
            tx,
            "They connect from the same address as you, so a ban would lock you out too. Kick them instead.",
        )
        .await;
        return;
    }
    // The name this banner may see: the ban list must not tie a pseudonym to
    // the person it hides for whoever reads the list next.
    let (real, alias) = state.names_of(target_sid).await;
    let label = crate::state::pick_name(&real, &alias, by_admin);
    let duration = (duration_secs > 0).then(|| Duration::from_secs(u64::from(duration_secs)));
    let by = banned_by(state, admin_user_id);
    let mut targets = vec![crate::bans::Target::Addr(ip)];
    if let (true, Some(a)) = (with_account, account) {
        targets.push(crate::bans::Target::Account(a));
    }
    let covers = if targets.len() > 1 {
        "address and account"
    } else {
        "address"
    };
    let row = crate::accounts::db::modlog::Entry {
        action: "ban",
        target: row_target,
        target_name: &row_name,
        reason: &reason,
        detail: &crate::accounts::db::modlog::ban_detail(covers, u64::from(duration_secs)),
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, admin_user_id, row).await {
        warn!("keeping a ban: {e:#}");
        admin_error(tx, "the ban could not be kept").await;
        return;
    }
    for t in targets {
        let behind = alias.as_deref().filter(|_| by_admin);
        if let Err(e) = crate::bans::add_as(state, t, &label, behind, &reason, &by, duration).await
        {
            warn!("keeping a ban: {e:#}");
            admin_error(tx, "the ban could not be kept").await;
            return;
        }
    }
    info!(
        admin = admin_user_id,
        target = target_id,
        duration_secs,
        account = with_account && account.is_some(),
        "admin ban"
    );
    // The one banned goes whatever their role; then whoever else the ban
    // covers (their address, but not a role holder there)
    eject(
        state,
        target_sid,
        &format!("You were banned from this server: {reason}"),
    )
    .await;
    crate::bans::enforce(state, Some(target_sid)).await;
    if by_admin {
        let _ = send_msg(tx, &crate::bans::page(state, true, "", 0));
    }
}

/// Bans an account by name, online or not (admin only).
pub(super) async fn handle_admin_ban_account(
    state: &Arc<ServerState>,
    session_id: SessionId,
    name: &str,
    reason: String,
    duration_secs: u32,
    tx: &ControlTx,
) {
    let Some(relay) = state.accounts.clone() else {
        admin_error(tx, "this server has no accounts").await;
        return;
    };
    let Ok(clean) = l4f_accounts::scope::normalize_username(name, &[]) else {
        admin_error(tx, "no account of that name").await;
        return;
    };
    let user = match relay.store().user_by_username(&clean).await {
        Ok(Some(u)) => u,
        Ok(None) => return admin_error(tx, "no account of that name").await,
        Err(e) => {
            warn!("looking an account up: {e}");
            return admin_error(tx, "the ban could not be kept").await;
        }
    };
    if state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.user.id))
        == Some(user.id)
    {
        return admin_error(tx, "you cannot ban yourself").await;
    }
    // A moderator moderates people, not the ones who moderate: by name as in a
    // kick, and here they may not even be online.
    if !state.is_admin(session_id) {
        match relay.store().user_scopes(user.id).await {
            Ok(scopes) if crate::accounts::holds_power(&scopes) => {
                return admin_error(
                    tx,
                    "only an admin can kick or ban an admin or someone with privileges",
                )
                .await;
            }
            Ok(_) => {}
            Err(e) => {
                warn!("reading an account's privileges: {e}");
                return admin_error(tx, "the ban could not be kept").await;
            }
        }
    }
    let duration = (duration_secs > 0).then(|| Duration::from_secs(u64::from(duration_secs)));
    let reason = ban_reason(reason);
    let row = crate::accounts::db::modlog::Entry {
        action: "ban",
        target: Some(user.id.0),
        target_name: &user.username,
        reason: &reason,
        detail: &crate::accounts::db::modlog::ban_detail("account", u64::from(duration_secs)),
        ..Default::default()
    };
    if let Err(e) = modlog::put(state, session_id, row).await {
        warn!("keeping a ban: {e:#}");
        return admin_error(tx, "the ban could not be kept").await;
    }
    if let Err(e) = crate::bans::add(
        state,
        crate::bans::Target::Account(user.id.0),
        &user.username,
        &reason,
        &banned_by(state, session_id),
        duration,
    )
    .await
    {
        warn!("keeping a ban: {e:#}");
        return admin_error(tx, "the ban could not be kept").await;
    }
    info!(admin = session_id, duration_secs, "admin account ban");
    crate::bans::enforce(state, None).await;
    let admin = state.is_admin(session_id);
    let _ = send_msg(tx, &crate::bans::page(state, admin, "", 0));
}

/// Lifts ban `id`. Only a ban the list shows, so that its row can say whose: one
/// the shell made a moment ago can be lifted once it is in the list. That name may
/// be a pseudonym, so the row never ties it to the account.
pub(super) async fn handle_admin_unban(
    state: &Arc<ServerState>,
    session_id: SessionId,
    id: u64,
    tx: &ControlTx,
) {
    let halves = crate::bans::with_its_half(state, id);
    if let Some((_, ban)) = halves.first() {
        let row = crate::accounts::db::modlog::Entry {
            action: "unban",
            target_name: ban.log_name(),
            detail: crate::bans::covers(&halves),
            ..Default::default()
        };
        if let Err(e) = modlog::put(state, session_id, row).await {
            warn!("keeping an unban: {e:#}");
            return admin_error(tx, "the unban could not be kept").await;
        }
        for (_, half) in &halves {
            match crate::bans::remove(state, half.id).await {
                Ok(true) => info!(session_id, id = half.id, "admin unban"),
                Ok(false) => {}
                Err(e) => warn!("lifting a ban: {e:#}"),
            }
        }
    }
    let admin = state.is_admin(session_id);
    let _ = send_msg(tx, &crate::bans::page(state, admin, "", 0));
}

/// `ClientMessage::AdminLoad`.
pub(super) async fn on_admin_load(cx: &Cx<'_>) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    if state.is_admin(session_id) {
        let report = crate::load::report(state).await;
        let _ = send_msg(tx, &ServerMessage::AdminLoad { report });
    } else {
        admin_error(tx, "not an admin").await;
    }
    Ok(())
}

/// `ClientMessage::AdminKick`.
pub(super) async fn on_admin_kick(cx: &Cx<'_>, target_id: UserId, reason: String) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if state.can(session_id, Powers::KICK) {
        handle_admin_kick(
            state,
            user_id,
            state.is_admin(session_id),
            target_id,
            reason,
            None,
            tx,
        )
        .await;
    } else {
        admin_error(tx, "not an admin").await;
    }
    Ok(())
}

/// `ClientMessage::AdminBan`.
pub(super) async fn on_admin_ban(
    cx: &Cx<'_>,
    target_id: UserId,
    reason: String,
    duration_secs: u32,
    account: bool,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if state.can(session_id, Powers::BAN) {
        handle_admin_kick(
            state,
            user_id,
            state.is_admin(session_id),
            target_id,
            reason,
            Some((duration_secs, account)),
            tx,
        )
        .await;
    } else {
        admin_error(tx, "not an admin").await;
    }
    Ok(())
}

/// `ClientMessage::AdminUnban`.
pub(super) async fn on_admin_unban(cx: &Cx<'_>, id: u64) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    if !state.can(session_id, Powers::BANS) {
        admin_error(tx, "not an admin").await;
    } else {
        handle_admin_unban(state, session_id, id, tx).await;
    }
    Ok(())
}

/// `ClientMessage::AdminListBans`.
pub(super) async fn on_admin_list_bans(cx: &Cx<'_>) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    if state.can(session_id, Powers::BANS) {
        let admin = state.is_admin(session_id);
        let _ = send_msg(tx, &crate::bans::page(state, admin, "", 0));
    } else {
        admin_error(tx, "not an admin").await;
    }
    Ok(())
}

/// `ClientMessage::AdminBansPage`.
pub(super) async fn on_admin_bans_page(cx: &Cx<'_>, search: String, offset: u32) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    if state.can(session_id, Powers::BANS) {
        let admin = state.is_admin(session_id);
        let _ = send_msg(tx, &crate::bans::page(state, admin, &search, offset));
    } else {
        admin_error(tx, "not an admin").await;
    }
    Ok(())
}

/// `ClientMessage::AdminBanAccount`.
pub(super) async fn on_admin_ban_account(
    cx: &Cx<'_>,
    name: String,
    reason: String,
    duration_secs: u32,
) -> Result<()> {
    let Cx {
        state,
        session_id,
        tx,
        ..
    } = *cx;
    if state.can(session_id, Powers::BANS) {
        handle_admin_ban_account(state, session_id, &name, reason, duration_secs, tx).await;
    } else {
        admin_error(tx, "not an admin").await;
    }
    Ok(())
}

/// `ClientMessage::AdminRestrict`.
pub(super) async fn on_admin_restrict(
    cx: &Cx<'_>,
    target_id: UserId,
    voice: bool,
    text: bool,
    duration_secs: u32,
    reason: String,
) -> Result<()> {
    let Cx {
        state,
        user_id,
        session_id,
        tx,
        ..
    } = *cx;
    if !state.can(session_id, Powers::RESTRICT) {
        admin_error(tx, "not an admin").await;
    } else if may_change_state(state, session_id, user_id) {
        crate::restrict::handle(
            state,
            session_id,
            target_id,
            voice,
            text,
            duration_secs,
            reason,
            tx,
        )
        .await;
    }
    Ok(())
}
