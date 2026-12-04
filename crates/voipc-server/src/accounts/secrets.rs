//! Changing what proves an account: its password, recovery key and login key, confirming
//! again before a change, signing out, and deleting the account.

use super::*;

/// A signed-in account's new password: the old one checked, a fresh session
/// (the second factor where there is one), the vault's password slot and the
/// password together. This session stays; every other l4f session and every
/// remembered device goes.
#[allow(clippy::too_many_arguments)]
pub(super) async fn password_change(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    ctx: &Ctx,
    user: &User,
    info: &SessionInfo,
    (old_secret, new_secret, pass_slot): (Vec<u8>, Vec<u8>, Vec<u8>),
    (totp, recovery_code): (Option<String>, Option<String>),
) -> Result<(), String> {
    let (old, new) = (secret_text(&old_secret)?, secret_text(&new_secret)?);
    if pass_slot.len() != SLOT_LEN {
        return Err("malformed password slot".into());
    }
    let (user, fresh) = confirm_again(
        state,
        relay,
        session_id,
        ctx,
        user,
        info,
        &old,
        (totp, recovery_code),
    )
    .await?;
    let vault = relay.vault(user.id).await.map_err(|e| e.to_string())?;
    replace_pass_slot(relay, user.id, &vault, &pass_slot, || {
        relay
            .accounts
            .password_change(ctx, &user, &fresh.info, &new)
    })
    .await?;
    info!(user = %user.id.hex(), "account password changed");
    Ok(())
}

/// `RecoveryKeyNew`: the password (and the second factor) again, then the
/// new `slot.recovery` and `slot.reset` in place of the old. If the second
/// write fails the first is put back, so the old recovery key keeps working
/// until both are in. (A crash between the two leaves the new slot with the
/// old reset key: the person still has the old key's text, so a reset needs
/// a new key made again.)
#[allow(clippy::too_many_arguments)]
pub(super) async fn recovery_key_new(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    ctx: &Ctx,
    user: &User,
    info: &SessionInfo,
    secret: &[u8],
    (recovery_slot, reset_key): (&[u8], &[u8]),
    (totp, recovery_code): (Option<String>, Option<String>),
) -> Result<(), String> {
    if recovery_slot.len() != SLOT_LEN || reset_key.len() != RESET_KEY_LEN {
        return Err("malformed recovery key".into());
    }
    let secret = (!secret.is_empty()).then_some(secret);
    let user = prove_recent(
        state,
        relay,
        session_id,
        ctx,
        user,
        info,
        secret,
        (totp, recovery_code),
    )
    .await?;
    let gone = || "Something went wrong. Please try again.".to_string();
    let vault = relay.vault(user.id).await.map_err(|_| gone())?;
    let version = |k: &str| vault.iter().find(|b| b.k == k).map_or(0, |b| b.version);
    let put = |k: &'static str, v: &[u8], expect: i64| {
        let v = v.to_vec();
        async move {
            match relay
                .store()
                .put_blob(user.id, VAULT_NS, k, &v, expect, relay.quota)
                .await
            {
                Ok(PutBlob::Done(written)) => Ok(written),
                _ => Err(gone()),
            }
        }
    };
    let written = put("slot.recovery", recovery_slot, version("slot.recovery")).await?;
    if let Err(e) = put(SLOT_RESET, reset_key, version(SLOT_RESET)).await {
        if let Some(old) = vault.iter().find(|b| b.k == "slot.recovery") {
            let _ = put("slot.recovery", &old.v, written).await;
        }
        return Err(e);
    }
    info!(user = %user.id.hex(), "account recovery key replaced");
    Ok(())
}

/// The person at this connection proves it again before an account-wide
/// change: the password, and the second factor where the account has one.
/// The session comes out fresh, with a new token this connection now holds.
/// Returns the account as the database has it now (codes turned on from
/// another device since this connection signed in count).
#[allow(clippy::too_many_arguments)]
pub(super) async fn confirm_again(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    ctx: &Ctx,
    user: &User,
    info: &SessionInfo,
    password: &str,
    (totp, recovery_code): (Option<String>, Option<String>),
) -> Result<(User, NewSession), String> {
    let msg = |e: l4f_accounts::service::Error| e.message().to_string();
    let user = relay
        .store()
        .user_by_id(user.id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("This account is gone.")?;
    let fresh = if l4f_accounts::service::has_second_factor(&user) {
        relay
            .accounts
            .confirm_password(ctx, &user, password)
            .await
            .map_err(msg)?;
        match (&totp, &recovery_code) {
            (Some(code), _) => relay.accounts.step_up_totp(ctx, &user, info, code).await,
            (None, Some(code)) => {
                relay
                    .accounts
                    .step_up_recovery(ctx, &user, info, code)
                    .await
            }
            (None, None) => {
                return Err(
                    "This account needs a code from the authenticator app, or a recovery code."
                        .into(),
                )
            }
        }
    } else {
        relay.accounts.step_up(ctx, &user, info, password).await
    }
    .map_err(msg)?;
    // The step-up gave this session a new token; the old one no longer
    // resolves, so `revalidate` would end this connection
    if let Some(a) = state
        .sessions
        .get_mut(&session_id)
        .as_mut()
        .and_then(|s| s.account.as_mut())
    {
        a.token = fresh.token.clone();
        a.info = fresh.info.clone();
        // The password's secret, proven on this connection as at a sign-in with it: an
        // account that signs in only by device or provider moves to its login key here
        // (the client's `LoginKeySet` right behind this request)
        a.by_secret = true;
    }
    Ok((user, fresh))
}

/// A login-key answer to a challenge this session asked for (`KeyStepUp`).
pub(super) struct KeyProof<'a> {
    pub(super) challenge: &'a str,
    pub(super) nonce: &'a [u8; 16],
    pub(super) binding: &'a Binding,
    pub(super) signature: &'a [u8],
}

/// How long a `KeyStepUp` stands in for the password in the next request that wants it.
pub(super) const KEY_STEPPED: Duration = Duration::from_secs(120);

/// `confirm_again` with the login key (protocol v22): the key over the challenge and this
/// connection, then the second factor where there is one. This session is a recent
/// sign-in after it, with a new token.
#[allow(clippy::too_many_arguments)]
pub(super) async fn confirm_again_key(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    ctx: &Ctx,
    user: &User,
    info: &SessionInfo,
    proof: KeyProof<'_>,
    (totp, recovery_code): (Option<String>, Option<String>),
) -> Result<User, String> {
    let msg = |e: l4f_accounts::service::Error| e.message().to_string();
    let user = relay
        .store()
        .user_by_id(user.id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("This account is gone.")?;
    let verify = |key: &[u8; 32]| {
        voipc_crypto::bind::login_ok(
            key,
            &relay.relay_id,
            &user.username,
            proof.challenge,
            proof.binding,
            proof.signature,
        )
    };
    let fresh = if l4f_accounts::service::has_second_factor(&user) {
        relay
            .accounts
            .confirm_hostkey(ctx, &user, proof.challenge, proof.nonce, verify)
            .await
            .map_err(msg)?;
        match (&totp, &recovery_code) {
            (Some(code), _) => relay.accounts.step_up_totp(ctx, &user, info, code).await,
            (None, Some(code)) => {
                relay
                    .accounts
                    .step_up_recovery(ctx, &user, info, code)
                    .await
            }
            (None, None) => {
                return Err(
                    "This account needs a code from the authenticator app, or a recovery code."
                        .into(),
                )
            }
        }
    } else {
        relay
            .accounts
            .step_up_hostkey(ctx, &user, info, proof.challenge, proof.nonce, verify)
            .await
    }
    .map_err(msg)?;
    if let Some(a) = state
        .sessions
        .get_mut(&session_id)
        .as_mut()
        .and_then(|s| s.account.as_mut())
    {
        a.token = fresh.token.clone();
        a.info = fresh.info.clone();
    }
    Ok(user)
}

/// Takes this session's `KeyStepUp`, if it is recent: the password, proved again.
pub(super) fn take_key_stepped(state: &ServerState, session_id: u32) -> bool {
    state
        .sessions
        .get_mut(&session_id)
        .and_then(|mut s| s.account.as_mut().and_then(|a| a.key_stepped.take()))
        .is_some_and(|at| at.elapsed() <= KEY_STEPPED)
}

/// `LoginKeySet`: the identity's signature over the key (and the slot), bound to this
/// connection. Without a slot, the password moves to its key: only on a connection that
/// just signed in with the password's secret, so that nobody who got in another way (a
/// provider and the vault) picks the password. With one, a new password: after a
/// `KeyStepUp` with the old one, as `PasswordChange` takes the old secret. True for a new
/// password.
#[allow(clippy::too_many_arguments)]
pub(super) async fn login_key_set(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    ctx: &Ctx,
    user: &User,
    info: &SessionInfo,
    (key, identity_sig, pass_slot): (&[u8], &[u8], Option<&[u8]>),
    binding: Option<Binding>,
) -> Result<bool, String> {
    let msg = |e: l4f_accounts::service::Error| e.message().to_string();
    let gone = || "Something went wrong. Please try again.".to_string();
    let b = binding.ok_or(NOT_THIS_CONNECTION)?;
    let key: [u8; 32] = key
        .try_into()
        .map_err(|_| "malformed login key".to_string())?;
    let identity = relay
        .identity(user.id)
        .await
        .map_err(|_| gone())?
        .ok_or_else(gone)?;
    if !voipc_crypto::account::login_key_proof_ok(
        &identity,
        &relay.relay_id,
        &user.username,
        &key,
        pass_slot,
        &b,
        identity_sig,
    ) {
        // The app signs with this account's identity over its own end of the TLS session:
        // refused here, that is another session's end, so a server in between, which the app
        // must hear of (rc.2 device run: the move after an old secret was refused unseen)
        info!(user = %user.id.hex(), "login key refused: not made on this connection");
        return Err(NOT_THIS_CONNECTION.into());
    }
    let user = relay
        .store()
        .user_by_id(user.id)
        .await
        .map_err(|_| gone())?
        .ok_or("This account is gone.")?;
    match pass_slot {
        None => {
            let by_secret = state
                .sessions
                .get_mut(&session_id)
                .and_then(|mut s| s.account.as_mut().map(|a| std::mem::take(&mut a.by_secret)))
                .unwrap_or(false);
            if !by_secret {
                return Err("Sign in with your password first.".into());
            }
            relay
                .accounts
                .hostkey_upgrade(ctx, &user, info, &key)
                .await
                .map_err(msg)?;
            info!(user = %user.id.hex(), "account password moved to its login key");
            Ok(false)
        }
        Some(slot) => {
            if slot.len() != SLOT_LEN {
                return Err("malformed password slot".into());
            }
            if !take_key_stepped(state, session_id) {
                return Err("Enter your password.".into());
            }
            let vault = relay.vault(user.id).await.map_err(|e| e.to_string())?;
            replace_pass_slot(relay, user.id, &vault, slot, || {
                relay.accounts.hostkey_change(ctx, &user, info, &key)
            })
            .await?;
            info!(user = %user.id.hex(), "account password changed");
            Ok(true)
        }
    }
}

/// Deletes the account at this connection, once it proved itself again. Its
/// vault, identity, log key, what it wrote to the stored logs, the keys to
/// and from it, its memberships, sessions and device keys go (the database's
/// cascades); what others wrote to it stays theirs until it expires (D9).
/// The name is free again.
#[allow(clippy::too_many_arguments)]
pub(super) async fn delete_account(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    ctx: &Ctx,
    user: &User,
    info: &SessionInfo,
    secret: &[u8],
    second: (Option<String>, Option<String>),
) -> Result<(), String> {
    let secret = (!secret.is_empty()).then_some(secret);
    let user = prove_recent(state, relay, session_id, ctx, user, info, secret, second).await?;
    let scopes = state
        .sessions
        .get(&session_id)
        .and_then(|s| s.account.as_ref().map(|a| a.scopes.clone()))
        .unwrap_or_default();
    let actor = l4f_accounts::service::Actor {
        user: &user,
        scopes: &scopes,
    };
    relay
        .accounts
        .delete_account(ctx, actor, user.id, false)
        .await
        .map_err(|e| match e {
            l4f_accounts::service::Error::LastAdmin => {
                "This is the last admin account here: make another admin first.".to_string()
            }
            e => e.message().to_string(),
        })?;
    if let Err(e) = log::walk(relay.store(), &user.id.0).await {
        warn!("marking a deleted account's rows: {e:#}");
    }
    // Its seats everywhere exit now; the rest of its group-key rows go with the tombstone
    relay.gk_account_gone(&user.id.0, gk_cause::DELETED).await;
    // `Host::delete_user` left them out for good: a frame coming now must know, and no
    // reader gets what they wrote from here on
    if let Err(e) = crate::accounts::db::archive::load(relay).await {
        warn!("reading the archive's wishes: {e:#}");
    }
    relay.archive_kick.notify_one();
    info!(user = %user.id.hex(), "account deleted by its owner");
    Ok(())
}

/// A recent sign-in for what a provider link, an unlink, or (without a password)
/// a new recovery key or deleting the account takes: the password and the second
/// factor where there is a password; without one the second factor; without
/// that, a provider's proof already on this connection. The sign-in that got a
/// connection in does not count, so neither a stolen device nor a provider account
/// alone is enough. Returns the account as the database has it now.
#[allow(clippy::too_many_arguments)]
pub(super) async fn prove_recent(
    state: &ServerState,
    relay: &Relay,
    session_id: u32,
    ctx: &Ctx,
    user: &User,
    info: &SessionInfo,
    secret: Option<&[u8]>,
    (totp, recovery_code): (Option<String>, Option<String>),
) -> Result<User, String> {
    let now_user = relay
        .store()
        .user_by_id(user.id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("This account is gone.")?;
    // A login key is the password: `KeyStepUp` proved it (and the second factor) just now
    if relay
        .accounts
        .hostkey(now_user.id)
        .await
        .map_err(|e| e.to_string())?
        .is_some()
    {
        if !take_key_stepped(state, session_id) {
            return Err("Enter your password.".into());
        }
        return Ok(now_user);
    }
    if now_user.has_password {
        let secret = secret.ok_or("Enter your password.")?;
        let password = secret_text(secret)?;
        let (user, _) = confirm_again(
            state,
            relay,
            session_id,
            ctx,
            &now_user,
            info,
            &password,
            (totp, recovery_code),
        )
        .await?;
        return Ok(user);
    }
    if l4f_accounts::service::has_second_factor(&now_user) {
        let fresh = match (&totp, &recovery_code) {
            (Some(code), _) => {
                relay
                    .accounts
                    .step_up_totp(ctx, &now_user, info, code)
                    .await
            }
            (None, Some(code)) => {
                relay
                    .accounts
                    .step_up_recovery(ctx, &now_user, info, code)
                    .await
            }
            (None, None) => {
                return Err(
                    "This account needs a code from the authenticator app, or a recovery code."
                        .into(),
                )
            }
        }
        .map_err(|e| e.message().to_string())?;
        if let Some(a) = state
            .sessions
            .get_mut(&session_id)
            .as_mut()
            .and_then(|s| s.account.as_mut())
        {
            a.token = fresh.token;
            a.info = fresh.info;
        }
        return Ok(now_user);
    }
    if !relay.accounts.fresh(info, util::now()) {
        return Err("Confirm it's you with a provider you have linked first.".into());
    }
    Ok(now_user)
}

/// Ends this relay's connection of an account whose sessions l4f just ended,
/// now rather than at the next `revalidate`. (One at most: a sign-in takes
/// an account's connection over.)
pub(super) async fn sign_out_account(state: &ServerState, user: AccountId) {
    let ids: Vec<u32> = state
        .sessions
        .iter()
        .filter(|e| {
            e.value()
                .account
                .as_ref()
                .is_some_and(|a| a.user.id == user)
        })
        .map(|e| *e.key())
        .collect();
    for id in ids {
        crate::session::force_disconnect(
            state,
            id,
            "Your password was changed. Sign in with the new one.",
        )
        .await;
    }
}
