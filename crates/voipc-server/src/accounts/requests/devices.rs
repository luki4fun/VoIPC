//! An account's devices: remembering one, pairing a new one, forgetting one, and the
//! login key and step-up a device proves itself with.

use super::*;

/// `AccountRequest::DeviceChallenge`.
pub(super) async fn on_device_challenge(cx: &AccountCx<'_>) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        info,
        vault_proven,
        now,
        ..
    } = *cx;
    Ok({
        if !relay.accounts.fresh(info, now) && !vault_proven {
            refused(
                "DeviceChallenge",
                if user.has_password {
                    "Sign in with your password again to remember this device."
                } else {
                    "Confirm it's you with a provider you have linked first."
                },
            )
        } else if relay.accounts.needs_2fa(user).await? {
            refused("DeviceChallenge", "Set up two-factor codes first.")
        } else {
            let nonce: [u8; 16] = rand::random();
            let challenge = relay.accounts.devkey_challenge(Some(user), &nonce);
            if let Some(mut s) = state.sessions.get_mut(&session_id) {
                if let Some(a) = s.account.as_mut() {
                    a.device_challenge = Some((challenge.clone(), nonce));
                }
            }
            AccountReply::DeviceChallenge { challenge }
        }
    })
}

/// `AccountRequest::DeviceAdd`.
pub(super) async fn on_device_add(
    cx: &AccountCx<'_>,
    device_id: Vec<u8>,
    public_key: Vec<u8>,
    signature: Vec<u8>,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        ctx,
        ..
    } = *cx;
    Ok({
        let pending = state
            .sessions
            .get_mut(&session_id)
            .and_then(|mut s| s.account.as_mut().and_then(|a| a.device_challenge.take()));
        match (pending, cx.signed_out().await?) {
            (_, Some(why)) => refused("DeviceAdd", why),
            (None, None) => refused("DeviceAdd", "Ask for a challenge first."),
            (Some((challenge, nonce)), None) => {
                let key = l4f_accounts::service::NewDeviceKey {
                    device_id: &device_id,
                    public_key: &public_key,
                    signature: &signature,
                };
                match relay
                    .accounts
                    .devkey_add(ctx, user, &challenge, &nonce, key)
                    .await
                {
                    Ok(()) => {
                        if let Some(mut s) = state.sessions.get_mut(&session_id) {
                            if let Some(a) = s.account.as_mut() {
                                a.device = Some(device_id);
                            }
                        }
                        AccountReply::DeviceAdded
                    }
                    Err(e) => refused("DeviceAdd", e.message()),
                }
            }
        }
    })
}

/// `AccountRequest::DeviceForget`.
pub(super) async fn on_device_forget(
    cx: &AccountCx<'_>,
    device_id: Vec<u8>,
) -> Result<AccountReply> {
    let AccountCx {
        relay,
        user,
        info,
        ctx,
        ..
    } = *cx;
    Ok({
        if !(16..=64).contains(&device_id.len()) {
            refused("DeviceForget", "Not a device of this account.")
        } else {
            match relay
                .accounts
                .remove_credential(ctx, user, DEVKEY_KIND, &device_id)
                .await
            {
                Ok(()) => {
                    // And a sign-in it is in the middle of, which `recheck` then ends: an
                    // account has one connection, so no other session is anybody's
                    relay
                        .store()
                        .delete_sessions_of(user.id, Some(&info.token_hash))
                        .await?;
                    // The keyholder entries it made go too (plan 2d)
                    if let Some(gk) = relay.gk() {
                        gk.on_device_removed(user.id.0, &device_id).await;
                    }
                    AccountReply::DeviceForgotten
                }
                Err(e) => refused("DeviceForget", e.message()),
            }
        }
    })
}

/// `AccountRequest::PairNonce`.
pub(super) async fn on_pair_nonce(cx: &AccountCx<'_>, pair: u64, nonce: Vec<u8>) -> Result<()> {
    let AccountCx { relay, user, .. } = *cx;
    if nonce.len() == voipc_crypto::pair::NONCE_LEN {
        relay
            .pair_event(
                user.id,
                pair,
                crate::accounts::db::provider::pairing::PairEvent::Nonce(nonce),
            )
            .await;
    }
    Ok(())
}

/// `AccountRequest::PairApprove`.
pub(super) async fn on_pair_approve(cx: &AccountCx<'_>, pair: u64, wrapped: Vec<u8>) -> Result<()> {
    let AccountCx { relay, user, .. } = *cx;
    // Hybrid since 26 (RV g4 review): a Kyber1024 ciphertext as well
    if wrapped.len() <= voipc_crypto::pair::WRAPPED_LEN {
        relay
            .pair_event(
                user.id,
                pair,
                crate::accounts::db::provider::pairing::PairEvent::Wrapped(wrapped),
            )
            .await;
    }
    Ok(())
}

/// `AccountRequest::PairDecline`.
pub(super) async fn on_pair_decline(cx: &AccountCx<'_>, pair: u64) -> Result<()> {
    let AccountCx { relay, user, .. } = *cx;
    relay
        .pair_event(
            user.id,
            pair,
            crate::accounts::db::provider::pairing::PairEvent::Declined,
        )
        .await;
    Ok(())
}

/// `AccountRequest::KeyChallenge`.
pub(super) fn on_key_challenge(cx: &AccountCx<'_>) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        ..
    } = *cx;
    Ok({
        let nonce: [u8; 16] = rand::random();
        let challenge = relay.accounts.hostkey_challenge(Some(user), &nonce);
        if let Some(mut s) = state.sessions.get_mut(&session_id) {
            if let Some(a) = s.account.as_mut() {
                a.key_challenge = Some((challenge.clone(), nonce));
            }
        }
        AccountReply::KeyChallenge { challenge }
    })
}

/// `AccountRequest::KeyStepUp`.
pub(super) async fn on_key_step_up(
    cx: &AccountCx<'_>,
    challenge: String,
    signature: Vec<u8>,
    totp: Option<String>,
    recovery_code: Option<String>,
    web: bool,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        info,
        binding,
        ctx,
        ..
    } = *cx;
    Ok({
        let pending = state
            .sessions
            .get_mut(&session_id)
            .and_then(|mut s| s.account.as_mut().and_then(|a| a.key_challenge.take()));
        let proof = match (pending, Binding::claimed(web, binding)) {
            (Some((issued, nonce)), Some(b)) if issued == challenge => Ok((nonce, b)),
            (_, None) => Err(NOT_THIS_CONNECTION.to_string()),
            _ => Err("That took too long. Try again.".to_string()),
        };
        let stepped = match proof {
            Ok((nonce, b)) => {
                let check = KeyProof {
                    challenge: &challenge,
                    nonce: &nonce,
                    binding: &b,
                    signature: &signature,
                };
                confirm_again_key(
                    state,
                    relay,
                    session_id,
                    ctx,
                    user,
                    info,
                    check,
                    (totp, recovery_code),
                )
                .await
            }
            Err(reason) => Err(reason),
        };
        match stepped {
            Ok(_) => {
                if let Some(mut s) = state.sessions.get_mut(&session_id) {
                    if let Some(a) = s.account.as_mut() {
                        a.key_stepped = Some(std::time::Instant::now());
                    }
                }
                AccountReply::SteppedUp
            }
            Err(reason) => refused("KeyStepUp", &reason),
        }
    })
}

/// `AccountRequest::LoginKeySet`.
pub(super) async fn on_login_key_set(
    cx: &AccountCx<'_>,
    login_key: Vec<u8>,
    identity_sig: Vec<u8>,
    pass_slot: Option<Vec<u8>>,
    web: bool,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        info,
        binding,
        ctx,
        ..
    } = *cx;
    Ok({
        match login_key_set(
            state,
            relay,
            session_id,
            ctx,
            user,
            info,
            (&login_key, &identity_sig, pass_slot.as_deref()),
            Binding::claimed(web, binding),
        )
        .await
        {
            Ok(true) => AccountReply::PasswordChanged,
            Ok(false) => AccountReply::LoginKeySaved,
            Err(reason) => refused("LoginKeySet", &reason),
        }
    })
}
