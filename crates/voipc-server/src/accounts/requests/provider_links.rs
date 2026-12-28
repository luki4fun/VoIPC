//! Sign-in providers linked to an account: listing, linking and unlinking them.

use super::*;
use voipc_protocol::types::ProviderKind;

/// `AccountRequest::ProviderStart`.
pub(super) async fn on_provider_start(
    cx: &AccountCx<'_>,
    kind: ProviderKind,
    link: bool,
    secret: Option<Vec<u8>>,
    totp: Option<String>,
    recovery_code: Option<String>,
) -> Result<AccountReply> {
    let AccountCx {
        state,
        session_id,
        relay,
        user,
        info,
        peer_ip,
        binding,
        ctx,
        ..
    } = *cx;
    Ok({
        // A proof with a provider is the provider's page itself
        let proved = if let (true, Some(why)) = (link, cx.signed_out().await?) {
            Err(why.to_string())
        } else if link {
            prove_recent(
                state,
                relay,
                session_id,
                ctx,
                user,
                info,
                secret.as_deref(),
                (totp, recovery_code),
            )
            .await
            .map(|_| ())
        } else {
            Ok(())
        };
        match proved {
            Ok(()) => provider::linked::start_for_account(
                relay, session_id, user, kind, link, peer_ip, binding,
            ),
            Err(reason) => refused("ProviderStart", &reason),
        }
    })
}

/// `AccountRequest::ProviderUnlink`.
pub(super) async fn on_provider_unlink(
    cx: &AccountCx<'_>,
    kind: ProviderKind,
    secret: Option<Vec<u8>>,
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
        match prove_recent(
            state,
            relay,
            session_id,
            ctx,
            user,
            info,
            secret.as_deref(),
            (totp, recovery_code),
        )
        .await
        {
            Ok(now_user) => {
                // The session the proof just made, not the one this began with
                let info = state
                    .sessions
                    .get(&session_id)
                    .and_then(|s| s.account.as_ref().map(|a| a.info.clone()))
                    .unwrap_or_else(|| info.clone());
                provider::linked::unlink(relay, ctx, &now_user, &info, kind).await?
            }
            Err(reason) => refused("ProviderUnlink", &reason),
        }
    })
}
