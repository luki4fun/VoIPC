//! A signed-in account's providers: listing, linking and unlinking them.

use super::*;
use crate::accounts::db::provider::{kind_from, kind_of, Purpose};

// ── A signed-in account's providers ───────────────────────────────────────

/// `AccountRequest::ProviderList`.
pub(in super::super) async fn list(relay: &Relay, user: &User) -> anyhow::Result<AccountReply> {
    let linked = relay
        .accounts
        .oauth_linked(user.id)
        .await?
        .into_iter()
        .map(|(kind, c)| LinkedProvider {
            kind: kind_from(kind),
            name: c.name,
        })
        .collect();
    Ok(AccountReply::Providers {
        offered: relay.provider_kinds(),
        linked,
        has_password: user.has_password,
    })
}

/// `AccountRequest::ProviderStart`, once the connection proved itself if it had to.
pub(in super::super) fn start_for_account(
    relay: &Relay,
    session_id: u32,
    user: &User,
    kind: ProviderKind,
    link: bool,
    ip: IpAddr,
    binding: Option<[u8; BIND_LEN]>,
) -> AccountReply {
    let intent = if link { Intent::Link } else { Intent::Reauth };
    let purpose = Purpose::Account { session_id };
    match relay.flow_begin(kind, purpose, intent, Some(user), ip, binding) {
        Ok((url, code, _)) => AccountReply::ProviderBrowser { url, code },
        Err(reason) => refused("ProviderStart", &reason),
    }
}

/// `AccountRequest::ProviderUnlink`, once the connection proved itself. Refused
/// when it is the last way in (l4f checks that).
pub(in super::super) async fn unlink(
    relay: &Relay,
    ctx: &l4f_accounts::service::Ctx,
    user: &User,
    info: &SessionInfo,
    kind: ProviderKind,
) -> anyhow::Result<AccountReply> {
    if !relay.accounts.fresh(info, util::now()) {
        return Ok(refused("ProviderUnlink", "Confirm it's you first."));
    }
    let kind_l4f = kind_of(kind);
    let linked = relay.accounts.oauth_linked(user.id).await?;
    let Some((_, cred)) = linked.into_iter().find(|(k, _)| *k == kind_l4f) else {
        return Ok(refused(
            "ProviderUnlink",
            "That provider is not linked here.",
        ));
    };
    // Deleting the account later still takes what the move brought under this Discord id
    // (W1-34): kept before the link goes, read only then and in the account's export
    if kind_l4f == l4f_accounts::oauth::Kind::Discord {
        if let Some(dc_id) = std::str::from_utf8(&cred.ext_id)
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
        {
            db!(relay.store(), pool => {
                sqlx::query(
                    "INSERT INTO voipc_dc_unlinked (account, dc_id, at) VALUES ($1, $2, $3)
                     ON CONFLICT DO NOTHING",
                )
                .bind(&user.id.0[..])
                .bind(dc_id)
                .bind(util::now())
                .execute(pool)
                .await?;
            });
        }
    }
    Ok(
        match relay
            .accounts
            .remove_credential(ctx, user, &kind_l4f.credential_kind(), &cred.ext_id)
            .await
        {
            Ok(()) => AccountReply::ProviderUnlinked { kind },
            Err(e) => refused("ProviderUnlink", e.message()),
        },
    )
}
