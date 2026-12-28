//! Keeping a signed-in session's privileges current: re-reading its account and scopes,
//! the periodic revalidation, and applying a change of groups.

use super::*;

/// How often every signed-in connection is checked against the database: a
/// role taken away, codes reset or a session ended from the server's shell
/// (a separate process) reaches a live connection within this.
pub const REVALIDATE_MINUTES: u64 = 5;

/// An account reply to whichever session `account` has here, if any.
pub(super) async fn tell(state: &ServerState, account: &[u8; 16], r: AccountReply) {
    let tx = state
        .account_sessions
        .get(account)
        .and_then(|sid| state.sessions.get(&*sid).map(|s| s.control_tx.clone()));
    if let Some(tx) = tx {
        let _ = voipc_relay_control::send_msg(&tx, &ServerMessage::Account(r));
    }
}

/// Re-reads the account after a change (codes on, a role granted) and tells
/// the client; an admin it became is announced to everyone as before.
pub async fn refresh(
    state: &Arc<ServerState>,
    relay: &Relay,
    session_id: u32,
    user: AccountId,
) -> Result<()> {
    let read = scope_read(state, session_id);
    let Some(user) = relay.store().user_by_id(user).await? else {
        return Ok(());
    };
    let scopes = relay.accounts.effective_scopes(&user).await?;
    apply_scopes(state, relay, session_id, user, scopes, read).await
}

/// A read of an account's scopes is about to start. Between it and the write there
/// are more reads, and two at once on one session must not finish in the wrong
/// order: a grant would be undone by the older answer until the next pass of
/// `revalidate`. So a read older than the last one written is dropped. Whatever
/// changed a role starts a read after changing it, so that one has seen the change.
pub(crate) fn scope_read(state: &ServerState, session_id: u32) -> u64 {
    state.sessions.get_mut(&session_id).map_or(0, |mut s| {
        s.scope_read += 1;
        s.scope_read
    })
}

/// Every signed-in connection against the database, each
/// `REVALIDATE_MINUTES`: what the server's shell (another process) changed — a
/// role given or taken away, codes reset, the sessions ended — reaches
/// connections already open.
pub async fn revalidate(state: &Arc<ServerState>) {
    let Some(relay) = state.accounts.clone() else {
        return;
    };
    let live: Vec<(u32, String, Vec<String>, bool, Standing)> = state
        .sessions
        .iter()
        .filter_map(|e| {
            e.value().account.as_ref().map(|a| {
                (
                    *e.key(),
                    a.token.clone(),
                    a.scopes.clone(),
                    a.needs_2fa,
                    a.standing.clone(),
                )
            })
        })
        .collect();
    // A few at a time, under the pool's ten connections: one after another, a big relay's pass
    // took longer than its period
    let mut checks = tokio::task::JoinSet::new();
    for (session_id, token, scopes, needs_2fa, standing) in live {
        if checks.len() >= REVALIDATE_AT_ONCE {
            checks.join_next().await;
        }
        let (state, relay) = (state.clone(), relay.clone());
        checks.spawn(async move {
            revalidate_one(
                &state, &relay, session_id, token, scopes, needs_2fa, standing,
            )
            .await
        });
    }
    while checks.join_next().await.is_some() {}
    // Holders who are not here too, and every change above: a stored hide is read
    // against them
    refresh_chat_mods(state).await;
    // And the share flag of someone away, whose session cannot clear it
    if let Err(e) = log::chains::recheck_shares(&relay).await {
        warn!("rechecking who shares: {e:#}");
    }
}

/// A sign-in read the account before its last step, which a client may take its time over, and
/// a demotion, a reset or a changed password meanwhile found no session to end. Asked once the
/// session is listed: whoever changes the account after this read finds it. A database that
/// does not answer ends it, as it would have refused the sign-in.
pub async fn recheck(state: &Arc<ServerState>, session_id: u32) {
    let Some(relay) = state.accounts.clone() else {
        return;
    };
    let Some((token, scopes, needs_2fa, standing)) =
        state.sessions.get(&session_id).and_then(|s| {
            s.account.as_ref().map(|a| {
                (
                    a.token.clone(),
                    a.scopes.clone(),
                    a.needs_2fa,
                    a.standing.clone(),
                )
            })
        })
    else {
        return;
    };
    let read = scope_read(state, session_id);
    let now = async {
        let Some((user, _, now)) = relay
            .accounts
            .session_from_token(&token, util::now())
            .await?
        else {
            return Ok(None);
        };
        let changed = now != scopes
            || relay.accounts.needs_2fa(&user).await? != needs_2fa
            || relay.standing(&user, &now).await? != standing;
        if changed {
            apply_scopes(state, &relay, session_id, user, now, read).await?;
        }
        anyhow::Ok(Some(()))
    };
    let why = match now.await {
        Ok(Some(())) => return,
        Ok(None) => "Your account changed while you signed in. Sign in again.",
        Err(e) => {
            warn!("looking at an account again after its sign-in: {e:#}");
            "Something went wrong. Please try again."
        }
    };
    crate::session::eject(state, session_id, why).await;
}

/// Sessions `revalidate` checks at once.
pub(super) const REVALIDATE_AT_ONCE: usize = 8;

/// One signed-in session against what the database says now.
pub(super) async fn revalidate_one(
    state: &Arc<ServerState>,
    relay: &Relay,
    session_id: u32,
    token: String,
    scopes: Vec<String>,
    needs_2fa: bool,
    standing: Standing,
) {
    let read = scope_read(state, session_id);
    match relay.accounts.session_from_token(&token, util::now()).await {
        Ok(None) => {
            // The token may have been rotated while this pass ran (turning
            // codes on does that): only the token the session still holds
            // counts (1.0 audit H1-11)
            let current = state
                .sessions
                .get(&session_id)
                .and_then(|s| s.account.as_ref().map(|a| a.token.clone()));
            if current.as_deref() == Some(token.as_str()) {
                crate::session::eject(state, session_id, "You were signed out of this server.")
                    .await;
            }
        }
        Ok(Some((user, _, now))) => {
            // A role given to an account without codes changes no scope
            // (its rights wait for them), only what the account is asked.
            // A group without privileges changes standing alone
            let changed = now != scopes
                || relay
                    .accounts
                    .needs_2fa(&user)
                    .await
                    .is_ok_and(|n| n != needs_2fa)
                || relay
                    .standing(&user, &now)
                    .await
                    .is_ok_and(|s| s != standing);
            if changed {
                // The list of who holds what is read once, at the pass's end
                if let Err(e) = apply_scopes_then(state, relay, session_id, user, now, read).await {
                    warn!("a change from the server's shell: {e}");
                }
            }
        }
        Err(e) => warn!("checking a signed-in connection: {e}"),
    }
}

/// The session's powers as `scopes` say, and the account told. A change of
/// groups reaches what they see and where they may be (`gates`), one of
/// badges or privileges the rosters showing them.
pub(crate) async fn apply_scopes(
    state: &Arc<ServerState>,
    relay: &Relay,
    session_id: u32,
    user: User,
    scopes: Vec<String>,
    read: u64,
) -> Result<()> {
    if apply_scopes_then(state, relay, session_id, user, scopes, read).await? {
        refresh_chat_mods(state).await;
    }
    Ok(())
}

/// `apply_scopes`, leaving the list of who holds what to the caller: true when it is to be
/// read again. A pass over many sessions reads it once at its end, not once each (W2-2).
pub(super) async fn apply_scopes_then(
    state: &Arc<ServerState>,
    relay: &Relay,
    session_id: u32,
    user: User,
    scopes: Vec<String>,
    read: u64,
) -> Result<bool> {
    let info = relay.info_of(&user, &scopes).await?;
    let account = info.id;
    let standing = relay.standing(&user, &scopes).await?;
    let (my_badges, calls, called_before, editor_changed, listed_changed, reads_restrictions);
    let stopped_sharing;
    let (tx, user_id, channel_id, is_admin, became_admin, regated, shown) = {
        let Some(mut s) = state.sessions.get_mut(&session_id) else {
            return Ok(false);
        };
        if read < s.scope_written {
            return Ok(false);
        }
        s.scope_written = read;
        let (was_admin, was_editor) = (s.is_admin, s.powers.has(Powers::CHANNELS));
        let could_call = holds_mention_power(&s);
        let was_listed = (s.is_moderator, holds_hide(&s));
        let could_restrict = s.can(Powers::RESTRICT);
        s.set_scopes(user, scopes);
        // The relay only ever clears this: only the client may ask for it
        stopped_sharing = s.shares_history && !holds_share_history(&s);
        if stopped_sharing {
            s.shares_history = false;
        }
        listed_changed = was_listed != (s.is_moderator, holds_hide(&s)) || s.is_admin != was_admin;
        reads_restrictions = s.can(Powers::RESTRICT) && !could_restrict;
        let mut old = Standing::default();
        if let Some(a) = s.account.as_mut() {
            a.needs_2fa = info.needs_2fa;
            old = std::mem::replace(&mut a.standing, standing);
        }
        let new = s.account.as_ref().map(|a| &a.standing);
        my_badges = new
            .filter(|n| n.my_badges != old.my_badges)
            .map(|n| n.my_badges.clone());
        calls = holds_mention_power(&s);
        called_before = could_call;
        // Under this session's guard, as the connect's own look is
        if calls {
            state.mention_holders.insert(s.user_id);
        } else {
            state.mention_holders.remove(&s.user_id);
        }
        editor_changed = s.powers.has(Powers::CHANNELS) != was_editor;
        (
            s.control_tx.clone(),
            s.user_id,
            s.channel_id,
            s.is_admin,
            s.is_admin != was_admin,
            s.is_admin != was_admin || new.is_some_and(|n| n.groups != old.groups),
            s.powers.has(Powers::CHANNELS) != was_editor
                || new.is_some_and(|n| n.badges != old.badges),
        )
    };
    voipc_relay_control::send_msg(&tx, &ServerMessage::Account(AccountReply::Info(info)))?;
    if let Some(badges) = my_badges {
        voipc_relay_control::send_msg(&tx, &ServerMessage::MyBadges { badges })?;
    }
    if calls != called_before {
        let data = encode_server_msg(&ServerMessage::MentionPower {
            user_ids: vec![user_id],
            on: calls,
        })?;
        state.broadcast_raw_to_all(&data).await;
    }
    if stopped_sharing {
        log::chains::set_shares(relay.store(), &account, false).await?;
        let data = encode_server_msg(&ServerMessage::UserHistorySharing {
            user_id,
            enabled: false,
        })?;
        state.broadcast_raw_to_all(&data).await;
    }
    if became_admin {
        let data = encode_server_msg(&ServerMessage::AdminStatus { user_id, is_admin })?;
        state.broadcast_raw_to_all(&data).await;
    }
    if regated {
        crate::gates::standing_changed(state, session_id).await;
    }
    // Who manages channels also sees the empty categories
    if editor_changed {
        crate::layout::send(state, session_id).await;
    }
    if shown {
        let info = crate::session::user_info_for(state, user_id, session_id, channel_id);
        crate::session::broadcast_user_updated(state, info).await;
    }
    crate::restrict::standing_changed(state, session_id).await;
    if reads_restrictions {
        crate::restrict::reasons_for(state, &tx);
    }
    Ok(listed_changed)
}
