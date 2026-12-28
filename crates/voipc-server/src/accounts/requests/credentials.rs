//! An account's credentials: two-factor codes, the password, the recovery key, and
//! deleting the account.

use super::*;

/// `AccountRequest::TotpSetup`.
pub(super) fn on_totp_setup(cx: &AccountCx<'_>) -> Result<AccountReply> {
    let AccountCx { relay, user, .. } = *cx;
    Ok({
        let s = relay.accounts.totp_setup(user);
        AccountReply::TotpSetup {
            secret: s.secret,
            uri: s.uri,
            sealed: s.sealed,
        }
    })
}

/// `AccountRequest::TotpEnable`.
pub(super) async fn on_totp_enable(
    cx: &AccountCx<'_>,
    sealed: String,
    code: String,
) -> Result<Option<AccountReply>> {
    let AccountCx {
        state,
        session_id,
        tx,
        relay,
        user,
        info,
        vault_proven,
        ctx,
        now,
        ..
    } = *cx;
    Ok(Some({
        if !relay.accounts.fresh(info, now) && !vault_proven {
            refused(
                "TotpEnable",
                if user.has_password {
                    "Sign in with your password again to turn codes on."
                } else {
                    "Confirm it's you with a provider you have linked first."
                },
            )
        } else if let Some(why) = cx.signed_out().await? {
            refused("TotpEnable", why)
        } else {
            match relay
                .accounts
                .totp_enable(ctx, user, info, &sealed, &code)
                .await
            {
                Ok((recovery_codes, rotated)) => {
                    // The account's first second factor: l4f ended its other
                    // sessions and gave this one a new token. The old one no
                    // longer resolves, so `revalidate` would end this
                    // connection.
                    if let Some(new) = rotated {
                        if let Some(a) = state
                            .sessions
                            .get_mut(&session_id)
                            .as_mut()
                            .and_then(|s| s.account.as_mut())
                        {
                            a.token = new.token;
                            a.info = new.info;
                        }
                    }
                    voipc_relay_control::send_msg(
                        tx,
                        &cx.reply(AccountReply::TotpEnabled { recovery_codes }),
                    )?;
                    refresh(state, relay, session_id, user.id).await?;
                    return Ok(None);
                }
                Err(e) => refused("TotpEnable", e.message()),
            }
        }
    }))
}

/// `AccountRequest::DeleteAccount`.
pub(super) async fn on_delete_account(
    cx: &AccountCx<'_>,
    secret: Vec<u8>,
    totp: Option<String>,
    recovery_code: Option<String>,
) -> Result<Option<AccountReply>> {
    let AccountCx {
        state,
        session_id,
        tx,
        relay,
        user,
        info,
        ctx,
        ..
    } = *cx;
    Ok(Some({
        match delete_account(
            state,
            relay,
            session_id,
            ctx,
            user,
            info,
            &secret,
            (totp, recovery_code),
        )
        .await
        {
            Ok(()) => {
                voipc_relay_control::send_msg(tx, &cx.reply(AccountReply::AccountDeleted))?;
                crate::session::eject(state, session_id, "Your account was deleted.").await;
                return Ok(None);
            }
            Err(reason) => refused("DeleteAccount", &reason),
        }
    }))
}

/// `AccountRequest::RecoveryKeyNew`.
pub(super) async fn on_recovery_key_new(
    cx: &AccountCx<'_>,
    secret: Vec<u8>,
    recovery_slot: Vec<u8>,
    reset_key: Vec<u8>,
    totp: Option<String>,
    recovery_code: Option<String>,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        info,
        ctx,
        ..
    } = *cx;
    Ok({
        match recovery_key_new(
            state,
            relay,
            session_id,
            ctx,
            user,
            info,
            &secret,
            (&recovery_slot, &reset_key),
            (totp, recovery_code),
        )
        .await
        {
            Ok(()) => AccountReply::RecoveryKeyChanged,
            Err(reason) => refused("RecoveryKeyNew", &reason),
        }
    })
}

/// `AccountRequest::PasswordChange`.
pub(super) async fn on_password_change(
    cx: &AccountCx<'_>,
    old_secret: Vec<u8>,
    new_secret: Vec<u8>,
    pass_slot: Vec<u8>,
    totp: Option<String>,
    recovery_code: Option<String>,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        info,
        ctx,
        ..
    } = *cx;
    Ok({
        match password_change(
            state,
            relay,
            session_id,
            ctx,
            user,
            info,
            (old_secret, new_secret, pass_slot),
            (totp, recovery_code),
        )
        .await
        {
            Ok(()) => AccountReply::PasswordChanged,
            Err(reason) => refused("PasswordChange", &reason),
        }
    })
}
